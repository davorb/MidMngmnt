pub mod egui_wgpu;
pub mod mesh;
pub mod textures;

use anyhow::{Context, Result, anyhow};
use bytemuck::{Pod, Zeroable};
use egui::{ClippedPrimitive, TexturesDelta};
use glam::Vec3;
use mid_core::{AgentSession, OfficeLayout, PlayerState, WorkerBreakSim};
use std::collections::HashMap;
use std::path::Path;
use wgpu::util::DeviceExt;

use crate::camera::OfficeCamera;
use crate::renderer::egui_wgpu::EguiWgpuRenderer;
pub use crate::renderer::mesh::{CfoOfficeVisual, KanbanBoardVisual};
use crate::renderer::mesh::{
    MeshBuilder, Vertex3D, build_decal_mesh_full, build_dynamic_mesh_full,
    build_room_banners_mesh, build_static_office_mesh,
};
use crate::renderer::textures::{build_office_atlas, build_room_banner_atlas};

const MAX_LIGHTS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SceneUniforms {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    params: [f32; 4],
    lights: [[f32; 4]; MAX_LIGHTS],
}

const _: () = assert!(std::mem::size_of::<SceneUniforms>() == 352);

pub struct RenderParams {
    pub time_secs: f32,
    pub crt_flicker: f32,
    pub skip_3d_scene: bool,
}

fn pack_lights(layout: &OfficeLayout) -> [[f32; 4]; MAX_LIGHTS] {
    let mut lights = [[0.0f32; 4]; MAX_LIGHTS];
    for (i, l) in layout.lights.iter().take(MAX_LIGHTS).enumerate() {
        lights[i] = [l.pos.x, l.pos.y - 0.15, l.pos.z, 1.05];
    }
    lights
}

/// Core `wgpu 30` 3D renderer + `egui 0.37` overlay pipeline supporting both
/// live windowed presentation and headless offscreen PNG capture.
pub struct OfficeRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    target_format: wgpu::TextureFormat,
    width: u32,
    height: u32,

    depth_view: wgpu::TextureView,
    opaque_pipeline: wgpu::RenderPipeline,
    decal_pipeline: wgpu::RenderPipeline,
    scene_bgl: wgpu::BindGroupLayout,
    atlas_sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
    scene_bg: wgpu::BindGroup,

    layout_signature: u64,
    static_vb: wgpu::Buffer,
    static_ib: wgpu::Buffer,
    static_index_count: u32,

    banner_bg: wgpu::BindGroup,
    banner_vb: wgpu::Buffer,
    banner_ib: wgpu::Buffer,
    banner_index_count: u32,

    dynamic_mesh: MeshBuilder,
    dynamic_vb: wgpu::Buffer,
    dynamic_ib: wgpu::Buffer,
    dynamic_vb_cap: usize,
    dynamic_ib_cap: usize,

    decal_mesh: MeshBuilder,
    decal_vb: wgpu::Buffer,
    decal_ib: wgpu::Buffer,
    decal_vb_cap: usize,
    decal_ib_cap: usize,

    lights: [[f32; 4]; MAX_LIGHTS],
    kanban_visuals: HashMap<String, KanbanBoardVisual>,
    cfo_visual: CfoOfficeVisual,
    egui_renderer: EguiWgpuRenderer,
}

impl OfficeRenderer {
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        target_format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        layout: &OfficeLayout,
    ) -> Self {
        let atlas_img = build_office_atlas();
        let atlas_size = wgpu::Extent3d {
            width: atlas_img.width(),
            height: atlas_img.height(),
            depth_or_array_layers: 1,
        };
        let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("office_atlas"),
            size: atlas_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &atlas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            atlas_img.as_raw(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * atlas_img.width()),
                rows_per_image: Some(atlas_img.height()),
            },
            atlas_size,
        );
        let atlas_view = atlas_tex.create_view(&wgpu::TextureViewDescriptor::default());
        // Crisp retro nearest magnification + linear minification to stop distant floor shimmer.
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("office_retro_sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let lights = pack_lights(layout);

        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("scene_uniforms"),
            contents: bytemuck::bytes_of(&SceneUniforms {
                view_proj: glam::Mat4::IDENTITY.to_cols_array_2d(),
                camera_pos: [0.0; 4],
                params: [0.0, 0.0, 1.0, 16.0 / 9.0],
                lights,
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let scene_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(
                            std::mem::size_of::<SceneUniforms>() as u64,
                        ),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let scene_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene_bg"),
            layout: &scene_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&atlas_sampler),
                },
            ],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("office_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("office_pipe_layout"),
            bind_group_layouts: &[Some(&scene_bgl)],
            immediate_size: 0,
        });

        // 1. Opaque 3D geometry pipeline (walls, floor, furniture, CRTs, agents, manager).
        let opaque_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("office_opaque_pipeline"),
            layout: Some(&pipe_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(Vertex3D::LAYOUT)],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                front_face: wgpu::FrontFace::Ccw,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        // 2. Translucent floor decal pipeline (shadows, pod borders, A* breadcrumbs, reticle, selection).
        // Rendered AFTER all opaque meshes with depth writes disabled so decals never clip shoes!
        let decal_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("office_decal_pipeline"),
            layout: Some(&pipe_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(Vertex3D::LAYOUT)],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                front_face: wgpu::FrontFace::Ccw,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let (static_vb, static_ib, static_index_count) = upload_static_mesh(&device, layout);
        let (banner_bg, banner_vb, banner_ib, banner_index_count) = upload_room_banners(
            &device,
            &queue,
            &scene_bgl,
            &uniform_buf,
            &atlas_sampler,
            layout,
        );

        let dynamic_vb_cap = 16_384;
        let dynamic_ib_cap = 32_768;
        let dynamic_vb = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dynamic_vb"),
            size: (dynamic_vb_cap * std::mem::size_of::<Vertex3D>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dynamic_ib = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dynamic_ib"),
            size: (dynamic_ib_cap * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let decal_vb_cap = 4_096;
        let decal_ib_cap = 8_192;
        let decal_vb = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("decal_vb"),
            size: (decal_vb_cap * std::mem::size_of::<Vertex3D>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let decal_ib = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("decal_ib"),
            size: (decal_ib_cap * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let depth_view = create_depth_view(&device, width.max(1), height.max(1));
        let egui_renderer = EguiWgpuRenderer::new(&device, target_format);

        Self {
            device,
            queue,
            target_format,
            width: width.max(1),
            height: height.max(1),
            depth_view,
            opaque_pipeline,
            decal_pipeline,
            scene_bgl,
            atlas_sampler,
            uniform_buf,
            scene_bg,
            layout_signature: layout.layout_signature(),
            static_vb,
            static_ib,
            static_index_count,
            banner_bg,
            banner_vb,
            banner_ib,
            banner_index_count,
            dynamic_mesh: MeshBuilder::default(),
            dynamic_vb,
            dynamic_ib,
            dynamic_vb_cap,
            dynamic_ib_cap,
            decal_mesh: MeshBuilder::default(),
            decal_vb,
            decal_ib,
            decal_vb_cap,
            decal_ib_cap,
            lights,
            kanban_visuals: HashMap::new(),
            cfo_visual: CfoOfficeVisual::default(),
            egui_renderer,
        }
    }

    pub fn set_kanban_visuals(&mut self, visuals: HashMap<String, KanbanBoardVisual>) {
        self.kanban_visuals = visuals;
    }

    pub fn set_cfo_visual(&mut self, visual: CfoOfficeVisual) {
        self.cfo_visual = visual;
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn layout_signature(&self) -> u64 {
        self.layout_signature
    }

    /// Rebuild static office shell, cubicle partitions, furniture, per-room slogan banners,
    /// and dynamic fluorescent lights whenever the active host pods or pod sizes change.
    pub fn rebuild_static_mesh(&mut self, layout: &OfficeLayout) {
        let (vb, ib, count) = upload_static_mesh(&self.device, layout);
        self.static_vb = vb;
        self.static_ib = ib;
        self.static_index_count = count;
        let (banner_bg, banner_vb, banner_ib, banner_count) = upload_room_banners(
            &self.device,
            &self.queue,
            &self.scene_bgl,
            &self.uniform_buf,
            &self.atlas_sampler,
            layout,
        );
        self.banner_bg = banner_bg;
        self.banner_vb = banner_vb;
        self.banner_ib = banner_ib;
        self.banner_index_count = banner_count;
        self.lights = pack_lights(layout);
        self.layout_signature = layout.layout_signature();
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.width = width;
        self.height = height;
        self.depth_view = create_depth_view(&self.device, width, height);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_to_view(
        &mut self,
        target_view: &wgpu::TextureView,
        layout: &OfficeLayout,
        sessions: &[AgentSession],
        worker_sim: &WorkerBreakSim,
        player: &PlayerState,
        selected_agent_id: Option<&str>,
        selected_host: Option<&str>,
        selected_cubicle_slot: Option<usize>,
        camera: &OfficeCamera,
        params: &RenderParams,
        pixels_per_point: f32,
        egui_textures: &mut TexturesDelta,
        egui_primitives: &[ClippedPrimitive],
    ) {
        if self.layout_signature != layout.layout_signature() {
            self.rebuild_static_mesh(layout);
        }

        let aspect = self.width as f32 / self.height.max(1) as f32;
        let vp = camera.view_proj(aspect);
        let eye: Vec3 = camera.eye_position();
        let uniforms = SceneUniforms {
            view_proj: vp.to_cols_array_2d(),
            camera_pos: [eye.x, eye.y, eye.z, 1.0],
            params: [
                params.time_secs,
                0.0,
                params.crt_flicker,
                aspect,
            ],
            lights: self.lights,
        };
        self.egui_renderer
            .update_textures(&self.device, &self.queue, egui_textures);

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("midmngmnt_frame_encoder"),
            });

        if params.skip_3d_scene {
            // Fast clear pass only when an opaque full-screen overlay (terminal inspect) covers the window.
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fullscreen_overlay_clear_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0028,
                            g: 0.0036,
                            b: 0.0052,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        } else {
            self.queue
                .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));

            build_dynamic_mesh_full(
                &mut self.dynamic_mesh,
                layout,
                sessions,
                worker_sim,
                player,
                &self.kanban_visuals,
                self.cfo_visual,
                params.time_secs,
            );
            build_decal_mesh_full(
                &mut self.decal_mesh,
                layout,
                sessions,
                worker_sim,
                player,
                selected_agent_id,
                selected_host,
                selected_cubicle_slot,
                &self.kanban_visuals,
                self.cfo_visual,
                params.time_secs,
            );

            ensure_and_upload_mesh(
                &self.device,
                &self.queue,
                &self.dynamic_mesh,
                &mut self.dynamic_vb,
                &mut self.dynamic_ib,
                &mut self.dynamic_vb_cap,
                &mut self.dynamic_ib_cap,
                "dynamic",
            );
            ensure_and_upload_mesh(
                &self.device,
                &self.queue,
                &self.decal_mesh,
                &mut self.decal_vb,
                &mut self.decal_ib,
                &mut self.decal_vb_cap,
                &mut self.decal_ib_cap,
                "decal",
            );

            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("office_3d_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Deep sterile charcoal-obsidian backdrop matching the diorama concept art.
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0045,
                            g: 0.0065,
                            b: 0.0085,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Pass A: Opaque geometry (depth write enabled, no alpha blending).
            pass.set_pipeline(&self.opaque_pipeline);
            pass.set_bind_group(0, &self.scene_bg, &[]);

            if self.static_index_count > 0 {
                pass.set_vertex_buffer(0, self.static_vb.slice(..));
                pass.set_index_buffer(self.static_ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.static_index_count, 0, 0..1);
            }

            if !self.dynamic_mesh.indices.is_empty() {
                pass.set_vertex_buffer(0, self.dynamic_vb.slice(..));
                pass.set_index_buffer(self.dynamic_ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.dynamic_mesh.indices.len() as u32, 0, 0..1);
            }

            if self.banner_index_count > 0 {
                pass.set_bind_group(0, &self.banner_bg, &[]);
                pass.set_vertex_buffer(0, self.banner_vb.slice(..));
                pass.set_index_buffer(self.banner_ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.banner_index_count, 0, 0..1);
            }

            // Pass B: Translucent floor decals (alpha blending, depth write disabled).
            if !self.decal_mesh.indices.is_empty() {
                pass.set_pipeline(&self.decal_pipeline);
                pass.set_bind_group(0, &self.scene_bg, &[]);
                pass.set_vertex_buffer(0, self.decal_vb.slice(..));
                pass.set_index_buffer(self.decal_ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.decal_mesh.indices.len() as u32, 0, 0..1);
            }
        }

        // Draw egui retro-terminal HUD overlay on top of the 3D scene.
        self.egui_renderer.render(
            &self.device,
            &self.queue,
            &mut encoder,
            target_view,
            self.width,
            self.height,
            pixels_per_point,
            egui_primitives,
        );

        self.queue.submit(std::iter::once(encoder.finish()));
    }

    /// Render one frame offscreen to a GPU texture and save as a crisp PNG screenshot.
    #[allow(clippy::too_many_arguments)]
    pub fn render_offscreen_png(
        &mut self,
        output_path: &Path,
        layout: &OfficeLayout,
        sessions: &[AgentSession],
        worker_sim: &WorkerBreakSim,
        player: &PlayerState,
        selected_agent_id: Option<&str>,
        selected_host: Option<&str>,
        selected_cubicle_slot: Option<usize>,
        camera: &OfficeCamera,
        params: &RenderParams,
        pixels_per_point: f32,
        egui_textures: &mut TexturesDelta,
        egui_primitives: &[ClippedPrimitive],
    ) -> Result<()> {
        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen_color"),
            size: wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());

        self.render_to_view(
            &view,
            layout,
            sessions,
            worker_sim,
            player,
            selected_agent_id,
            selected_host,
            selected_cubicle_slot,
            camera,
            params,
            pixels_per_point,
            egui_textures,
            egui_primitives,
        );

        let unpadded_bytes_per_row = self.width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;

        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screenshot_readback"),
            size: (padded_bytes_per_row * self.height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("readback_encoder"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .context("Failed receiving GPU map callback")?
            .map_err(|e| anyhow!("GPU readback map error: {e:?}"))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| anyhow!("Failed mapping readback buffer: {e:?}"))?;
        let mut pixels = Vec::with_capacity((self.width * self.height * 4) as usize);
        for row in 0..self.height {
            let start = (row * padded_bytes_per_row) as usize;
            let end = start + unpadded_bytes_per_row as usize;
            pixels.extend_from_slice(&mapped[start..end]);
        }
        drop(mapped);
        readback.unmap();

        let img = image::RgbaImage::from_raw(self.width, self.height, pixels)
            .ok_or_else(|| anyhow!("Failed constructing RGBA image"))?;
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        img.save(output_path)
            .with_context(|| format!("Failed saving screenshot to {}", output_path.display()))?;
        Ok(())
    }
}

fn upload_static_mesh(
    device: &wgpu::Device,
    layout: &OfficeLayout,
) -> (wgpu::Buffer, wgpu::Buffer, u32) {
    let static_mesh = build_static_office_mesh(layout);
    let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("static_office_vb"),
        contents: bytemuck::cast_slice(&static_mesh.vertices),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("static_office_ib"),
        contents: bytemuck::cast_slice(&static_mesh.indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    (vb, ib, static_mesh.indices.len() as u32)
}

fn upload_room_banners(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene_bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    atlas_sampler: &wgpu::Sampler,
    layout: &OfficeLayout,
) -> (wgpu::BindGroup, wgpu::Buffer, wgpu::Buffer, u32) {
    let slogans: Vec<&str> = layout.host_pods.iter().map(|p| p.slogan).collect();
    let (banner_img, banner_uvs) = build_room_banner_atlas(&slogans);
    let tex_size = wgpu::Extent3d {
        width: banner_img.width(),
        height: banner_img.height(),
        depth_or_array_layers: 1,
    };
    let banner_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("room_banner_atlas"),
        size: tex_size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &banner_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        banner_img.as_raw(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * banner_img.width()),
            rows_per_image: Some(banner_img.height()),
        },
        tex_size,
    );
    let banner_view = banner_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let banner_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("room_banner_bg"),
        layout: scene_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&banner_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(atlas_sampler),
            },
        ],
    });

    let banner_mesh = build_room_banners_mesh(layout, &banner_uvs);
    let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("room_banners_vb"),
        contents: bytemuck::cast_slice(&banner_mesh.vertices),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("room_banners_ib"),
        contents: bytemuck::cast_slice(&banner_mesh.indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    (banner_bg, vb, ib, banner_mesh.indices.len() as u32)
}

#[allow(clippy::too_many_arguments)]
fn ensure_and_upload_mesh(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mesh: &MeshBuilder,
    vb: &mut wgpu::Buffer,
    ib: &mut wgpu::Buffer,
    vb_cap: &mut usize,
    ib_cap: &mut usize,
    label_prefix: &str,
) {
    if mesh.vertices.len() > *vb_cap {
        *vb_cap = mesh.vertices.len().next_power_of_two();
        *vb = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("{label_prefix}_vb")),
            size: (*vb_cap * std::mem::size_of::<Vertex3D>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }
    if mesh.indices.len() > *ib_cap {
        *ib_cap = mesh.indices.len().next_power_of_two();
        *ib = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("{label_prefix}_ib")),
            size: (*ib_cap * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }
    if !mesh.vertices.is_empty() {
        queue.write_buffer(vb, 0, bytemuck::cast_slice(&mesh.vertices));
        queue.write_buffer(ib, 0, bytemuck::cast_slice(&mesh.indices));
    }
}

fn create_depth_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("office_depth"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth24Plus,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

/// Helper to create a headless `wgpu::Device` + `Queue` (used by `--screenshot`).
pub fn create_headless_device() -> Result<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        ..Default::default()
    }))
    .context("Failed to request Vulkan/GPU adapter")?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("midmngmnt_headless_device"),
        ..Default::default()
    }))
    .context("Failed to open wgpu device")?;
    Ok((device, queue))
}
