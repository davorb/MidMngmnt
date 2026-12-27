use bytemuck::{Pod, Zeroable};
use egui::{ClippedPrimitive, ImageData, TextureId, TexturesDelta, epaint::Primitive};
use std::collections::HashMap;
use wgpu::util::DeviceExt;

const EGUI_WGSL: &str = r#"
struct ScreenUniform {
    screen_size: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> screen: ScreenUniform;

@group(1) @binding(0)
var t_tex: texture_2d<f32>;

@group(1) @binding(1)
var t_sampler: sampler;

struct VIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: u32,
};

struct VOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

fn srgb_channel_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn unpack_srgb_premul_to_linear(c: u32) -> vec4<f32> {
    let r = f32(c & 255u) / 255.0;
    let g = f32((c >> 8u) & 255u) / 255.0;
    let b = f32((c >> 16u) & 255u) / 255.0;
    let a = f32((c >> 24u) & 255u) / 255.0;
    if a <= 0.0001 {
        return vec4<f32>(0.0);
    }
    // Unpremultiply sRGB, convert to linear for Rgba8UnormSrgb target, then re-premultiply.
    let ur = clamp(r / a, 0.0, 1.0);
    let ug = clamp(g / a, 0.0, 1.0);
    let ub = clamp(b / a, 0.0, 1.0);
    return vec4<f32>(
        srgb_channel_to_linear(ur) * a,
        srgb_channel_to_linear(ug) * a,
        srgb_channel_to_linear(ub) * a,
        a,
    );
}

@vertex
fn vs_main(in: VIn) -> VOut {
    var out: VOut;
    let ndc_x = (in.pos.x / screen.screen_size.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - (in.pos.y / screen.screen_size.y) * 2.0;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.uv = in.uv;
    out.color = unpack_srgb_premul_to_linear(in.color);
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let tex = textureSample(t_tex, t_sampler, in.uv);
    // Font atlas alpha is stored in sRGB premultiplied form; convert RGB to linear cleanly.
    let lin_tex = vec4<f32>(
        srgb_channel_to_linear(tex.r),
        srgb_channel_to_linear(tex.g),
        srgb_channel_to_linear(tex.b),
        tex.a,
    );
    return in.color * lin_tex;
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ScreenUniform {
    screen_size: [f32; 2],
    _pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct EguiVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: u32,
}

struct EguiTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// Lean, zero-bloat `egui 0.37` renderer directly on `wgpu 30`.
pub struct EguiWgpuRenderer {
    pipeline: wgpu::RenderPipeline,
    screen_buf: wgpu::Buffer,
    screen_bg: wgpu::BindGroup,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    textures: HashMap<TextureId, EguiTexture>,
}

impl EguiWgpuRenderer {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("egui_shader"),
            source: wgpu::ShaderSource::Wgsl(EGUI_WGSL.into()),
        });

        let screen_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("egui_screen_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("egui_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let screen_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("egui_screen_uniform"),
            contents: bytemuck::bytes_of(&ScreenUniform {
                screen_size: [1280.0, 720.0],
                _pad: [0.0; 2],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let screen_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("egui_screen_bg"),
            layout: &screen_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: screen_buf.as_entire_binding(),
            }],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("egui_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("egui_pipeline_layout"),
            bind_group_layouts: &[Some(&screen_bgl), Some(&tex_bgl)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("egui_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<EguiVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                        wgpu::VertexAttribute {
                            offset: 8,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x2,
                        },
                        wgpu::VertexAttribute {
                            offset: 16,
                            shader_location: 2,
                            format: wgpu::VertexFormat::Uint32,
                        },
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        Self {
            pipeline,
            screen_buf,
            screen_bg,
            tex_bgl,
            sampler,
            textures: HashMap::new(),
        }
    }

    pub fn update_textures(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        delta: &mut TexturesDelta,
    ) {
        for (id, image_deltas) in &delta.set {
            for image_delta in image_deltas {
                let (width, height, rgba): (u32, u32, Vec<u8>) = match &image_delta.image {
                    ImageData::Color(img) => {
                        let bytes: Vec<u8> = img
                            .pixels
                            .iter()
                            .flat_map(|c| c.to_array())
                            .collect();
                        (img.size[0] as u32, img.size[1] as u32, bytes)
                    }
                };

                if let Some(pos) = image_delta.pos {
                    if let Some(existing) = self.textures.get(id) {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &existing.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d {
                                    x: pos[0] as u32,
                                    y: pos[1] as u32,
                                    z: 0,
                                },
                                aspect: wgpu::TextureAspect::All,
                            },
                            &rgba,
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(4 * width),
                                rows_per_image: Some(height),
                            },
                            wgpu::Extent3d {
                                width,
                                height,
                                depth_or_array_layers: 1,
                            },
                        );
                        continue;
                    }
                }

                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("egui_font_or_user_tex"),
                    size: wgpu::Extent3d {
                        width: width.max(1),
                        height: height.max(1),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * width),
                        rows_per_image: Some(height),
                    },
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("egui_tex_bg"),
                    layout: &self.tex_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                });
                self.textures.insert(*id, EguiTexture { texture, bind_group });
            }
        }

        for id in &delta.free {
            self.textures.remove(id);
        }
        delta.clear();
    }

    pub fn render(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        width_px: u32,
        height_px: u32,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
    ) {
        let logical_w = width_px as f32 / pixels_per_point;
        let logical_h = height_px as f32 / pixels_per_point;
        queue.write_buffer(
            &self.screen_buf,
            0,
            bytemuck::bytes_of(&ScreenUniform {
                screen_size: [logical_w, logical_h],
                _pad: [0.0; 2],
            }),
        );

        // Prepare GPU buffers for each mesh primitive up front.
        struct DrawCmd {
            scissor: [u32; 4],
            tex_id: TextureId,
            vb: wgpu::Buffer,
            ib: wgpu::Buffer,
            index_count: u32,
        }

        let mut draws = Vec::with_capacity(primitives.len());
        for prim in primitives {
            let Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            if mesh.vertices.is_empty() || mesh.indices.is_empty() {
                continue;
            }
            if !self.textures.contains_key(&mesh.texture_id) {
                continue;
            }

            let min_x = (prim.clip_rect.min.x * pixels_per_point).round().max(0.0) as u32;
            let min_y = (prim.clip_rect.min.y * pixels_per_point).round().max(0.0) as u32;
            let max_x = (prim.clip_rect.max.x * pixels_per_point)
                .round()
                .clamp(0.0, width_px as f32) as u32;
            let max_y = (prim.clip_rect.max.y * pixels_per_point)
                .round()
                .clamp(0.0, height_px as f32) as u32;
            if max_x <= min_x || max_y <= min_y {
                continue;
            }

            let verts: Vec<EguiVertex> = mesh
                .vertices
                .iter()
                .map(|v| EguiVertex {
                    pos: [v.pos.x, v.pos.y],
                    uv: [v.uv.x, v.uv.y],
                    color: u32::from_le_bytes(v.color.to_array()),
                })
                .collect();

            let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("egui_vb"),
                contents: bytemuck::cast_slice(&verts),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("egui_ib"),
                contents: bytemuck::cast_slice(&mesh.indices),
                usage: wgpu::BufferUsages::INDEX,
            });

            draws.push(DrawCmd {
                scissor: [min_x, min_y, max_x - min_x, max_y - min_y],
                tex_id: mesh.texture_id,
                vb,
                ib,
                index_count: mesh.indices.len() as u32,
            });
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("egui_overlay_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.screen_bg, &[]);

        for d in &draws {
            if let Some(tex) = self.textures.get(&d.tex_id) {
                pass.set_scissor_rect(d.scissor[0], d.scissor[1], d.scissor[2], d.scissor[3]);
                pass.set_bind_group(1, &tex.bind_group, &[]);
                pass.set_vertex_buffer(0, d.vb.slice(..));
                pass.set_index_buffer(d.ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..d.index_count, 0, 0..1);
            }
        }
    }
}
