use crate::renderer::textures::{AtlasUv, tiles};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3};
use mid_core::office::{CfoCorridor, CfoOffice, FloorZoneKind, WallKanbanBoard, WallKind};
use mid_core::{
    AgentSession, AgentState, CubicleSlot, HostPod, OfficeLayout, PlayerState, WorkerBreakPhase,
    WorkerBreakSim, WorkerMotionState,
};
use std::collections::HashMap;

/// Live visual summary rendered onto the physical 3D Wall Kanban Board in the office.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct KanbanBoardVisual {
    pub todo: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub done: usize,
    pub blocked: usize,
    pub attention: usize,
    pub selected: bool,
}

/// Live visual state for the CFO Executive Office (selection highlight + alert pulse).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CfoOfficeVisual {
    pub selected: bool,
    pub has_alerts: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct Vertex3D {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
    pub emissive: f32,
    pub _pad: [f32; 3],
}

impl Vertex3D {
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex3D>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 12,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 48,
                shader_location: 4,
                format: wgpu::VertexFormat::Float32,
            },
        ],
    };
}

#[derive(Default)]
pub struct MeshBuilder {
    pub vertices: Vec<Vertex3D>,
    pub indices: Vec<u32>,
}

impl MeshBuilder {
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
    }

    /// Push a single quad (counter-clockwise winding for front face).
    #[allow(clippy::too_many_arguments)]
    pub fn push_quad(
        &mut self,
        p0: Vec3,
        p1: Vec3,
        p2: Vec3,
        p3: Vec3,
        normal: Vec3,
        uv: AtlasUv,
        color: [f32; 4],
        emissive: f32,
    ) {
        let base = self.vertices.len() as u32;
        let n = normal.normalize_or_zero().to_array();
        self.vertices.push(Vertex3D {
            pos: p0.to_array(),
            normal: n,
            uv: [uv.u0, uv.v1],
            color,
            emissive,
            _pad: [0.0; 3],
        });
        self.vertices.push(Vertex3D {
            pos: p1.to_array(),
            normal: n,
            uv: [uv.u1, uv.v1],
            color,
            emissive,
            _pad: [0.0; 3],
        });
        self.vertices.push(Vertex3D {
            pos: p2.to_array(),
            normal: n,
            uv: [uv.u1, uv.v0],
            color,
            emissive,
            _pad: [0.0; 3],
        });
        self.vertices.push(Vertex3D {
            pos: p3.to_array(),
            normal: n,
            uv: [uv.u0, uv.v0],
            color,
            emissive,
            _pad: [0.0; 3],
        });
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// Push a horizontal upward-facing floor quad at height `y` on `[x0, x1] x [z0, z1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn push_floor_quad(
        &mut self,
        x0: f32,
        x1: f32,
        z0: f32,
        z1: f32,
        y: f32,
        uv: AtlasUv,
        color: [f32; 4],
        emissive: f32,
    ) {
        self.push_quad(
            Vec3::new(x0, y, z1),
            Vec3::new(x1, y, z1),
            Vec3::new(x1, y, z0),
            Vec3::new(x0, y, z0),
            Vec3::Y,
            uv,
            color,
            emissive,
        );
    }

    /// Push an axis-aligned box with uniform UV tile on all faces.
    pub fn push_box(
        &mut self,
        min: Vec3,
        max: Vec3,
        uv: AtlasUv,
        color: [f32; 4],
        emissive: f32,
    ) {
        let x0 = min.x;
        let y0 = min.y;
        let z0 = min.z;
        let x1 = max.x;
        let y1 = max.y;
        let z1 = max.z;

        // +Z front
        self.push_quad(
            Vec3::new(x0, y0, z1),
            Vec3::new(x1, y0, z1),
            Vec3::new(x1, y1, z1),
            Vec3::new(x0, y1, z1),
            Vec3::Z,
            uv,
            color,
            emissive,
        );
        // -Z back
        self.push_quad(
            Vec3::new(x1, y0, z0),
            Vec3::new(x0, y0, z0),
            Vec3::new(x0, y1, z0),
            Vec3::new(x1, y1, z0),
            Vec3::NEG_Z,
            uv,
            color,
            emissive,
        );
        // +X right
        self.push_quad(
            Vec3::new(x1, y0, z1),
            Vec3::new(x1, y0, z0),
            Vec3::new(x1, y1, z0),
            Vec3::new(x1, y1, z1),
            Vec3::X,
            uv,
            color,
            emissive,
        );
        // -X left
        self.push_quad(
            Vec3::new(x0, y0, z0),
            Vec3::new(x0, y0, z1),
            Vec3::new(x0, y1, z1),
            Vec3::new(x0, y1, z0),
            Vec3::NEG_X,
            uv,
            color,
            emissive,
        );
        // +Y top
        self.push_quad(
            Vec3::new(x0, y1, z1),
            Vec3::new(x1, y1, z1),
            Vec3::new(x1, y1, z0),
            Vec3::new(x0, y1, z0),
            Vec3::Y,
            uv,
            color,
            emissive,
        );
        // -Y bottom
        self.push_quad(
            Vec3::new(x0, y0, z0),
            Vec3::new(x1, y0, z0),
            Vec3::new(x1, y0, z1),
            Vec3::new(x0, y0, z1),
            Vec3::NEG_Y,
            uv,
            color,
            emissive,
        );
    }

    /// Push a box transformed by an arbitrary matrix (for rotated CRTs, chairs, articulated limbs).
    pub fn push_box_xform(
        &mut self,
        xform: Mat4,
        half_extents: Vec3,
        uv: AtlasUv,
        color: [f32; 4],
        emissive: f32,
    ) {
        let hx = half_extents.x;
        let hy = half_extents.y;
        let hz = half_extents.z;

        let faces: [([Vec3; 4], Vec3); 6] = [
            (
                [
                    Vec3::new(-hx, -hy, hz),
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(hx, hy, hz),
                    Vec3::new(-hx, hy, hz),
                ],
                Vec3::Z,
            ),
            (
                [
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(-hx, hy, -hz),
                    Vec3::new(hx, hy, -hz),
                ],
                Vec3::NEG_Z,
            ),
            (
                [
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(hx, hy, -hz),
                    Vec3::new(hx, hy, hz),
                ],
                Vec3::X,
            ),
            (
                [
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(-hx, -hy, hz),
                    Vec3::new(-hx, hy, hz),
                    Vec3::new(-hx, hy, -hz),
                ],
                Vec3::NEG_X,
            ),
            (
                [
                    Vec3::new(-hx, hy, hz),
                    Vec3::new(hx, hy, hz),
                    Vec3::new(hx, hy, -hz),
                    Vec3::new(-hx, hy, -hz),
                ],
                Vec3::Y,
            ),
            (
                [
                    Vec3::new(-hx, -hy, -hz),
                    Vec3::new(hx, -hy, -hz),
                    Vec3::new(hx, -hy, hz),
                    Vec3::new(-hx, -hy, hz),
                ],
                Vec3::NEG_Y,
            ),
        ];

        for (pts, n) in faces {
            let p0 = xform.transform_point3(pts[0]);
            let p1 = xform.transform_point3(pts[1]);
            let p2 = xform.transform_point3(pts[2]);
            let p3 = xform.transform_point3(pts[3]);
            let wn = xform.transform_vector3(n).normalize_or_zero();
            self.push_quad(p0, p1, p2, p3, wn, uv, color, emissive);
        }
    }
}

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// Build the complete static procedural 3D office shell, central spine, per-host corridors &
/// private offices, break room, connecting executive corridor, separate CFO Executive Building,
/// desks, chairs, filing cabinets, overhead fluorescent fixtures, and `"THE WORK IS IMPORTANT"` banner.
pub fn build_static_office_mesh(layout: &OfficeLayout) -> MeshBuilder {
    let mut mb = MeshBuilder::default();

    // 1. Tiled Floor per discrete `FloorZone` (leaving true dark obsidian void between buildings,
    //    corridors, and separate per-host offices).
    let step = 2.0f32;
    for zone in &layout.floor_zones {
        let (uv, tint) = match zone.kind {
            FloorZoneKind::BreakRoom => (tiles::BREAK_FLOOR, WHITE),
            FloorZoneKind::CfoCorridor | FloorZoneKind::CfoOffice => (tiles::CFO_FLOOR, WHITE),
            FloorZoneKind::CommonHallway => (tiles::CARPET, [0.96, 0.98, 0.97, 1.0]),
            FloorZoneKind::HostCorridor { .. } => (tiles::CARPET, [1.05, 1.07, 1.04, 1.0]),
            FloorZoneKind::HostOffice { .. } => (tiles::CARPET, WHITE),
        };
        let b = zone.bounds;
        let mut x = b.min_x;
        while x < b.max_x - 0.01 {
            let nx = (x + step).min(b.max_x);
            let mut z = b.min_z;
            while z < b.max_z - 0.01 {
                let nz = (z + step).min(b.max_z);
                mb.push_floor_quad(x, nx, z, nz, 0.0, uv, tint, 0.0);
                z = nz;
            }
            x = nx;
        }
    }

    // Thick dark cutaway diorama slab bases strictly underneath each room, corridor, skybridge,
    // and separate CFO Executive Building (never covering exterior void gaps).
    let slab_col = [0.14, 0.16, 0.16, 1.0];
    let spine = layout.spine_bounds;
    // Hub west rooms slab (Northwest Lobby + Break Room)
    mb.push_box(
        Vec3::new(layout.min_x - 0.20, -0.35, layout.min_z - 0.20),
        Vec3::new(spine.min_x, -0.02, 7.50 + 0.18),
        tiles::SOLID_WHITE,
        slab_col,
        0.0,
    );
    // Central spine corridor slab
    mb.push_box(
        Vec3::new(spine.min_x, -0.35, layout.min_z - 0.20),
        Vec3::new(spine.max_x + 0.18, -0.02, spine.max_z + 0.18),
        tiles::SOLID_WHITE,
        slab_col,
        0.0,
    );
    // West wall base strip south of Break Room when spine extends past z=7.50
    if spine.max_z > 7.50 + 1e-3 {
        mb.push_box(
            Vec3::new(spine.min_x - 0.16, -0.35, 7.50 + 0.18),
            Vec3::new(spine.min_x, -0.02, spine.max_z + 0.18),
            tiles::SOLID_WHITE,
            slab_col,
            0.0,
        );
    }
    // Individual slabs for each host corridor and its private office island
    for (idx, pod) in layout.host_pods.iter().enumerate() {
        let hcb = pod.corridor.bounds;
        let ob = pod.bounds;
        let north_t = if idx == 0 { 0.20 } else { 0.16 };
        if ob.min_x - 0.16 > spine.max_x + 0.18 + 1e-3 {
            mb.push_box(
                Vec3::new(spine.max_x + 0.18, -0.35, hcb.min_z - 0.16),
                Vec3::new(ob.min_x - 0.16, -0.02, hcb.max_z + 0.18),
                tiles::SOLID_WHITE,
                slab_col,
                0.0,
            );
        }
        mb.push_box(
            Vec3::new(ob.min_x - 0.16, -0.35, ob.min_z - north_t),
            Vec3::new(ob.max_x + 0.18, -0.02, ob.max_z + 0.18),
            tiles::SOLID_WHITE,
            slab_col,
            0.0,
        );
    }
    // Executive Skybridge Corridor underside structural deck + dark bronze fascia trim & cross-beams.
    let cb = layout.cfo_corridor.bounds;
    let cfo_b = layout.cfo_office.bounds;
    mb.push_box(
        Vec3::new(cb.min_x + 0.18, -0.28, cb.min_z - 0.16),
        Vec3::new(cb.max_x - 0.20, -0.02, cb.max_z + 0.16),
        tiles::SOLID_WHITE,
        [0.17, 0.16, 0.15, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(cb.min_x + 0.18, -0.24, cb.max_z + 0.16),
        Vec3::new(cb.max_x - 0.20, -0.05, cb.max_z + 0.19),
        tiles::SOLID_WHITE,
        [0.44, 0.35, 0.20, 1.0],
        0.0,
    );
    for bx in [-14.40f32, -12.80, -11.20] {
        mb.push_box(
            Vec3::new(bx - 0.12, -0.36, cb.min_z - 0.18),
            Vec3::new(bx + 0.12, -0.28, cb.max_z + 0.18),
            tiles::SOLID_WHITE,
            [0.24, 0.23, 0.21, 1.0],
            0.0,
        );
    }
    // Separate CFO Executive Building foundation slab with warm dark espresso-bronze plinth.
    mb.push_box(
        Vec3::new(cfo_b.min_x - 0.20, -0.35, cfo_b.min_z - 0.20),
        Vec3::new(cfo_b.max_x + 0.18, -0.02, cfo_b.max_z + 0.18),
        tiles::SOLID_WHITE,
        [0.16, 0.14, 0.13, 1.0],
        0.0,
    );

    // 2. Structural walls, corridor partitions, host office shells & open-entrance cubicle dividers.
    for w in &layout.walls {
        let (uv, tint, cap_tint) = match w.kind {
            WallKind::OuterBack => (
                tiles::WALL_PLASTER,
                WHITE,
                [0.24, 0.26, 0.25, 1.0],
            ),
            WallKind::OuterCutawayTrim => (
                tiles::SOLID_WHITE,
                [0.28, 0.30, 0.29, 1.0],
                [0.22, 0.24, 0.23, 1.0],
            ),
            WallKind::BreakRoomPartition => (
                tiles::WALL_PLASTER,
                [0.96, 0.96, 0.93, 1.0],
                [0.28, 0.30, 0.29, 1.0],
            ),
            WallKind::CfoOfficePartition | WallKind::CorridorGlassWall => (
                tiles::WALL_PLASTER,
                [0.95, 0.94, 0.89, 1.0],
                [0.32, 0.23, 0.17, 1.0],
            ),
            WallKind::CorridorCutawayRail => (
                tiles::WALL_PLASTER,
                [0.93, 0.91, 0.86, 1.0],
                [0.36, 0.24, 0.17, 1.0],
            ),
            WallKind::CorridorWall => (
                tiles::WALL_PLASTER,
                [0.97, 0.98, 0.95, 1.0],
                [0.26, 0.29, 0.28, 1.0],
            ),
            WallKind::HostOfficeWall => (
                tiles::WALL_PLASTER,
                [0.96, 0.96, 0.93, 1.0],
                [0.25, 0.28, 0.27, 1.0],
            ),
            WallKind::CubicleDivider => (
                tiles::CUBICLE_FABRIC,
                WHITE,
                [0.42, 0.44, 0.42, 1.0],
            ),
        };

        let x0 = w.min_x;
        let x1 = w.max_x;
        let z0 = w.min_z;
        let z1 = w.max_z;
        let dx = x1 - x0;
        let dz = z1 - z0;

        if x1 <= x0 + 1e-4 || z1 <= z0 + 1e-4 {
            continue;
        }

        // Sleek panoramic skybridge glass wall on the North side of the Executive Corridor:
        // solid lower plaster + mahogany wainscoting sill + dark-bronze window mullions overlooking
        // the exterior void + upper cornice transom.
        if w.kind == WallKind::CorridorGlassWall && dx > dz {
            let sill_y = 0.94;
            let top_y = 2.22;
            let mullion_col = [0.24, 0.19, 0.15, 1.0];
            mb.push_box(
                Vec3::new(x0, 0.0, z0),
                Vec3::new(x1, sill_y, z1),
                uv,
                tint,
                0.0,
            );
            mb.push_box(
                Vec3::new(x0, sill_y, z0 - 0.015),
                Vec3::new(x1, sill_y + 0.045, z1 + 0.015),
                tiles::CFO_MAHOGANY,
                WHITE,
                0.0,
            );
            // 4 glazed skybridge bays separated by crisp dark-bronze vertical mullions.
            let bays = 4usize;
            for i in 0..=bays {
                let t = i as f32 / bays as f32;
                let mx = x0 + dx * t;
                let (mx0, mx1) = if i == 0 {
                    (x0, x0 + 0.08)
                } else if i == bays {
                    (x1 - 0.08, x1)
                } else {
                    (mx - 0.035, mx + 0.035)
                };
                mb.push_box(
                    Vec3::new(mx0, sill_y + 0.045, z0),
                    Vec3::new(mx1, top_y, z1),
                    tiles::SOLID_WHITE,
                    mullion_col,
                    0.0,
                );
            }
            // Upper transom header + dark mahogany cutaway cap.
            mb.push_box(
                Vec3::new(x0, top_y, z0),
                Vec3::new(x1, w.height, z1),
                uv,
                tint,
                0.0,
            );
            mb.push_box(
                Vec3::new(x0, w.height, z0),
                Vec3::new(x1, w.height + 0.045, z1),
                tiles::SOLID_WHITE,
                cap_tint,
                0.0,
            );
            continue;
        }

        // Low cutaway balustrade along the South (camera-facing) side of the Executive Corridor
        // so isometric sightlines watch the manager cross cleanly between the two buildings.
        if w.kind == WallKind::CorridorCutawayRail && dx > dz {
            mb.push_box(
                Vec3::new(x0, 0.0, z0),
                Vec3::new(x1, w.height, z1),
                uv,
                tint,
                0.0,
            );
            mb.push_box(
                Vec3::new(x0, w.height, z0 - 0.015),
                Vec3::new(x1, w.height + 0.048, z1 + 0.015),
                tiles::CFO_MAHOGANY,
                WHITE,
                0.0,
            );
            // Short cutaway bronze mullion stubs aligned with the north skybridge bays.
            let bays = 4usize;
            for i in 1..bays {
                let mx = x0 + dx * (i as f32 / bays as f32);
                mb.push_box(
                    Vec3::new(mx - 0.032, w.height + 0.048, z0 + 0.02),
                    Vec3::new(mx + 0.032, w.height + 0.22, z1 - 0.02),
                    tiles::SOLID_WHITE,
                    [0.26, 0.20, 0.16, 1.0],
                    0.0,
                );
            }
            continue;
        }

        // Executive wainscoting trim band on the separate CFO Building's solid east-north facade
        // so the mounted brass "CFO OFFICE" plaque sits flush against a crisp executive wall.
        if w.kind == WallKind::CfoOfficePartition && dz > dx {
            mb.push_box(
                Vec3::new(x0, 0.0, z0),
                Vec3::new(x1, w.height, z1),
                uv,
                tint,
                0.0,
            );
            mb.push_box(
                Vec3::new(x0 - 0.015, 0.96, z0),
                Vec3::new(x1 + 0.015, 1.01, z1),
                tiles::CFO_MAHOGANY,
                WHITE,
                0.0,
            );
            mb.push_box(
                Vec3::new(x0, w.height, z0),
                Vec3::new(x1, w.height + 0.045, z1),
                tiles::SOLID_WHITE,
                cap_tint,
                0.0,
            );
            continue;
        }

        mb.push_box(
            Vec3::new(x0, 0.0, z0),
            Vec3::new(x1, w.height, z1),
            uv,
            tint,
            0.0,
        );
        // Clean dark cutaway trim cap flush with the wall's exact footprint so T/L corners never overlap.
        mb.push_box(
            Vec3::new(x0, w.height, z0),
            Vec3::new(x1, w.height + 0.045, z1),
            tiles::SOLID_WHITE,
            cap_tint,
            0.0,
        );
    }

    // 3. Wall-mounted per-room institutional slogan banner quads are emitted by
    //    `build_room_banners_mesh` using the dedicated per-room banner texture atlas
    //    (their 3D plaque frames sit inside `build_host_corridor_and_doorway` below).

    // 3b. Exclusive Framed 3D Wall Kanban Board inside every machine's dedicated private office.
    for (pod, board) in layout.kanban_boards() {
        build_wall_kanban_board(&mut mb, board, pod.accent_color);
    }

    // 4. Break Room details (Doorway lintel + door + sign + kitchenette + fridge + coffee + table + chairs + clock).
    build_break_room(&mut mb);

    // 4b. Executive Corridor Portals & Separate CFO Executive Building interior.
    build_cfo_office(&mut mb, &layout.cfo_corridor, &layout.cfo_office);

    // 4c. Per-host corridor accent stripes, framed office doorways, lintels & office back-wall accents.
    for (idx, pod) in layout.host_pods.iter().enumerate() {
        build_host_corridor_and_doorway(&mut mb, pod, idx == 0);
    }

    // 5. All dynamic open-entrance Cubicle Desks, Keyboards, Chairs, Corkboards, and Desk Clutter.
    for slot in &layout.cubicles {
        build_cubicle_furniture(&mut mb, slot);
    }

    // 6. Filing Cabinets.
    for cab in &layout.filing_cabinets {
        build_filing_cabinet(&mut mb, cab.pos, cab.yaw);
    }

    // 7. Suspended Overhead Fluorescent Fixtures.
    for light in &layout.lights {
        build_fluorescent_fixture(&mut mb, light.pos, light.length, light.along_z);
    }

    mb
}

/// Build architectural details for one host's connecting corridor & private office entrance:
/// color-coded corridor wall accent stripe, framed doorway jambs + overhead lintel, metallic
/// threshold strip, and host-tinted interior back-wall stripe.
fn build_host_corridor_and_doorway(mb: &mut MeshBuilder, pod: &HostPod, is_flagship: bool) {
    let cb = pod.corridor.bounds;
    let ob = pod.bounds;
    let wall_t = 0.16;
    let wall_h = pod.corridor.doorway_wall_height;
    let accent = if mid_core::is_swarm_host_name(&pod.host_name) {
        [0.64, 0.44, 0.96, 1.0]
    } else if !pod.connected {
        [0.62, 0.34, 0.34, 1.0]
    } else {
        pod.accent_color
    };

    // 1. Severance-style color-coded institutional stripe along the corridor's North wall (+Z interior face).
    let corr_x0 = cb.min_x + 0.08;
    let corr_x1 = ob.min_x - wall_t - 0.04;
    if corr_x1 > corr_x0 + 0.1 {
        mb.push_box(
            Vec3::new(corr_x0, 1.18, cb.min_z),
            Vec3::new(corr_x1, 1.27, cb.min_z + 0.018),
            tiles::SOLID_WHITE,
            accent,
            0.12,
        );
        // Subtle dark anodized baseboard trim along corridor north wall
        mb.push_box(
            Vec3::new(cb.min_x, 0.0, cb.min_z),
            Vec3::new(ob.min_x - wall_t, 0.10, cb.min_z + 0.015),
            tiles::SOLID_WHITE,
            [0.24, 0.27, 0.26, 1.0],
            0.0,
        );
    }

    // 2. Host Office Doorway Header Lintel (X = ob.min_x - wall_t .. ob.min_x, Z = cb.min_z .. cb.max_z, Y = 2.08..wall_h).
    let door_x0 = ob.min_x - wall_t;
    let door_x1 = ob.min_x;
    mb.push_box(
        Vec3::new(door_x0, 2.08, cb.min_z),
        Vec3::new(door_x1, wall_h, cb.max_z),
        tiles::WALL_PLASTER,
        [0.96, 0.96, 0.93, 1.0],
        0.0,
    );
    // Matching dark cutaway top cap over the doorway lintel
    mb.push_box(
        Vec3::new(door_x0, wall_h, cb.min_z),
        Vec3::new(door_x1, wall_h + 0.045, cb.max_z),
        tiles::SOLID_WHITE,
        [0.25, 0.28, 0.27, 1.0],
        0.0,
    );

    // 3. Dark anodized corporate doorway frame jamb posts + overhead transom bar.
    let frame_col = [0.24, 0.27, 0.29, 1.0];
    mb.push_box(
        Vec3::new(door_x0 - 0.012, 0.0, cb.min_z),
        Vec3::new(door_x1 + 0.012, 2.08, cb.min_z + 0.075),
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );
    mb.push_box(
        Vec3::new(door_x0 - 0.012, 0.0, cb.max_z - 0.075),
        Vec3::new(door_x1 + 0.012, 2.08, cb.max_z),
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );
    mb.push_box(
        Vec3::new(door_x0 - 0.012, 2.01, cb.min_z + 0.075),
        Vec3::new(door_x1 + 0.012, 2.08, cb.max_z - 0.075),
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );
    // Host-colored transom header badge on BOTH sides of the doorway lintel (visible in Iso & Chase!).
    mb.push_box(
        Vec3::new(door_x0 - 0.018, 2.13, cb.min_z + 0.18),
        Vec3::new(door_x0, 2.25, cb.max_z - 0.18),
        tiles::SOLID_WHITE,
        accent,
        0.35,
    );
    mb.push_box(
        Vec3::new(door_x1, 2.13, cb.min_z + 0.18),
        Vec3::new(door_x1 + 0.018, 2.25, cb.max_z - 0.18),
        tiles::SOLID_WHITE,
        accent,
        0.35,
    );
    // Flush metallic doorway threshold strip on the floor
    mb.push_floor_quad(
        door_x0,
        door_x1,
        cb.min_z + 0.075,
        cb.max_z - 0.075,
        0.002,
        tiles::SOLID_WHITE,
        [0.42, 0.45, 0.45, 1.0],
        0.0,
    );

    // 4. Institutional color-coded wainscot accent band along every Host Office's North interior
    //    wall, positioned cleanly below the room's wall-mounted slogan banner.
    let (stripe_y0, stripe_y1) = if is_flagship {
        (1.40, 1.47)
    } else {
        (1.34, 1.40)
    };
    mb.push_box(
        Vec3::new(ob.min_x + 0.20, stripe_y0, ob.min_z),
        Vec3::new(ob.max_x - 0.20, stripe_y1, ob.min_z + 0.018),
        tiles::SOLID_WHITE,
        accent,
        0.14,
    );

    // 5. Framed dark anodized backing plaque for this room's unique wall slogan banner
    //    (printed face quad sits flush 6mm proud at `pod.banner.center.z` in `build_room_banners_mesh`).
    let bc = pod.banner.center;
    let pad = 0.025;
    mb.push_box(
        Vec3::new(
            bc.x - pod.banner.half_width - pad,
            bc.y - pod.banner.half_height - pad,
            ob.min_z + 0.005,
        ),
        Vec3::new(
            bc.x + pod.banner.half_width + pad,
            bc.y + pod.banner.half_height + pad,
            ob.min_z + 0.024,
        ),
        tiles::SOLID_WHITE,
        [0.24, 0.27, 0.26, 1.0],
        0.0,
    );
}

/// Build the textured front-face quads for every host office room's unique slogan banner.
/// Rendered with the dedicated per-room banner texture atlas (`build_room_banner_atlas`).
pub fn build_room_banners_mesh(layout: &OfficeLayout, banner_uvs: &[AtlasUv]) -> MeshBuilder {
    let mut mb = MeshBuilder::default();
    for (pod, &uv) in layout.host_pods.iter().zip(banner_uvs.iter()) {
        let bc = pod.banner.center;
        let bw = pod.banner.half_width;
        let bh = pod.banner.half_height;
        mb.push_quad(
            Vec3::new(bc.x - bw, bc.y - bh, bc.z),
            Vec3::new(bc.x + bw, bc.y - bh, bc.z),
            Vec3::new(bc.x + bw, bc.y + bh, bc.z),
            Vec3::new(bc.x - bw, bc.y + bh, bc.z),
            Vec3::Z,
            uv,
            WHITE,
            0.0,
        );
    }
    mb
}

#[inline]
fn board_point(board: &WallKanbanBoard, u: f32, v: f32, depth: f32) -> Vec3 {
    board.wall_origin() + board.right_axis() * u + Vec3::Y * v + board.normal * depth
}

#[allow(clippy::too_many_arguments)]
fn push_board_box(
    mb: &mut MeshBuilder,
    board: &WallKanbanBoard,
    u0: f32,
    u1: f32,
    v0: f32,
    v1: f32,
    d0: f32,
    d1: f32,
    uv: AtlasUv,
    color: [f32; 4],
    emissive: f32,
) {
    let p_a = board_point(board, u0, v0, d0);
    let p_b = board_point(board, u1, v1, d1);
    mb.push_box(p_a.min(p_b), p_a.max(p_b), uv, color, emissive);
}

/// Build an exclusive framed 3D wall-mounted Kanban board inside a machine's office with zero z-fighting.
fn build_wall_kanban_board(
    mb: &mut MeshBuilder,
    board: &WallKanbanBoard,
    host_accent: [f32; 4],
) {
    let hw = board.width * 0.5;
    let hh = board.height * 0.5;

    // Stand cleanly off the mounting wall plane (`wall_origin`) so there is zero z-fighting.
    let d_back = 0.008;
    let d_board = 0.044;
    let d_face = 0.048;
    let d_frame = 0.076;
    let frame_t = 0.060;

    let frame_col = [0.22, 0.25, 0.27, 1.0];
    let trim_col = [0.34, 0.38, 0.40, 1.0];

    // Solid backing panel behind the Kanban surface.
    push_board_box(
        mb,
        board,
        -hw,
        hw,
        -hh,
        hh,
        d_back,
        d_board,
        tiles::SOLID_WHITE,
        [0.18, 0.21, 0.23, 1.0],
        0.0,
    );

    // 4 non-overlapping anodized slate frame rails around the perimeter.
    // Top rail
    push_board_box(
        mb,
        board,
        -hw - frame_t,
        hw + frame_t,
        hh,
        hh + frame_t,
        d_back,
        d_frame,
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );
    // Machine-colored accent header strip inset on the front of the top rail so each machine's
    // exclusive Kanban board visibly carries its host office's institutional accent color.
    push_board_box(
        mb,
        board,
        -hw + 0.04,
        hw - 0.04,
        hh + 0.014,
        hh + frame_t - 0.014,
        d_frame,
        d_frame + 0.006,
        tiles::SOLID_WHITE,
        host_accent,
        0.30,
    );
    // Bottom rail
    push_board_box(
        mb,
        board,
        -hw - frame_t,
        hw + frame_t,
        -hh - frame_t,
        -hh,
        d_back,
        d_frame,
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );
    // Left rail (strictly between -hh..hh)
    push_board_box(
        mb,
        board,
        -hw - frame_t,
        -hw,
        -hh,
        hh,
        d_back,
        d_frame,
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );
    // Right rail (strictly between -hh..hh)
    push_board_box(
        mb,
        board,
        hw,
        hw + frame_t,
        -hh,
        hh,
        d_back,
        d_frame,
        tiles::SOLID_WHITE,
        frame_col,
        0.0,
    );

    // Aluminum dry-erase marker tray ledge along the bottom front of the frame.
    push_board_box(
        mb,
        board,
        -hw + 0.14,
        hw - 0.14,
        -hh - frame_t,
        -hh - frame_t + 0.030,
        d_frame,
        d_frame + 0.075,
        tiles::SOLID_WHITE,
        trim_col,
        0.0,
    );
    // Small whiteboard eraser & three colored markers resting on the tray.
    push_board_box(
        mb,
        board,
        -hw + 0.28,
        -hw + 0.42,
        -hh - frame_t + 0.030,
        -hh - frame_t + 0.064,
        d_frame + 0.012,
        d_frame + 0.062,
        tiles::SOLID_WHITE,
        [0.18, 0.20, 0.22, 1.0],
        0.0,
    );
    for &(mu, col) in &[
        (-hw + 0.52, [0.22, 0.56, 0.92, 1.0]),
        (-hw + 0.68, [0.88, 0.30, 0.26, 1.0]),
        (-hw + 0.84, [0.26, 0.78, 0.46, 1.0]),
    ] {
        push_board_box(
            mb,
            board,
            mu,
            mu + 0.11,
            -hh - frame_t + 0.030,
            -hh - frame_t + 0.048,
            d_frame + 0.022,
            d_frame + 0.044,
            tiles::SOLID_WHITE,
            col,
            0.0,
        );
    }

    // Textured 4-column Kanban board face facing `board.normal` (4mm proud of backing panel).
    mb.push_quad(
        board_point(board, -hw, -hh, d_face),
        board_point(board, hw, -hh, d_face),
        board_point(board, hw, hh, d_face),
        board_point(board, -hw, hh, d_face),
        board.normal,
        tiles::KANBAN_BOARD,
        WHITE,
        0.0,
    );

    // Slim overhead gallery light sconce bar mounted above the top frame rail.
    push_board_box(
        mb,
        board,
        -hw + 0.36,
        hw - 0.36,
        hh + frame_t + 0.05,
        hh + frame_t + 0.095,
        d_back,
        d_frame + 0.12,
        tiles::SOLID_WHITE,
        trim_col,
        0.0,
    );
    push_board_box(
        mb,
        board,
        -hw + 0.40,
        hw - 0.40,
        hh + frame_t + 0.036,
        hh + frame_t + 0.05,
        d_frame + 0.02,
        d_frame + 0.10,
        tiles::FLUORESCENT,
        [0.94, 1.0, 0.96, 1.0],
        0.9,
    );
}

fn build_break_room(mb: &mut MeshBuilder) {
    // Doorway header above break room doorway (X = -5.96..-5.80, Z = 2.30..3.90, Y = 2.08..2.35).
    // Butts cleanly against br_right_top (max_z=2.30) and br_right_bot (min_z=3.90) with zero overlap.
    mb.push_box(
        Vec3::new(-5.96, 2.08, 2.30),
        Vec3::new(-5.80, 2.35, 3.90),
        tiles::WALL_PLASTER,
        [0.95, 0.95, 0.92, 1.0],
        0.0,
    );
    // Matching top cap over doorway lintel
    mb.push_box(
        Vec3::new(-5.96, 2.35, 2.30),
        Vec3::new(-5.80, 2.395, 3.90),
        tiles::SOLID_WHITE,
        [0.28, 0.30, 0.29, 1.0],
        0.0,
    );
    // Wooden door frame jamb posts strictly inside doorway opening (y=0..2.08, z=2.30..2.38 and 3.82..3.90).
    mb.push_box(
        Vec3::new(-5.97, 0.0, 2.30),
        Vec3::new(-5.79, 2.08, 2.38),
        tiles::WOOD_DOOR,
        [0.85, 0.80, 0.72, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-5.97, 0.0, 3.82),
        Vec3::new(-5.79, 2.08, 3.90),
        tiles::WOOD_DOOR,
        [0.85, 0.80, 0.72, 1.0],
        0.0,
    );
    // Slightly ajar wooden door swung inward into break room so player can walk right through!
    let door_xform =
        Mat4::from_translation(Vec3::new(-6.26, 1.02, 2.66)) * Mat4::from_rotation_y(0.75);
    mb.push_box_xform(
        door_xform,
        Vec3::new(0.04, 1.02, 0.44),
        tiles::WOOD_DOOR,
        WHITE,
        0.0,
    );

    // "BREAK ROOM" wall plaque on exterior partition wall facing +X toward the main bullpen.
    mb.push_quad(
        Vec3::new(-5.78, 1.56, 2.02),
        Vec3::new(-5.78, 1.56, 0.56),
        Vec3::new(-5.78, 2.06, 0.56),
        Vec3::new(-5.78, 2.06, 2.02),
        Vec3::X,
        tiles::BREAK_SIGN,
        WHITE,
        0.0,
    );

    // L-shaped wooden kitchenette counter along X = -9.94..-9.12 and Z = 0.30..1.08 (non-overlapping).
    mb.push_box(
        Vec3::new(-9.94, 0.0, 0.30),
        Vec3::new(-9.12, 0.88, 4.25),
        tiles::KITCHEN_CABINET,
        WHITE,
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.12, 0.0, 0.30),
        Vec3::new(-7.22, 0.88, 1.08),
        tiles::KITCHEN_CABINET,
        WHITE,
        0.0,
    );
    // Dark slate counter tops (non-overlapping: back counter starts at x = -9.08).
    mb.push_box(
        Vec3::new(-9.96, 0.88, 0.28),
        Vec3::new(-9.08, 0.94, 4.30),
        tiles::SOLID_WHITE,
        [0.34, 0.36, 0.35, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.08, 0.88, 0.28),
        Vec3::new(-7.18, 0.94, 1.12),
        tiles::SOLID_WHITE,
        [0.34, 0.36, 0.35, 1.0],
        0.0,
    );
    // Stainless sink basin on left counter
    mb.push_box(
        Vec3::new(-9.76, 0.94, 2.25),
        Vec3::new(-9.24, 0.97, 2.95),
        tiles::SOLID_WHITE,
        [0.64, 0.68, 0.68, 1.0],
        0.0,
    );
    // Commercial 90s drip coffee station on left counter centered at (-9.55, 0.94, 3.58)
    // Hotplate base
    mb.push_box(
        Vec3::new(-9.78, 0.94, 3.36),
        Vec3::new(-9.32, 1.00, 3.80),
        tiles::SOLID_WHITE,
        [0.24, 0.25, 0.26, 1.0],
        0.0,
    );
    // Rear water reservoir column
    mb.push_box(
        Vec3::new(-9.78, 1.00, 3.38),
        Vec3::new(-9.57, 1.38, 3.78),
        tiles::SOLID_WHITE,
        [0.28, 0.30, 0.31, 1.0],
        0.0,
    );
    // Upper brew-head overhang with stainless trim
    mb.push_box(
        Vec3::new(-9.78, 1.27, 3.38),
        Vec3::new(-9.32, 1.38, 3.78),
        tiles::SOLID_WHITE,
        [0.34, 0.36, 0.38, 1.0],
        0.0,
    );
    // Front coffee maker faceplate facing +X (slightly proud of rear reservoir)
    mb.push_quad(
        Vec3::new(-9.565, 1.01, 3.76),
        Vec3::new(-9.565, 1.01, 3.40),
        Vec3::new(-9.565, 1.37, 3.40),
        Vec3::new(-9.565, 1.37, 3.76),
        Vec3::X,
        tiles::COFFEE_MAKER,
        WHITE,
        0.0,
    );
    // Glass carafe resting on the warming plate (dark roast bottom + glass top + handle)
    mb.push_box(
        Vec3::new(-9.53, 1.00, 3.48),
        Vec3::new(-9.37, 1.12, 3.68),
        tiles::SOLID_WHITE,
        [0.24, 0.14, 0.09, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.53, 1.12, 3.48),
        Vec3::new(-9.37, 1.21, 3.68),
        tiles::SOLID_WHITE,
        [0.64, 0.70, 0.72, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.37, 1.04, 3.55),
        Vec3::new(-9.32, 1.18, 3.61),
        tiles::SOLID_WHITE,
        [0.16, 0.16, 0.17, 1.0],
        0.0,
    );
    // Clean ceramic corporate mugs lined up beside the coffee maker (Z = 3.06..3.30)
    for &(mx, mz, tint) in &[
        (-9.42f32, 3.10f32, [0.92, 0.90, 0.85, 1.0]),
        (-9.60, 3.16, [0.80, 0.86, 0.84, 1.0]),
        (-9.42, 3.24, [0.94, 0.92, 0.88, 1.0]),
    ] {
        build_coffee_mug(mb, Mat4::from_translation(Vec3::new(mx, 0.94, mz)), tint, false);
    }
    // Sugar & creamer canisters + stirrer jar on counter south of brewer (Z = 3.88..4.16)
    mb.push_box(
        Vec3::new(-9.70, 0.94, 3.88),
        Vec3::new(-9.54, 1.13, 4.04),
        tiles::SOLID_WHITE,
        [0.86, 0.82, 0.72, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.71, 1.13, 3.87),
        Vec3::new(-9.53, 1.17, 4.05),
        tiles::SOLID_WHITE,
        [0.42, 0.30, 0.22, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.46, 0.94, 3.92),
        Vec3::new(-9.32, 1.10, 4.06),
        tiles::SOLID_WHITE,
        [0.72, 0.80, 0.78, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(-9.52, 0.94, 4.10),
        Vec3::new(-9.40, 1.07, 4.22),
        tiles::SOLID_WHITE,
        [0.34, 0.36, 0.38, 1.0],
        0.0,
    );
    // "COFFEE STATION // FUEL IS MANDATORY" placard on west wall above coffee maker
    mb.push_quad(
        Vec3::new(-9.97, 1.54, 4.28),
        Vec3::new(-9.97, 1.54, 3.12),
        Vec3::new(-9.97, 1.88, 3.12),
        Vec3::new(-9.97, 1.88, 4.28),
        Vec3::X,
        tiles::COFFEE_SIGN,
        WHITE,
        0.0,
    );
    // Microwave on back counter
    mb.push_box(
        Vec3::new(-8.60, 0.94, 0.42),
        Vec3::new(-7.85, 1.32, 0.92),
        tiles::MICROWAVE,
        WHITE,
        0.0,
    );
    // Retro Silver Refrigerator positioned cleanly at x = -6.95..-6.05 matching its office.rs collider!
    mb.push_box(
        Vec3::new(-6.95, 0.0, 0.35),
        Vec3::new(-6.05, 1.92, 1.18),
        tiles::SOLID_WHITE,
        [0.74, 0.76, 0.75, 1.0],
        0.0,
    );
    // Fridge detailed front panel facing +Z (1.5cm proud at z = 1.195 to prevent z-fighting).
    mb.push_quad(
        Vec3::new(-6.95, 0.02, 1.195),
        Vec3::new(-6.05, 0.02, 1.195),
        Vec3::new(-6.05, 1.90, 1.195),
        Vec3::new(-6.95, 1.90, 1.195),
        Vec3::Z,
        tiles::FRIDGE_FRONT,
        WHITE,
        0.0,
    );

    // Wall Clock on X = -9.98 wall facing +X
    mb.push_quad(
        Vec3::new(-9.97, 1.92, 3.25),
        Vec3::new(-9.97, 1.92, 2.65),
        Vec3::new(-9.97, 2.52, 2.65),
        Vec3::new(-9.97, 2.52, 3.25),
        Vec3::X,
        tiles::CLOCK_FACE,
        WHITE,
        0.0,
    );

    // Square Break Table + Two Muted-Teal Chairs
    let tx = -7.8;
    let tz = 5.35;
    mb.push_box(
        Vec3::new(tx - 0.55, 0.72, tz - 0.55),
        Vec3::new(tx + 0.55, 0.78, tz + 0.55),
        tiles::DESK_LAMINATE,
        [0.92, 0.92, 0.88, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(tx - 0.08, 0.0, tz - 0.08),
        Vec3::new(tx + 0.08, 0.72, tz + 0.08),
        tiles::SOLID_WHITE,
        [0.32, 0.34, 0.34, 1.0],
        0.0,
    );
    // Corporate pastry / donut box + napkin stack on the break table
    let box_xform =
        Mat4::from_translation(Vec3::new(tx + 0.08, 0.815, tz - 0.06)) * Mat4::from_rotation_y(0.24);
    mb.push_box_xform(
        box_xform,
        Vec3::new(0.17, 0.035, 0.14),
        tiles::SOLID_WHITE,
        [0.92, 0.82, 0.80, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(tx - 0.32, 0.78, tz + 0.10),
        Vec3::new(tx - 0.16, 0.815, tz + 0.24),
        tiles::SOLID_WHITE,
        [0.94, 0.93, 0.88, 1.0],
        0.0,
    );
    for &(cx, cz, back_dx) in &[(tx - 0.72, tz, -0.18), (tx + 0.72, tz, 0.18)] {
        let teal = [0.34, 0.48, 0.46, 1.0];
        mb.push_box(
            Vec3::new(cx - 0.22, 0.42, cz - 0.22),
            Vec3::new(cx + 0.22, 0.48, cz + 0.22),
            tiles::SOLID_WHITE,
            teal,
            0.0,
        );
        mb.push_box(
            Vec3::new(cx + back_dx - 0.04, 0.48, cz - 0.22),
            Vec3::new(cx + back_dx + 0.04, 0.90, cz + 0.22),
            tiles::SOLID_WHITE,
            teal,
            0.0,
        );
        for &(lx, lz) in &[(-0.17, -0.17), (0.17, -0.17), (-0.17, 0.17), (0.17, 0.17)] {
            mb.push_box(
                Vec3::new(cx + lx - 0.025, 0.0, cz + lz - 0.025),
                Vec3::new(cx + lx + 0.025, 0.42, cz + lz + 0.025),
                tiles::SOLID_WHITE,
                [0.24, 0.26, 0.26, 1.0],
                0.0,
            );
        }
    }
}

/// Build the Main Building's West Corridor Portal, the separate CFO Executive Building's East
/// doorway & signage, and the full executive interior (framed financial metrics wall chart,
/// mahogany desk with banker's lamp & ledgers, high-back executive leather chair, north credenza,
/// twin guest briefing chairs, and twin corner ficus plants).
fn build_cfo_office(mb: &mut MeshBuilder, corridor: &CfoCorridor, cfo: &CfoOffice) {
    let cb = corridor.bounds;
    let b = cfo.bounds;

    // A. Main Building West Corridor Portal (`X = cb.max_x - 0.20 .. cb.max_x`, `Z = cb.min_z .. cb.max_z`).
    // Upper plaster lintel bridging `main_west_north` and `main_west_south` cleanly from Y=2.35..3.15.
    mb.push_box(
        Vec3::new(cb.max_x - 0.20, 2.35, cb.min_z),
        Vec3::new(cb.max_x, 3.15, cb.max_z),
        tiles::WALL_PLASTER,
        WHITE,
        0.0,
    );
    mb.push_box(
        Vec3::new(cb.max_x - 0.20, 3.15, cb.min_z),
        Vec3::new(cb.max_x, 3.195, cb.max_z),
        tiles::SOLID_WHITE,
        [0.24, 0.26, 0.25, 1.0],
        0.0,
    );
    // Mahogany executive portal frame on Main Building side
    mb.push_box(
        Vec3::new(cb.max_x - 0.21, 0.0, cb.min_z),
        Vec3::new(cb.max_x + 0.015, 2.35, cb.min_z + 0.08),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    mb.push_box(
        Vec3::new(cb.max_x - 0.21, 0.0, cb.max_z - 0.08),
        Vec3::new(cb.max_x + 0.015, 2.35, cb.max_z),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    mb.push_box(
        Vec3::new(cb.max_x - 0.21, 2.27, cb.min_z + 0.08),
        Vec3::new(cb.max_x + 0.015, 2.35, cb.max_z - 0.08),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    // Brass-trimmed "CFO OFFICE // AGENT ANALYTICS" directional plaque on Main Building West wall
    // directly beside the corridor portal (facing +X into the main lobby).
    mb.push_quad(
        Vec3::new(cb.max_x + 0.025, 1.56, cb.min_z - 0.22),
        Vec3::new(cb.max_x + 0.025, 1.56, cb.min_z - 1.52),
        Vec3::new(cb.max_x + 0.025, 2.04, cb.min_z - 1.52),
        Vec3::new(cb.max_x + 0.025, 2.04, cb.min_z - 0.22),
        Vec3::X,
        tiles::CFO_SIGN,
        WHITE,
        0.0,
    );

    // B. Separate CFO Executive Building East Entry Portal (`X = b.max_x .. b.max_x + 0.18`).
    // Mahogany door frame jambs + slim doorway header.
    mb.push_box(
        Vec3::new(b.max_x - 0.01, 2.08, cb.min_z),
        Vec3::new(b.max_x + 0.19, 2.35, cb.max_z),
        tiles::WALL_PLASTER,
        [0.95, 0.94, 0.89, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(b.max_x - 0.01, 2.35, cb.min_z),
        Vec3::new(b.max_x + 0.19, 2.395, cb.max_z),
        tiles::SOLID_WHITE,
        [0.32, 0.23, 0.17, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(b.max_x - 0.015, 0.0, cb.min_z),
        Vec3::new(b.max_x + 0.195, 2.08, cb.min_z + 0.08),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    mb.push_box(
        Vec3::new(b.max_x - 0.015, 0.0, cb.max_z - 0.08),
        Vec3::new(b.max_x + 0.195, 2.08, cb.max_z),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    // Wide-open mahogany executive door swung flat inward against the north jamb so both
    // isometric and chase cameras have a completely unobstructed view into the CFO Building.
    let door_xform = Mat4::from_translation(Vec3::new(b.max_x - 0.44, 1.02, cb.min_z + 0.05))
        * Mat4::from_rotation_y(1.52);
    mb.push_box_xform(
        door_xform,
        Vec3::new(0.04, 1.02, 0.42),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    // Matching brass plaque mounted on the separate CFO Building's east-north exterior facade.
    mb.push_quad(
        Vec3::new(b.max_x + 0.20, 1.56, cb.min_z - 0.24),
        Vec3::new(b.max_x + 0.20, 1.56, cb.min_z - 1.54),
        Vec3::new(b.max_x + 0.20, 2.04, cb.min_z - 1.54),
        Vec3::new(b.max_x + 0.20, 2.04, cb.min_z - 0.24),
        Vec3::X,
        tiles::CFO_SIGN,
        WHITE,
        0.0,
    );

    // C. Framed "Q4 AGENT METRICS // ROI" executive wall chart on the CFO Building West Back Wall.
    let west_x = b.min_x;
    let d = cfo.desk_pos;
    mb.push_box(
        Vec3::new(west_x + 0.015, 1.14, d.z - 1.45),
        Vec3::new(west_x + 0.065, 2.38, d.z + 1.45),
        tiles::CFO_MAHOGANY,
        [0.86, 0.80, 0.72, 1.0],
        0.0,
    );
    mb.push_quad(
        Vec3::new(west_x + 0.072, 1.20, d.z + 1.38),
        Vec3::new(west_x + 0.072, 1.20, d.z - 1.38),
        Vec3::new(west_x + 0.072, 2.32, d.z - 1.38),
        Vec3::new(west_x + 0.072, 2.32, d.z + 1.38),
        Vec3::X,
        tiles::CFO_WALL_CHART,
        WHITE,
        0.22,
    );

    // D. Executive Mahogany Desk centered at `cfo.desk_pos`, facing +X toward the corridor entrance.
    mb.push_box(
        Vec3::new(d.x - 0.55, 0.72, d.z - 0.98),
        Vec3::new(d.x + 0.55, 0.78, d.z + 0.98),
        tiles::CFO_MAHOGANY,
        WHITE,
        0.0,
    );
    // Twin executive drawer pedestals (-Z and +Z sides) + front modesty panel (+X face)
    mb.push_box(
        Vec3::new(d.x - 0.48, 0.0, d.z - 0.92),
        Vec3::new(d.x + 0.46, 0.72, d.z - 0.44),
        tiles::CFO_MAHOGANY,
        [0.88, 0.84, 0.80, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x - 0.48, 0.0, d.z + 0.44),
        Vec3::new(d.x + 0.46, 0.72, d.z + 0.92),
        tiles::CFO_MAHOGANY,
        [0.88, 0.84, 0.80, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x + 0.38, 0.12, d.z - 0.44),
        Vec3::new(d.x + 0.48, 0.72, d.z + 0.44),
        tiles::CFO_MAHOGANY,
        [0.80, 0.76, 0.72, 1.0],
        0.0,
    );
    // Executive dark emerald leather desk blotter pad
    mb.push_box(
        Vec3::new(d.x - 0.38, 0.78, d.z - 0.42),
        Vec3::new(d.x + 0.16, 0.795, d.z + 0.36),
        tiles::SOLID_WHITE,
        [0.12, 0.28, 0.22, 1.0],
        0.0,
    );
    // Brass triangular CFO desk nameplate facing +X toward visitor
    mb.push_box(
        Vec3::new(d.x + 0.28, 0.78, d.z - 0.22),
        Vec3::new(d.x + 0.42, 0.86, d.z + 0.20),
        tiles::SOLID_WHITE,
        [0.84, 0.68, 0.30, 1.0],
        0.08,
    );
    // Classic 90s emerald-glass Banker's Desk Lamp on the south-front corner of the desk!
    let lx = d.x + 0.26;
    let lz = d.z + 0.66;
    mb.push_box(
        Vec3::new(lx - 0.09, 0.78, lz - 0.09),
        Vec3::new(lx + 0.09, 0.82, lz + 0.09),
        tiles::SOLID_WHITE,
        [0.82, 0.66, 0.28, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(lx - 0.025, 0.82, lz - 0.025),
        Vec3::new(lx + 0.025, 1.08, lz + 0.025),
        tiles::SOLID_WHITE,
        [0.82, 0.66, 0.28, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(lx - 0.11, 1.06, lz - 0.14),
        Vec3::new(lx + 0.11, 1.16, lz + 0.14),
        tiles::SOLID_WHITE,
        [0.16, 0.68, 0.38, 1.0],
        0.82,
    );
    // Ledger stack + keyboard + executive coffee mug on desk
    mb.push_box(
        Vec3::new(d.x - 0.32, 0.78, d.z + 0.48),
        Vec3::new(d.x + 0.04, 0.90, d.z + 0.82),
        tiles::SOLID_WHITE,
        [0.24, 0.34, 0.30, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x - 0.30, 0.90, d.z + 0.50),
        Vec3::new(d.x + 0.02, 0.96, d.z + 0.80),
        tiles::SOLID_WHITE,
        [0.74, 0.56, 0.26, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x - 0.38, 0.795, d.z - 0.24),
        Vec3::new(d.x - 0.16, 0.825, d.z + 0.22),
        tiles::KEYBOARD,
        WHITE,
        0.0,
    );
    build_coffee_mug(
        mb,
        Mat4::from_translation(Vec3::new(d.x - 0.10, 0.78, d.z + 0.38)),
        [0.16, 0.34, 0.28, 1.0],
        true,
    );

    // E. High-back executive leather swivel chair behind desk at `cfo.chair_pos`, facing +X.
    let c = cfo.chair_pos;
    let leather = [0.22, 0.17, 0.15, 1.0];
    let brass_dark = [0.46, 0.38, 0.24, 1.0];
    mb.push_box(
        Vec3::new(c.x - 0.28, 0.030, c.z - 0.04),
        Vec3::new(c.x + 0.28, 0.078, c.z + 0.04),
        tiles::SOLID_WHITE,
        brass_dark,
        0.0,
    );
    mb.push_box(
        Vec3::new(c.x - 0.04, 0.032, c.z - 0.28),
        Vec3::new(c.x + 0.04, 0.080, c.z + 0.28),
        tiles::SOLID_WHITE,
        brass_dark,
        0.0,
    );
    mb.push_box(
        Vec3::new(c.x - 0.045, 0.08, c.z - 0.045),
        Vec3::new(c.x + 0.045, 0.45, c.z + 0.045),
        tiles::SOLID_WHITE,
        brass_dark,
        0.0,
    );
    mb.push_box(
        Vec3::new(c.x - 0.27, 0.45, c.z - 0.27),
        Vec3::new(c.x + 0.27, 0.54, c.z + 0.27),
        tiles::SOLID_WHITE,
        leather,
        0.0,
    );
    mb.push_box(
        Vec3::new(c.x - 0.29, 0.54, c.z - 0.26),
        Vec3::new(c.x - 0.20, 1.24, c.z + 0.26),
        tiles::SOLID_WHITE,
        leather,
        0.0,
    );
    for &dz in &[-0.25f32, 0.25] {
        mb.push_box(
            Vec3::new(c.x - 0.22, 0.66, c.z + dz - 0.04),
            Vec3::new(c.x + 0.18, 0.72, c.z + dz + 0.04),
            tiles::SOLID_WHITE,
            leather,
            0.0,
        );
    }

    // F. North Mahogany Credenza & Quarterly Audit Binders against the North Back Wall (`Z = b.min_z`).
    let cred_x0 = -20.15;
    let cred_x1 = -16.85;
    let cred_z0 = b.min_z + 0.06;
    let cred_z1 = b.min_z + 0.60;
    mb.push_box(
        Vec3::new(cred_x0, 0.0, cred_z0),
        Vec3::new(cred_x1, 0.78, cred_z1),
        tiles::CFO_MAHOGANY,
        [0.92, 0.88, 0.84, 1.0],
        0.0,
    );
    for (i, &col) in [
        [0.18, 0.44, 0.34, 1.0],
        [0.64, 0.48, 0.20, 1.0],
        [0.24, 0.34, 0.48, 1.0],
        [0.52, 0.22, 0.22, 1.0],
        [0.18, 0.44, 0.34, 1.0],
        [0.72, 0.58, 0.26, 1.0],
    ]
    .iter()
    .enumerate()
    {
        let bx = cred_x0 + 0.24 + (i as f32) * 0.14;
        mb.push_box(
            Vec3::new(bx, 0.78, cred_z0 + 0.10),
            Vec3::new(bx + 0.10, 1.08, cred_z1 - 0.14),
            tiles::SOLID_WHITE,
            col,
            0.0,
        );
    }
    // Brass corporate globe/award on east end of credenza
    let ax = cred_x1 - 0.45;
    let az = (cred_z0 + cred_z1) * 0.5;
    mb.push_box(
        Vec3::new(ax - 0.10, 0.78, az - 0.10),
        Vec3::new(ax + 0.10, 0.84, az + 0.10),
        tiles::SOLID_WHITE,
        [0.78, 0.62, 0.26, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(ax - 0.06, 0.84, az - 0.06),
        Vec3::new(ax + 0.06, 1.06, az + 0.06),
        tiles::SOLID_WHITE,
        [0.26, 0.56, 0.52, 1.0],
        0.0,
    );

    // G. Twin Guest Briefing Chairs symmetrically flanking the manager stand spot, facing -X toward CFO.
    let guest_col = [0.24, 0.38, 0.34, 1.0];
    for &(gx, gz) in &[(-17.55f32, -3.55f32), (-17.55, -1.25)] {
        mb.push_box(
            Vec3::new(gx - 0.22, 0.42, gz - 0.22),
            Vec3::new(gx + 0.22, 0.48, gz + 0.22),
            tiles::SOLID_WHITE,
            guest_col,
            0.0,
        );
        mb.push_box(
            Vec3::new(gx + 0.16, 0.48, gz - 0.22),
            Vec3::new(gx + 0.23, 0.90, gz + 0.22),
            tiles::SOLID_WHITE,
            guest_col,
            0.0,
        );
        for &(lx, lz) in &[(-0.17, -0.17), (0.17, -0.17), (-0.17, 0.17), (0.17, 0.17)] {
            mb.push_box(
                Vec3::new(gx + lx - 0.025, 0.0, gz + lz - 0.025),
                Vec3::new(gx + lx + 0.025, 0.42, gz + lz + 0.025),
                tiles::SOLID_WHITE,
                [0.28, 0.20, 0.15, 1.0],
                0.0,
            );
        }
    }

    // H. Twin Potted Executive Ficus Plants in NW & SW corners of the CFO Building.
    for &(px, pz) in &[(-20.68f32, -4.68f32), (-20.68, -0.12)] {
        mb.push_box(
            Vec3::new(px - 0.22, 0.0, pz - 0.22),
            Vec3::new(px + 0.22, 0.44, pz + 0.22),
            tiles::SOLID_WHITE,
            [0.44, 0.30, 0.24, 1.0],
            0.0,
        );
        mb.push_box(
            Vec3::new(px - 0.19, 0.44, pz - 0.19),
            Vec3::new(px + 0.19, 0.47, pz + 0.19),
            tiles::SOLID_WHITE,
            [0.24, 0.18, 0.14, 1.0],
            0.0,
        );
        mb.push_box(
            Vec3::new(px - 0.04, 0.47, pz - 0.04),
            Vec3::new(px + 0.04, 1.08, pz + 0.04),
            tiles::SOLID_WHITE,
            [0.38, 0.28, 0.20, 1.0],
            0.0,
        );
        mb.push_box(
            Vec3::new(px - 0.30, 0.96, pz - 0.28),
            Vec3::new(px + 0.30, 1.46, pz + 0.28),
            tiles::SOLID_WHITE,
            [0.20, 0.44, 0.26, 1.0],
            0.0,
        );
        mb.push_box(
            Vec3::new(px - 0.22, 1.42, pz - 0.20),
            Vec3::new(px + 0.22, 1.78, pz + 0.20),
            tiles::SOLID_WHITE,
            [0.26, 0.54, 0.30, 1.0],
            0.0,
        );
        mb.push_box(
            Vec3::new(px - 0.14, 1.72, pz - 0.14),
            Vec3::new(px + 0.14, 1.96, pz + 0.14),
            tiles::SOLID_WHITE,
            [0.32, 0.62, 0.34, 1.0],
            0.0,
        );
    }
}

fn build_cubicle_furniture(mb: &mut MeshBuilder, slot: &CubicleSlot) {
    let d = slot.desk_pos;
    // Main laminate desktop
    mb.push_box(
        Vec3::new(d.x - 1.15, 0.71, d.z - 0.42),
        Vec3::new(d.x + 1.15, 0.76, d.z + 0.42),
        tiles::DESK_LAMINATE,
        WHITE,
        0.0,
    );
    // Left drawer pedestal + right side leg panel
    mb.push_box(
        Vec3::new(d.x - 1.10, 0.0, d.z - 0.38),
        Vec3::new(d.x - 0.62, 0.71, d.z + 0.36),
        tiles::FILING_CABINET,
        [0.92, 0.92, 0.89, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x + 1.02, 0.0, d.z - 0.38),
        Vec3::new(d.x + 1.10, 0.71, d.z + 0.36),
        tiles::DESK_LAMINATE,
        [0.78, 0.78, 0.75, 1.0],
        0.0,
    );
    // Back modesty panel
    mb.push_box(
        Vec3::new(d.x - 0.62, 0.18, d.z - 0.36),
        Vec3::new(d.x + 1.02, 0.71, d.z - 0.31),
        tiles::DESK_LAMINATE,
        [0.80, 0.80, 0.77, 1.0],
        0.0,
    );

    // Chunky beige 90s keyboard & mouse on desk
    mb.push_box(
        Vec3::new(d.x - 0.42, 0.76, d.z + 0.04),
        Vec3::new(d.x + 0.08, 0.80, d.z + 0.25),
        tiles::KEYBOARD,
        WHITE,
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x + 0.16, 0.76, d.z + 0.09),
        Vec3::new(d.x + 0.25, 0.79, d.z + 0.21),
        tiles::CRT_BEIGE,
        WHITE,
        0.0,
    );

    // Small stack of corporate binders / mug on left corner of desk
    mb.push_box(
        Vec3::new(d.x - 1.02, 0.76, d.z - 0.25),
        Vec3::new(d.x - 0.70, 0.96, d.z - 0.02),
        tiles::SOLID_WHITE,
        [0.34, 0.42, 0.46, 1.0],
        0.0,
    );
    mb.push_box(
        Vec3::new(d.x - 0.92, 0.76, d.z + 0.12),
        Vec3::new(d.x - 0.80, 0.87, d.z + 0.24),
        tiles::SOLID_WHITE,
        [0.78, 0.76, 0.70, 1.0],
        0.0,
    );

    // Pinned memo corkboard on the cubicle's back divider wall (3cm proud of inner -Z divider).
    let wall_z = slot.center.z - 1.17;
    mb.push_quad(
        Vec3::new(d.x - 0.95, 0.84, wall_z),
        Vec3::new(d.x - 0.25, 0.84, wall_z),
        Vec3::new(d.x - 0.25, 1.28, wall_z),
        Vec3::new(d.x - 0.95, 1.28, wall_z),
        Vec3::Z,
        tiles::CORK_MEMO,
        WHITE,
        0.0,
    );

    // Swivel Office Chair
    let c = slot.chair_pos;
    let dark_chair = [0.27, 0.30, 0.33, 1.0];
    let metal = [0.20, 0.22, 0.23, 1.0];
    // Caster base cross (offset Z-bar height by 0.002 to eliminate coplanar z-fighting).
    mb.push_box(
        Vec3::new(c.x - 0.26, 0.030, c.z - 0.04),
        Vec3::new(c.x + 0.26, 0.078, c.z + 0.04),
        tiles::SOLID_WHITE,
        metal,
        0.0,
    );
    mb.push_box(
        Vec3::new(c.x - 0.04, 0.032, c.z - 0.26),
        Vec3::new(c.x + 0.04, 0.080, c.z + 0.26),
        tiles::SOLID_WHITE,
        metal,
        0.0,
    );
    // Pneumatic stem
    mb.push_box(
        Vec3::new(c.x - 0.04, 0.08, c.z - 0.04),
        Vec3::new(c.x + 0.04, 0.44, c.z + 0.04),
        tiles::SOLID_WHITE,
        metal,
        0.0,
    );
    // Seat cushion
    mb.push_box(
        Vec3::new(c.x - 0.25, 0.44, c.z - 0.24),
        Vec3::new(c.x + 0.25, 0.52, c.z + 0.24),
        tiles::SOLID_WHITE,
        dark_chair,
        0.0,
    );
    // Backrest (on +Z side since seated worker faces -Z)
    mb.push_box(
        Vec3::new(c.x - 0.23, 0.52, c.z + 0.19),
        Vec3::new(c.x + 0.23, 0.98, c.z + 0.27),
        tiles::SOLID_WHITE,
        dark_chair,
        0.0,
    );
}

fn build_filing_cabinet(mb: &mut MeshBuilder, pos: Vec3, yaw: f32) {
    let xform = Mat4::from_translation(pos + Vec3::new(0.0, 0.68, 0.0)) * Mat4::from_rotation_y(yaw);
    mb.push_box_xform(
        xform,
        Vec3::new(0.27, 0.68, 0.30),
        tiles::CRT_BEIGE,
        [0.92, 0.90, 0.84, 1.0],
        0.0,
    );
    // Detailed 4-drawer face on local +Z (1.2cm proud at z = 0.312 to stop z-fighting).
    let p0 = xform.transform_point3(Vec3::new(-0.26, -0.66, 0.312));
    let p1 = xform.transform_point3(Vec3::new(0.26, -0.66, 0.312));
    let p2 = xform.transform_point3(Vec3::new(0.26, 0.66, 0.312));
    let p3 = xform.transform_point3(Vec3::new(-0.26, 0.66, 0.312));
    let n = xform.transform_vector3(Vec3::Z);
    mb.push_quad(p0, p1, p2, p3, n, tiles::FILING_CABINET, WHITE, 0.0);
}

fn build_fluorescent_fixture(mb: &mut MeshBuilder, pos: Vec3, length: f32, along_z: bool) {
    let (hx, hz) = if along_z {
        (0.14, length * 0.5)
    } else {
        (length * 0.5, 0.14)
    };
    // Metallic upper housing
    mb.push_box(
        Vec3::new(pos.x - hx, pos.y + 0.03, pos.z - hz),
        Vec3::new(pos.x + hx, pos.y + 0.11, pos.z + hz),
        tiles::SOLID_WHITE,
        [0.64, 0.67, 0.66, 1.0],
        0.0,
    );
    // Glowing fluorescent underside diffuser
    mb.push_box(
        Vec3::new(pos.x - hx * 0.92, pos.y - 0.02, pos.z - hz * 0.92),
        Vec3::new(pos.x + hx * 0.92, pos.y + 0.03, pos.z + hz * 0.92),
        tiles::FLUORESCENT,
        [0.96, 1.0, 0.97, 1.0],
        1.0,
    );
    // Two thin vertical suspension rods rising up
    for s in [-0.72f32, 0.72] {
        let rx = if along_z { pos.x } else { pos.x + s * hx };
        let rz = if along_z { pos.z + s * hz } else { pos.z };
        mb.push_box(
            Vec3::new(rx - 0.014, pos.y + 0.11, rz - 0.014),
            Vec3::new(rx + 0.014, pos.y + 0.78, rz + 0.014),
            tiles::SOLID_WHITE,
            [0.36, 0.38, 0.38, 1.0],
            0.0,
        );
    }
}

/// Build all dynamic OPAQUE per-frame geometry: state-driven glowing CRT monitors,
/// seated/walking animated low-poly agents, active coffee-maker brewing indicator,
/// fresh desk mugs, live Wall Kanban Board card pins, and the walkable middle-manager player avatar.
#[allow(dead_code)]
pub fn build_dynamic_mesh(
    mb: &mut MeshBuilder,
    layout: &OfficeLayout,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    player: &PlayerState,
    time: f32,
) {
    let empty = HashMap::new();
    build_dynamic_mesh_full(
        mb,
        layout,
        sessions,
        worker_sim,
        player,
        &empty,
        CfoOfficeVisual::default(),
        time,
    );
}

/// Build all dynamic OPAQUE per-frame geometry including live Wall Kanban Board card pins,
/// pulsing human-attention indicators, and the seated CFO NPC + financial CRT telemetry screen.
#[allow(dead_code)]
pub fn build_dynamic_mesh_with_kanban(
    mb: &mut MeshBuilder,
    layout: &OfficeLayout,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    player: &PlayerState,
    kanban_visuals: &HashMap<String, KanbanBoardVisual>,
    time: f32,
) {
    build_dynamic_mesh_full(
        mb,
        layout,
        sessions,
        worker_sim,
        player,
        kanban_visuals,
        CfoOfficeVisual::default(),
        time,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn build_dynamic_mesh_full(
    mb: &mut MeshBuilder,
    layout: &OfficeLayout,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    player: &PlayerState,
    kanban_visuals: &HashMap<String, KanbanBoardVisual>,
    cfo_visual: CfoOfficeVisual,
    time: f32,
) {
    mb.clear();

    // 0. Live 3D card pins + pulsing human-attention beacons on EVERY machine's exclusive Wall Kanban Board.
    for (pod, board) in layout.kanban_boards() {
        let vis = kanban_visuals
            .get(&pod.host_name)
            .copied()
            .unwrap_or_default();
        build_wall_kanban_dynamic(mb, board, vis, time);
    }

    // 0b. CFO Executive Financial Telemetry CRT + Seated CFO NPC Character.
    build_cfo_crt_and_character(mb, &layout.cfo_office, cfo_visual, time);

    // 1. Dynamic coffee-maker brew status LED & dark pour stream while brewing!
    let cm = layout.coffee_maker_pos;
    let is_brewing = worker_sim.is_coffee_brewing();
    let led_col = if is_brewing {
        let pulse = 0.75 + 0.25 * (time * 8.0).sin().abs();
        [0.34 * pulse, 0.96, 0.56 * pulse, 1.0]
    } else {
        [0.88, 0.28, 0.22, 1.0]
    };
    mb.push_box(
        Vec3::new(cm.x + 0.225, cm.y + 0.36, cm.z + 0.10),
        Vec3::new(cm.x + 0.245, cm.y + 0.40, cm.z + 0.15),
        tiles::SOLID_WHITE,
        led_col,
        1.0,
    );
    if is_brewing {
        let wobble = (time * 22.0).sin() * 0.004;
        mb.push_box(
            Vec3::new(cm.x + 0.08 + wobble, cm.y + 0.20, cm.z - 0.012),
            Vec3::new(cm.x + 0.11 + wobble, cm.y + 0.33, cm.z + 0.012),
            tiles::SOLID_WHITE,
            [0.24, 0.13, 0.07, 1.0],
            0.0,
        );
    }

    // 2. CRT monitors at all dynamic cubicles + seated or walking/break-room workers.
    for slot in &layout.cubicles {
        let occupant = sessions.iter().find(|s| s.cubicle_slot == slot.slot_index);
        let crt_state = occupant.map(|s| s.state);
        build_crt_monitor(mb, slot.crt_pos, crt_state, time);

        if let Some(agent) = occupant {
            render_worker(mb, slot, agent, worker_sim.get(&agent.id), time);
        }
    }

    // Overflow agents beyond cubicle capacity still get rendered cleanly!
    for agent in sessions {
        if agent.cubicle_slot >= layout.cubicles.len() {
            let slot = layout.cubicle_for_slot(agent.cubicle_slot);
            build_crt_monitor(mb, slot.crt_pos, Some(agent.state), time);
            render_worker(mb, &slot, agent, worker_sim.get(&agent.id), time);
        }
    }

    // 3. Walkable Middle-Manager Player Avatar!
    build_player_manager(mb, player);
}

fn render_worker(
    mb: &mut MeshBuilder,
    slot: &CubicleSlot,
    agent: &AgentSession,
    motion: Option<&WorkerMotionState>,
    time: f32,
) {
    if let Some(m) = motion
        && m.phase.is_away_from_desk()
    {
        build_standing_agent(mb, agent, m, time);
    } else {
        build_seated_agent(mb, slot, agent, time);
        if motion.is_some_and(|m| m.has_desk_coffee) {
            let mug_pos = desk_coffee_pos(slot);
            build_coffee_mug(
                mb,
                Mat4::from_translation(mug_pos) * Mat4::from_rotation_y(-0.45),
                [0.95, 0.93, 0.88, 1.0],
                true,
            );
        }
    }
}

/// Canonical spot on the front-right of a cubicle desk for a freshly fetched steaming mug.
fn desk_coffee_pos(slot: &CubicleSlot) -> Vec3 {
    Vec3::new(slot.desk_pos.x + 0.54, 0.76, slot.desk_pos.z + 0.20)
}

/// Build all translucent floor decals & rising coffee steam wisps (rendered AFTER opaque meshes
/// with depth writes disabled): host pod floor accent borders, contact shadow discs, A* path
/// breadcrumbs, walk target reticle, selection rings, and subtle coffee steam.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn build_decal_mesh(
    mb: &mut MeshBuilder,
    layout: &OfficeLayout,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    player: &PlayerState,
    selected_agent_id: Option<&str>,
    selected_host: Option<&str>,
    selected_cubicle_slot: Option<usize>,
    time: f32,
) {
    let empty = HashMap::new();
    build_decal_mesh_full(
        mb,
        layout,
        sessions,
        worker_sim,
        player,
        selected_agent_id,
        selected_host,
        selected_cubicle_slot,
        &empty,
        CfoOfficeVisual::default(),
        time,
    );
}

/// Build all translucent floor decals including the Wall Kanban Board & CFO Office selection glows.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn build_decal_mesh_with_kanban(
    mb: &mut MeshBuilder,
    layout: &OfficeLayout,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    player: &PlayerState,
    selected_agent_id: Option<&str>,
    selected_host: Option<&str>,
    selected_cubicle_slot: Option<usize>,
    kanban_visuals: &HashMap<String, KanbanBoardVisual>,
    time: f32,
) {
    build_decal_mesh_full(
        mb,
        layout,
        sessions,
        worker_sim,
        player,
        selected_agent_id,
        selected_host,
        selected_cubicle_slot,
        kanban_visuals,
        CfoOfficeVisual::default(),
        time,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn build_decal_mesh_full(
    mb: &mut MeshBuilder,
    layout: &OfficeLayout,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    player: &PlayerState,
    selected_agent_id: Option<&str>,
    selected_host: Option<&str>,
    selected_cubicle_slot: Option<usize>,
    kanban_visuals: &HashMap<String, KanbanBoardVisual>,
    cfo_visual: CfoOfficeVisual,
    time: f32,
) {
    mb.clear();

    // 0. Deep executive emerald-green floor rug inside the CFO Building + gold-piped runner through the corridor.
    build_cfo_office_rug(mb, &layout.cfo_office);
    build_cfo_corridor_runner(mb, &layout.cfo_corridor);

    // 1. Subtle tinted floor zone border strips around each Host Pod (y = 0.003).
    for pod in &layout.host_pods {
        let is_selected_host = selected_host == Some(pod.host_name.as_str());
        build_host_pod_floor_border(mb, pod, is_selected_host, time);
    }

    // 2. Soft contact shadow discs under agents (tracking live position when walking!) & manager.
    for agent in sessions {
        let motion = worker_sim.get(&agent.id);
        let away = motion.is_some_and(|m| m.phase.is_away_from_desk());
        let pos = worker_sim.worker_world_pos(agent, layout);
        let sr = if away { 0.40 } else { 0.52 };
        mb.push_floor_quad(
            pos.x - sr,
            pos.x + sr,
            pos.z - sr,
            pos.z + sr,
            0.004,
            tiles::SHADOW_DISC,
            WHITE,
            0.0,
        );
    }
    let p = player.pos;
    let sr = 0.42;
    mb.push_floor_quad(
        p.x - sr,
        p.x + sr,
        p.z - sr,
        p.z + sr,
        0.004,
        tiles::SHADOW_DISC,
        WHITE,
        0.0,
    );
    // Contact shadow disc under seated CFO executive chair
    let cfo_c = layout.cfo_office.chair_pos;
    mb.push_floor_quad(
        cfo_c.x - 0.52,
        cfo_c.x + 0.52,
        cfo_c.z - 0.52,
        cfo_c.z + 0.52,
        0.004,
        tiles::SHADOW_DISC,
        WHITE,
        0.0,
    );

    // 3. Smart A* click-to-walk breadcrumb dots along `player.walk_path` (y = 0.006).
    if !player.walk_path.is_empty() {
        build_walk_path_breadcrumbs(mb, player, time);
    }

    // 4. Click-to-walk glowing target reticle on the floor (y = 0.007).
    if let Some(target) = player.walk_target {
        let r = 0.34 + 0.04 * (time * 6.0).sin();
        mb.push_floor_quad(
            target.x - r,
            target.x + r,
            target.y - r,
            target.y + r,
            0.007,
            tiles::WALK_RETICLE,
            [0.55, 1.0, 0.72, 0.90],
            1.0,
        );
    }

    // 5. Non-overlapping glowing selection perimeter ring around the selected worker / cubicle.
    if let Some(sel_id) = selected_agent_id
        && let Some(agent) = sessions.iter().find(|s| s.id == sel_id)
    {
        let slot = layout.cubicle_for_slot(agent.cubicle_slot);
        let motion = worker_sim.get(&agent.id);
        if let Some(m) = motion
            && m.phase.is_away_from_desk()
        {
            // Highlight worker's live feet position strongly + faint outline on home cubicle.
            let ring_col = if m.hurrying_back {
                match agent.state {
                    AgentState::Working => [0.95, 0.78, 0.30, 0.92],
                    AgentState::Blocked => [0.96, 0.30, 0.28, 0.94],
                    AgentState::Idle => [0.88, 0.70, 0.44, 0.90],
                }
            } else {
                [0.88, 0.70, 0.44, 0.92]
            };
            build_worker_selection_ring(mb, m.pos, ring_col, time);
            build_selection_ring_alpha(mb, slot.center, agent.state, time, 0.36);
        } else {
            build_selection_ring(mb, slot.center, agent.state, time);
        }
    } else if let Some(slot_idx) = selected_cubicle_slot
        && let Some(slot) = layout.cubicles.get(slot_idx)
    {
        let accent = layout
            .host_pods
            .get(slot.pod_index)
            .map(|pod| {
                if mid_core::is_swarm_host_name(&pod.host_name) {
                    [0.72, 0.54, 1.0, 1.0]
                } else if !pod.connected {
                    [0.88, 0.36, 0.34, 1.0]
                } else {
                    pod.accent_color
                }
            })
            .unwrap_or([0.49, 0.96, 0.66, 1.0]);
        build_vacant_selection_ring(mb, slot.center, accent, time);
    } else if let Some((_, board, vis)) = layout.kanban_boards().find_map(|(pod, board)| {
        let vis = kanban_visuals.get(&pod.host_name).copied().unwrap_or_default();
        vis.selected.then_some((pod, board, vis))
    }) {
        build_kanban_selection_ring(
            mb,
            board,
            vis.attention > 0 || vis.blocked > 0,
            time,
        );
    } else if cfo_visual.selected {
        build_cfo_selection_ring(mb, &layout.cfo_office, cfo_visual.has_alerts, time);
    }

    // 6. Subtle rising coffee steam wisps from the coffee maker, carried mugs, and desk mugs.
    let cm = layout.coffee_maker_pos;
    if worker_sim.is_coffee_brewing() {
        push_steam_plume(mb, Vec3::new(cm.x + 0.10, cm.y + 0.26, cm.z), time, 3, 0.85, 0.0);
    } else {
        push_steam_plume(mb, Vec3::new(cm.x + 0.10, cm.y + 0.24, cm.z), time, 1, 0.42, 0.5);
    }

    for agent in sessions {
        let Some(m) = worker_sim.get(&agent.id) else {
            continue;
        };
        let seed_off = (agent.appearance_seed as f32) * 0.43;
        if m.phase.is_away_from_desk() && m.holding_coffee {
            let mug_top = worker_held_mug_pos(m, agent.appearance_seed, time) + Vec3::new(0.0, 0.09, 0.0);
            push_steam_plume(mb, mug_top, time, 2, 0.68, seed_off);
        } else if m.phase.is_seated() && m.has_desk_coffee {
            let slot = layout.cubicle_for_slot(agent.cubicle_slot);
            let fade = (m.desk_coffee_remaining / 6.0).clamp(0.25, 1.0);
            let mug_top = desk_coffee_pos(&slot) + Vec3::new(0.0, 0.10, 0.0);
            push_steam_plume(mb, mug_top, time, 2, 0.55 * fade, seed_off);
        }
    }
}

fn build_host_pod_floor_border(mb: &mut MeshBuilder, pod: &HostPod, is_selected: bool, time: f32) {
    let inset = 0.10;
    let b = pod.bounds;
    let min_x = b.min_x + inset;
    let max_x = b.max_x - inset;
    let min_z = b.min_z + inset;
    let max_z = b.max_z - inset;
    let t = if is_selected { 0.115 } else { 0.080 };
    let y = 0.003;
    let pulse = if is_selected {
        0.78 + 0.22 * (time * 4.5).sin()
    } else {
        1.0
    };
    let emissive = if is_selected { 0.65 } else { 0.0 };
    let col = if mid_core::is_swarm_host_name(&pod.host_name) {
        if pod.connected {
            [0.64 * pulse, 0.44 * pulse, 0.96, if is_selected { 0.98 } else { 0.88 }]
        } else {
            [0.64, 0.44, 0.96, if is_selected { 0.65 } else { 0.35 }]
        }
    } else {
        let alpha = if is_selected {
            0.88
        } else if !pod.connected {
            0.22
        } else if pod.is_local {
            0.52
        } else {
            0.44
        };
        [
            (pod.accent_color[0] * pulse).min(1.0),
            (pod.accent_color[1] * pulse).min(1.0),
            (pod.accent_color[2] * pulse).min(1.0),
            alpha,
        ]
    };

    // Four strictly non-overlapping perimeter strips framing the office interior floor.
    mb.push_floor_quad(min_x, max_x, min_z, min_z + t, y, tiles::SOLID_WHITE, col, emissive);
    mb.push_floor_quad(min_x, max_x, max_z - t, max_z, y, tiles::SOLID_WHITE, col, emissive);
    mb.push_floor_quad(min_x, min_x + t, min_z + t, max_z - t, y, tiles::SOLID_WHITE, col, emissive);
    mb.push_floor_quad(max_x - t, max_x, min_z + t, max_z - t, y, tiles::SOLID_WHITE, col, emissive);

    // Color-coded Severance corridor floor runner leading from the central spine into this host's office!
    let cb = pod.corridor.bounds;
    let cz = (cb.min_z + cb.max_z) * 0.5;
    let runner_half_w = if is_selected { 0.24 } else { 0.16 };
    let runner_col = [col[0], col[1], col[2], (col[3] * 0.85).min(0.95)];
    mb.push_floor_quad(
        cb.min_x - 0.30,
        cb.max_x + 0.10,
        cz - runner_half_w,
        cz + runner_half_w,
        y,
        tiles::SOLID_WHITE,
        runner_col,
        emissive,
    );
}

fn build_walk_path_breadcrumbs(mb: &mut MeshBuilder, player: &PlayerState, time: f32) {
    let mut prev = Vec2::new(player.pos.x, player.pos.z);
    let spacing = 0.55f32;
    let mut carry = 0.35f32;
    let mut dot_idx = 0usize;

    for &wp in &player.walk_path {
        let delta = wp - prev;
        let seg_len = delta.length();
        if seg_len < 1e-4 {
            continue;
        }
        let dir = delta / seg_len;
        let mut d = carry;
        while d < seg_len - 0.18 {
            let pt = prev + dir * d;
            let wave = 0.65 + 0.35 * (time * 6.0 - dot_idx as f32 * 0.7).sin();
            let r = 0.085 * (0.85 + 0.15 * wave);
            mb.push_floor_quad(
                pt.x - r,
                pt.x + r,
                pt.y - r,
                pt.y + r,
                0.006,
                tiles::WALK_RETICLE,
                [0.48, 0.96, 0.76, 0.78 * wave],
                1.0,
            );
            d += spacing;
            dot_idx += 1;
        }
        carry = (d - seg_len).max(0.0);
        prev = wp;
    }
}

fn build_crt_monitor(mb: &mut MeshBuilder, crt_base: Vec3, state: Option<AgentState>, time: f32) {
    // Angle CRT ~22 degrees toward the isometric camera (+X, +Z) so glowing phosphor screens pop!
    let xform = Mat4::from_translation(crt_base) * Mat4::from_rotation_y(0.36);

    // Swivel stand pedestal
    mb.push_box_xform(
        xform * Mat4::from_translation(Vec3::new(0.0, 0.04, 0.0)),
        Vec3::new(0.17, 0.04, 0.15),
        tiles::CRT_BEIGE,
        [0.86, 0.84, 0.78, 1.0],
        0.0,
    );
    // Main front chunky CRT bezel box (front face at local z = 0.03 + 0.16 = 0.19)
    mb.push_box_xform(
        xform * Mat4::from_translation(Vec3::new(0.0, 0.28, 0.03)),
        Vec3::new(0.27, 0.23, 0.16),
        tiles::CRT_BEIGE,
        WHITE,
        0.0,
    );
    // Tapered rear cathode-tube bulge
    mb.push_box_xform(
        xform * Mat4::from_translation(Vec3::new(0.0, 0.28, -0.18)),
        Vec3::new(0.19, 0.16, 0.12),
        tiles::CRT_BEIGE,
        [0.88, 0.86, 0.80, 1.0],
        0.0,
    );

    // Glowing phosphor screen face on local +Z (1.2cm proud at z = 0.202 to prevent z-fighting).
    let (uv, emissive, tint) = match state {
        Some(AgentState::Working) => (tiles::CRT_WORKING, 1.0, [1.0, 0.98, 0.90, 1.0]),
        Some(AgentState::Blocked) => {
            let pulse = 0.78 + 0.22 * (time * 6.5).sin().abs();
            (tiles::CRT_BLOCKED, 1.0, [1.0, pulse, pulse, 1.0])
        }
        Some(AgentState::Idle) => (tiles::CRT_IDLE, 1.0, [0.92, 1.0, 0.94, 1.0]),
        None => (tiles::CRT_OFF, 0.0, WHITE),
    };

    let p0 = xform.transform_point3(Vec3::new(-0.22, 0.10, 0.202));
    let p1 = xform.transform_point3(Vec3::new(0.22, 0.10, 0.202));
    let p2 = xform.transform_point3(Vec3::new(0.22, 0.45, 0.202));
    let p3 = xform.transform_point3(Vec3::new(-0.22, 0.45, 0.202));
    let n = xform.transform_vector3(Vec3::Z);
    mb.push_quad(p0, p1, p2, p3, n, uv, tint, emissive);
}

fn build_selection_ring(mb: &mut MeshBuilder, center: Vec3, state: AgentState, time: f32) {
    build_selection_ring_alpha(mb, center, state, time, 1.0);
}

fn build_selection_ring_alpha(
    mb: &mut MeshBuilder,
    center: Vec3,
    state: AgentState,
    time: f32,
    alpha_scale: f32,
) {
    let pulse = 0.75 + 0.25 * (time * 5.0).sin();
    let col = match state {
        AgentState::Working => [0.95 * pulse, 0.78 * pulse, 0.30, 0.90 * alpha_scale],
        AgentState::Blocked => [0.96 * pulse, 0.30, 0.28, 0.92 * alpha_scale],
        AgentState::Idle => [0.32, 0.88 * pulse, 0.54 * pulse, 0.88 * alpha_scale],
    };
    let y = 0.010;
    let x0 = center.x - 1.24;
    let x1 = center.x + 1.24;
    let z0 = center.z - 1.15;
    let z1 = center.z + 0.78;
    let t = 0.06;

    // Four strictly non-overlapping perimeter quads around the selected open cubicle.
    mb.push_floor_quad(x0, x1, z1 - t, z1, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x1, z0, z0 + t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x0 + t, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x1 - t, x1, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);
}

fn build_worker_selection_ring(mb: &mut MeshBuilder, pos: Vec3, base_col: [f32; 4], time: f32) {
    let pulse = 0.78 + 0.22 * (time * 5.2).sin();
    let col = [
        (base_col[0] * pulse).min(1.0),
        (base_col[1] * pulse).min(1.0),
        (base_col[2] * pulse).min(1.0),
        base_col[3],
    ];
    let r = 0.44 + 0.03 * (time * 5.2).sin();
    let y = 0.011;
    mb.push_floor_quad(
        pos.x - r,
        pos.x + r,
        pos.z - r,
        pos.z + r,
        y,
        tiles::WALK_RETICLE,
        col,
        1.0,
    );
}

/// Render a small low-poly ceramic corporate coffee mug (base sits on local `y = 0`).
fn build_coffee_mug(mb: &mut MeshBuilder, xform: Mat4, mug_color: [f32; 4], filled: bool) {
    // Ceramic cylinder-like body
    mb.push_box_xform(
        xform * Mat4::from_translation(Vec3::new(0.0, 0.048, 0.0)),
        Vec3::new(0.042, 0.048, 0.042),
        tiles::SOLID_WHITE,
        mug_color,
        0.0,
    );
    // Ceramic handle on +X side
    mb.push_box_xform(
        xform * Mat4::from_translation(Vec3::new(0.052, 0.050, 0.0)),
        Vec3::new(0.014, 0.026, 0.010),
        tiles::SOLID_WHITE,
        [mug_color[0] * 0.90, mug_color[1] * 0.90, mug_color[2] * 0.90, 1.0],
        0.0,
    );
    // Dark coffee liquid surface inside the rim
    if filled {
        mb.push_box_xform(
            xform * Mat4::from_translation(Vec3::new(0.0, 0.097, 0.0)),
            Vec3::new(0.033, 0.004, 0.033),
            tiles::SOLID_WHITE,
            [0.22, 0.13, 0.08, 1.0],
            0.0,
        );
    }
}

/// Emit subtle rising alpha-blended crossed steam quads visible from both iso and chase cameras.
fn push_steam_plume(
    mb: &mut MeshBuilder,
    origin: Vec3,
    time: f32,
    count: usize,
    strength: f32,
    phase_offset: f32,
) {
    for i in 0..count {
        let cycle = ((time * 0.55 + phase_offset + i as f32 / count.max(1) as f32).fract()).clamp(0.0, 1.0);
        let rise = 0.05 + cycle * 0.36;
        let drift_x = (time * 1.4 + phase_offset + i as f32 * 2.1).sin() * 0.042 * cycle;
        let drift_z = (time * 1.1 + phase_offset + i as f32 * 1.7).cos() * 0.042 * cycle;
        let size = 0.068 + cycle * 0.068;
        let fade = (cycle * 3.2).min(1.0) * (1.0 - cycle).powf(0.80);
        let alpha = (fade * strength * 0.78).clamp(0.0, 0.80);
        if alpha < 0.04 {
            continue;
        }
        let col = [0.96, 0.94, 0.90, alpha];
        let c = origin + Vec3::new(drift_x, rise, drift_z);

        // Two crossed double-sided vertical quads so steam never back-face culls from any yaw.
        for &(ax, az) in &[(0.707f32, -0.707f32), (0.707, 0.707)] {
            let right = Vec3::new(ax * size, 0.0, az * size);
            let up = Vec3::new(0.0, size * 1.15, 0.0);
            let n = Vec3::new(-az, 0.0, ax);
            mb.push_quad(
                c - right - up,
                c + right - up,
                c + right + up,
                c - right + up,
                n,
                tiles::COFFEE_STEAM,
                col,
                1.0,
            );
            mb.push_quad(
                c + right - up,
                c - right - up,
                c - right + up,
                c + right + up,
                -n,
                tiles::COFFEE_STEAM,
                col,
                1.0,
            );
        }
    }
}

fn build_vacant_selection_ring(mb: &mut MeshBuilder, center: Vec3, accent: [f32; 4], time: f32) {
    let pulse = 0.72 + 0.28 * (time * 4.5).sin();
    let col = [
        (accent[0] * 0.75 + 0.25) * pulse,
        (accent[1] * 0.75 + 0.25) * pulse,
        (accent[2] * 0.75 + 0.25) * pulse,
        0.90,
    ];
    let y = 0.010;
    let x0 = center.x - 1.24;
    let x1 = center.x + 1.24;
    let z0 = center.z - 1.15;
    let z1 = center.z + 0.78;
    let t = 0.065;

    // Four strictly non-overlapping perimeter quads around the selected vacant cubicle.
    mb.push_floor_quad(x0, x1, z1 - t, z1, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x1, z0, z0 + t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x0 + t, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x1 - t, x1, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);
}

/// Render live 3D colored card pins across the 4 Kanban columns + pulsing human-attention indicator.
fn build_wall_kanban_dynamic(
    mb: &mut MeshBuilder,
    board: &WallKanbanBoard,
    kanban: KanbanBoardVisual,
    time: f32,
) {
    let hw = board.width * 0.5;
    let hh = board.height * 0.5;
    let d_pin0 = 0.050;
    let d_pin1 = 0.068;

    // Align strictly with the 4 column interiors of the 256x128 `KANBAN_BOARD` texture
    // (cols span tx = 8..248, each 60px wide; column interiors start below header at ty = 42..120).
    let counts = [
        (kanban.todo, [0.56, 0.76, 0.98, 1.0], [0.22, 0.48, 0.86, 1.0], 0.0),
        (kanban.in_progress, [0.98, 0.80, 0.34, 1.0], [0.92, 0.62, 0.14, 1.0], 0.62),
        (kanban.in_review, [0.78, 0.58, 0.98, 1.0], [0.62, 0.36, 0.92, 1.0], 0.62),
        (kanban.done, [0.42, 0.88, 0.58, 1.0], [0.20, 0.68, 0.38, 1.0], 0.0),
    ];

    let max_visible_pins = 6usize;
    let card_half_w = (46.0 / 256.0) * board.width * 0.5;
    let card_h = (8.8 / 128.0) * board.height;
    let row_pitch = (11.2 / 128.0) * board.height;
    let first_card_top_v = hh - (44.0 / 128.0) * board.height;

    let blocked_pulse = 0.72 + 0.28 * (time * 5.5).sin().abs();

    for (col_idx, &(count, card_col, stripe_col, emissive)) in counts.iter().enumerate() {
        let tx_center = 8.0 + (col_idx as f32) * 60.0 + 30.0;
        let cu = -hw + (tx_center / 256.0) * board.width;
        let visible = count.min(max_visible_pins);

        for slot_i in 0..visible {
            let cv_top = first_card_top_v - (slot_i as f32) * row_pitch;
            let cv_bot = cv_top - card_h;
            let is_blocked_pin = col_idx == 1 && slot_i < kanban.blocked;
            let (pin_card_col, pin_stripe_col, pin_emissive) = if is_blocked_pin {
                (
                    [0.94, 0.22 * blocked_pulse, 0.20 * blocked_pulse, 1.0],
                    [1.0, 0.48, 0.44, 1.0],
                    0.95,
                )
            } else {
                (card_col, stripe_col, emissive)
            };
            // Card body standing slightly proud of the whiteboard face.
            push_board_box(
                mb,
                board,
                cu - card_half_w,
                cu + card_half_w,
                cv_bot,
                cv_top,
                d_pin0,
                d_pin1,
                tiles::SOLID_WHITE,
                pin_card_col,
                pin_emissive,
            );
            // Crisp colored top accent header bar + magnetic pin dot on the card.
            push_board_box(
                mb,
                board,
                cu - card_half_w,
                cu + card_half_w,
                cv_top - 0.018,
                cv_top,
                d_pin1,
                d_pin1 + 0.005,
                tiles::SOLID_WHITE,
                pin_stripe_col,
                pin_emissive,
            );
        }

        // Overflow pips if a column holds more than 6 cards.
        if count > max_visible_pins {
            let overflow_v = first_card_top_v - (max_visible_pins as f32) * row_pitch - 0.020;
            for pip in 0..3 {
                let pu = cu + (pip as f32 - 1.0) * 0.075;
                push_board_box(
                    mb,
                    board,
                    pu - 0.018,
                    pu + 0.018,
                    overflow_v - 0.014,
                    overflow_v + 0.014,
                    d_pin0,
                    d_pin1 + 0.004,
                    tiles::SOLID_WHITE,
                    stripe_col,
                    0.8,
                );
            }
        }
    }

    // Pulsing crimson beacon mounted on the top-right corner of the board frame
    // whenever one or more cards are blocked or require human attention.
    if kanban.attention > 0 || kanban.blocked > 0 {
        let pulse = 0.55 + 0.45 * (time * 6.5).sin().abs();
        let bu = hw - 0.14;
        let bv = hh + 0.060;
        let bd = 0.048;
        // Beacon dark housing base
        push_board_box(
            mb,
            board,
            bu - 0.065,
            bu + 0.065,
            bv,
            bv + 0.040,
            bd - 0.028,
            bd + 0.040,
            tiles::SOLID_WHITE,
            [0.18, 0.20, 0.22, 1.0],
            0.0,
        );
        // Glowing pulsing red warning dome
        push_board_box(
            mb,
            board,
            bu - 0.048,
            bu + 0.048,
            bv + 0.040,
            bv + 0.125,
            bd - 0.014,
            bd + 0.032,
            tiles::SOLID_WHITE,
            [1.0, 0.18 * pulse, 0.16 * pulse, 1.0],
            1.0,
        );
    }
}

/// Floor selection ring & stand-spot highlight rendered when a machine's Wall Kanban Board is selected.
fn build_kanban_selection_ring(
    mb: &mut MeshBuilder,
    board: &WallKanbanBoard,
    has_attention: bool,
    time: f32,
) {
    let pulse = 0.74 + 0.26 * (time * 5.0).sin();
    let col = if has_attention {
        [0.98 * pulse, 0.34, 0.30, 0.90]
    } else {
        [0.44 * pulse, 0.94 * pulse, 0.78, 0.88]
    };

    let y = 0.010;
    let hw = board.width * 0.52;
    let stand_depth = (board.stand_pos - board.wall_origin())
        .dot(board.normal)
        .max(0.80);
    let p_a = board_point(board, -hw, 0.0, 0.14);
    let p_b = board_point(board, hw, 0.0, stand_depth + 0.42);
    let x0 = p_a.x.min(p_b.x);
    let x1 = p_a.x.max(p_b.x);
    let z0 = p_a.z.min(p_b.z);
    let z1 = p_a.z.max(p_b.z);
    let t = 0.065;

    // Four strictly non-overlapping perimeter strips framing the Kanban viewing zone.
    mb.push_floor_quad(x0, x1, z1 - t, z1, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x1, z0, z0 + t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x0 + t, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x1 - t, x1, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);

    // Subtle glowing reticle right on `stand_pos` facing the board.
    let r = 0.36 + 0.03 * (time * 5.0).sin();
    mb.push_floor_quad(
        board.stand_pos.x - r,
        board.stand_pos.x + r,
        board.stand_pos.z - r,
        board.stand_pos.z + r,
        0.011,
        tiles::WALK_RETICLE,
        col,
        1.0,
    );
}

fn build_cfo_office_rug(mb: &mut MeshBuilder, cfo: &CfoOffice) {
    let x0 = cfo.desk_pos.x - 1.55;
    let x1 = cfo.desk_pos.x + 1.95;
    let z0 = cfo.desk_pos.z - 1.65;
    let z1 = cfo.desk_pos.z + 1.65;
    let y = 0.002;
    let border = 0.09;
    // Plush dark executive forest-emerald rug center
    mb.push_floor_quad(
        x0 + border,
        x1 - border,
        z0 + border,
        z1 - border,
        y,
        tiles::SOLID_WHITE,
        [0.10, 0.24, 0.19, 0.88],
        0.0,
    );
    // Subtle gold/brass woven trim border (4 non-overlapping strips)
    let trim = [0.68, 0.56, 0.26, 0.82];
    mb.push_floor_quad(x0, x1, z0, z0 + border, y, tiles::SOLID_WHITE, trim, 0.0);
    mb.push_floor_quad(x0, x1, z1 - border, z1, y, tiles::SOLID_WHITE, trim, 0.0);
    mb.push_floor_quad(
        x0,
        x0 + border,
        z0 + border,
        z1 - border,
        y,
        tiles::SOLID_WHITE,
        trim,
        0.0,
    );
    mb.push_floor_quad(
        x1 - border,
        x1,
        z0 + border,
        z1 - border,
        y,
        tiles::SOLID_WHITE,
        trim,
        0.0,
    );
}

/// Plush forest-emerald & gold-piped runner strip guiding visitors across the Executive Skybridge Corridor.
fn build_cfo_corridor_runner(mb: &mut MeshBuilder, corridor: &CfoCorridor) {
    let cb = corridor.bounds;
    let cz = (cb.min_z + cb.max_z) * 0.5;
    let x0 = cb.min_x - 0.22; // crisp threshold inside the CFO Building entrance
    let x1 = cb.max_x + 0.95; // welcoming executive threshold mat inside the Main Building lobby
    let half_w = 0.52;
    let pipe = 0.065;
    let y = 0.002;
    let emerald = [0.10, 0.25, 0.20, 0.88];
    let brass = [0.70, 0.57, 0.26, 0.84];

    // Center emerald runner
    mb.push_floor_quad(
        x0 + pipe,
        x1 - pipe,
        cz - half_w + pipe,
        cz + half_w - pipe,
        y,
        tiles::SOLID_WHITE,
        emerald,
        0.0,
    );
    // Non-overlapping gold/brass border piping along all four edges
    mb.push_floor_quad(x0, x1, cz - half_w, cz - half_w + pipe, y, tiles::SOLID_WHITE, brass, 0.0);
    mb.push_floor_quad(x0, x1, cz + half_w - pipe, cz + half_w, y, tiles::SOLID_WHITE, brass, 0.0);
    mb.push_floor_quad(
        x0,
        x0 + pipe,
        cz - half_w + pipe,
        cz + half_w - pipe,
        y,
        tiles::SOLID_WHITE,
        brass,
        0.0,
    );
    mb.push_floor_quad(
        x1 - pipe,
        x1,
        cz - half_w + pipe,
        cz + half_w - pipe,
        y,
        tiles::SOLID_WHITE,
        brass,
        0.0,
    );
}

fn build_cfo_selection_ring(
    mb: &mut MeshBuilder,
    cfo: &CfoOffice,
    has_alerts: bool,
    time: f32,
) {
    let pulse = 0.74 + 0.26 * (time * 4.8).sin();
    let col = if has_alerts {
        [0.98 * pulse, 0.74 * pulse, 0.26, 0.92]
    } else {
        [0.92 * pulse, 0.78 * pulse, 0.34, 0.90]
    };
    let y = 0.010;
    let x0 = cfo.desk_pos.x - 1.58;
    let x1 = cfo.desk_pos.x + 1.98;
    let z0 = cfo.desk_pos.z - 1.68;
    let z1 = cfo.desk_pos.z + 1.68;
    let t = 0.065;

    mb.push_floor_quad(x0, x1, z1 - t, z1, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x1, z0, z0 + t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x0, x0 + t, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);
    mb.push_floor_quad(x1 - t, x1, z0 + t, z1 - t, y, tiles::SOLID_WHITE, col, 1.0);

    let r = 0.36 + 0.03 * (time * 5.0).sin();
    mb.push_floor_quad(
        cfo.stand_pos.x - r,
        cfo.stand_pos.x + r,
        cfo.stand_pos.z - r,
        cfo.stand_pos.z + r,
        0.011,
        tiles::WALK_RETICLE,
        col,
        1.0,
    );
}

/// Render the CFO's financial telemetry CRT monitor on the mahogany desk and the seated CFO NPC.
fn build_cfo_crt_and_character(
    mb: &mut MeshBuilder,
    cfo: &CfoOffice,
    visual: CfoOfficeVisual,
    time: f32,
) {
    // 1. Glowing Financial KPI CRT positioned on the north wing of the mahogany desk, angled
    //    so its glowing emerald/gold bar chart pops clearly toward the isometric camera (+X, +Z).
    let crt_base = Vec3::new(cfo.desk_pos.x + 0.06, 0.78, cfo.desk_pos.z - 0.58);
    let crt_xform = Mat4::from_translation(crt_base) * Mat4::from_rotation_y(0.72);
    mb.push_box_xform(
        crt_xform * Mat4::from_translation(Vec3::new(0.0, 0.04, 0.0)),
        Vec3::new(0.17, 0.04, 0.15),
        tiles::CRT_BEIGE,
        [0.86, 0.84, 0.78, 1.0],
        0.0,
    );
    mb.push_box_xform(
        crt_xform * Mat4::from_translation(Vec3::new(0.0, 0.28, 0.03)),
        Vec3::new(0.28, 0.24, 0.16),
        tiles::CRT_BEIGE,
        WHITE,
        0.0,
    );
    mb.push_box_xform(
        crt_xform * Mat4::from_translation(Vec3::new(0.0, 0.28, -0.18)),
        Vec3::new(0.19, 0.16, 0.12),
        tiles::CRT_BEIGE,
        [0.88, 0.86, 0.80, 1.0],
        0.0,
    );
    let glow = if visual.selected {
        0.95 + 0.05 * (time * 5.0).sin()
    } else {
        1.0
    };
    let p0 = crt_xform.transform_point3(Vec3::new(-0.23, 0.10, 0.202));
    let p1 = crt_xform.transform_point3(Vec3::new(0.23, 0.10, 0.202));
    let p2 = crt_xform.transform_point3(Vec3::new(0.23, 0.46, 0.202));
    let p3 = crt_xform.transform_point3(Vec3::new(-0.23, 0.46, 0.202));
    let n = crt_xform.transform_vector3(Vec3::Z);
    mb.push_quad(
        p0,
        p1,
        p2,
        p3,
        n,
        tiles::CRT_CFO_CHART,
        [glow, 1.0, glow, 1.0],
        1.0,
    );

    // 2. Articulated Seated CFO NPC behind the executive mahogany desk (facing +X).
    let suit = [0.16, 0.20, 0.23, 1.0]; // Executive dark charcoal-navy pinstripe suit
    let pants = [0.13, 0.17, 0.20, 1.0];
    let tie = [0.84, 0.68, 0.24, 1.0]; // Executive gold silk tie
    let skin = [0.84, 0.70, 0.58, 1.0];
    let hair = [0.76, 0.78, 0.80, 1.0]; // Distinguished silver-grey hair
    let glasses = [0.76, 0.64, 0.30, 1.0]; // Gold wire-rim spectacles

    let base = Mat4::from_translation(cfo.chair_pos) * Mat4::from_rotation_y(cfo.facing_yaw);
    let breathe = (time * 1.8).sin() * 0.008;

    let (torso_lean, head_yaw, head_pitch, l_arm_pitch, r_arm_pitch) = if visual.selected {
        // Attentive executive briefing posture: glancing up, nodding warmly toward manager
        let nod = (time * 2.6).sin() * 0.06;
        (0.06, 0.05, -0.04 + nod, -0.78, -1.18 + (time * 3.0).sin() * 0.08)
    } else {
        // Reviewing quarterly reports / typing numbers on financial terminal
        let scan = (time * 0.9).sin() * 0.24;
        let type_l = (time * 7.0).sin() * 0.08;
        let type_r = (time * 7.0 + 1.5).sin() * 0.08;
        (0.11, -0.22 + scan, 0.08, -0.88 + type_l, -0.88 + type_r)
    };

    // Seated legs & shoes
    for side in [-0.11f32, 0.11] {
        mb.push_box_xform(
            base * Mat4::from_translation(Vec3::new(side, 0.56, 0.16)),
            Vec3::new(0.082, 0.075, 0.20),
            tiles::SUIT_FABRIC,
            pants,
            0.0,
        );
        mb.push_box_xform(
            base * Mat4::from_translation(Vec3::new(side, 0.30, 0.32)),
            Vec3::new(0.072, 0.22, 0.075),
            tiles::SUIT_FABRIC,
            pants,
            0.0,
        );
        mb.push_box_xform(
            base * Mat4::from_translation(Vec3::new(side, 0.065, 0.36)),
            Vec3::new(0.075, 0.055, 0.12),
            tiles::SOLID_WHITE,
            [0.12, 0.10, 0.10, 1.0],
            0.0,
        );
    }

    // Suit torso + crisp shirt + gold executive tie + pocket square
    let torso = base
        * Mat4::from_translation(Vec3::new(0.0, 0.86 + breathe, -0.02))
        * Mat4::from_rotation_x(torso_lean);
    mb.push_box_xform(
        torso,
        Vec3::new(0.22, 0.27, 0.125),
        tiles::SUIT_FABRIC,
        suit,
        0.0,
    );
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.0, 0.06, 0.127)),
        Vec3::new(0.068, 0.145, 0.012),
        tiles::SOLID_WHITE,
        [0.96, 0.96, 0.94, 1.0],
        0.0,
    );
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.0, 0.02, 0.135)),
        Vec3::new(0.026, 0.165, 0.01),
        tiles::SOLID_WHITE,
        tie,
        0.15,
    );
    // Gold pocket square / lapel pin on chest
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.11, 0.10, 0.132)),
        Vec3::new(0.032, 0.016, 0.008),
        tiles::SOLID_WHITE,
        [0.92, 0.78, 0.34, 1.0],
        0.2,
    );

    // Head + silver hair + gold-rimmed spectacles
    let head = torso
        * Mat4::from_translation(Vec3::new(0.0, 0.40, 0.0))
        * Mat4::from_rotation_y(head_yaw)
        * Mat4::from_rotation_x(head_pitch);
    mb.push_box_xform(
        head,
        Vec3::new(0.128, 0.138, 0.128),
        tiles::SOLID_WHITE,
        skin,
        0.0,
    );
    mb.push_box_xform(
        head * Mat4::from_translation(Vec3::new(0.0, 0.092, -0.015)),
        Vec3::new(0.136, 0.065, 0.138),
        tiles::SOLID_WHITE,
        hair,
        0.0,
    );
    // Spectacles frame on front of face (+Z local)
    mb.push_box_xform(
        head * Mat4::from_translation(Vec3::new(0.0, 0.018, 0.132)),
        Vec3::new(0.095, 0.016, 0.008),
        tiles::SOLID_WHITE,
        glasses,
        0.1,
    );

    // Articulated arms
    for (side, pitch) in [(-1.0f32, l_arm_pitch), (1.0f32, r_arm_pitch)] {
        let shoulder = torso
            * Mat4::from_translation(Vec3::new(side * 0.26, 0.16, 0.0))
            * Mat4::from_rotation_x(pitch);
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.17, 0.0)),
            Vec3::new(0.066, 0.19, 0.068),
            tiles::SUIT_FABRIC,
            suit,
            0.0,
        );
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.37, 0.0)),
            Vec3::new(0.052, 0.052, 0.055),
            tiles::SOLID_WHITE,
            skin,
            0.0,
        );
    }
}

fn suit_palette(seed: u32) -> ([f32; 4], [f32; 4], [f32; 4], [f32; 4]) {
    let suits = [
        [0.26, 0.28, 0.32, 1.0], // Charcoal
        [0.44, 0.39, 0.32, 1.0], // Corporate Taupe
        [0.24, 0.30, 0.36, 1.0], // Navy Slate
        [0.36, 0.37, 0.33, 1.0], // Muted Olive Grey
        [0.34, 0.29, 0.27, 1.0], // Espresso Brown
    ];
    let ties = [
        [0.52, 0.18, 0.18, 1.0],
        [0.18, 0.32, 0.42, 1.0],
        [0.22, 0.36, 0.28, 1.0],
        [0.48, 0.38, 0.18, 1.0],
    ];
    let skins = [
        [0.86, 0.72, 0.60, 1.0],
        [0.78, 0.62, 0.48, 1.0],
        [0.56, 0.41, 0.31, 1.0],
        [0.88, 0.76, 0.65, 1.0],
    ];
    let hairs = [
        [0.24, 0.17, 0.12, 1.0],
        [0.14, 0.13, 0.14, 1.0],
        [0.42, 0.30, 0.18, 1.0],
        [0.48, 0.48, 0.46, 1.0],
    ];
    (
        suits[(seed as usize) % suits.len()],
        ties[((seed / 3) as usize) % ties.len()],
        skins[((seed / 5) as usize) % skins.len()],
        hairs[((seed / 7) as usize) % hairs.len()],
    )
}

fn build_seated_agent(mb: &mut MeshBuilder, slot: &CubicleSlot, agent: &AgentSession, time: f32) {
    let (suit, base_tie, skin, hair) = suit_palette(agent.appearance_seed);
    let is_swarm = agent.is_swarm();
    let tie = if is_swarm {
        [0.64, 0.44, 0.96, 1.0]
    } else {
        base_tie
    };
    let phase = time + (agent.appearance_seed as f32) * 0.37;

    let base = Mat4::from_translation(slot.chair_pos) * Mat4::from_rotation_y(slot.facing_yaw);

    // Seated animation pose parameters by state.
    let (torso_lean, head_yaw, head_pitch, l_arm_pitch, r_arm_pitch, arm_out) = match agent.state {
        AgentState::Working => {
            let type_l = (phase * 14.0).sin() * 0.14;
            let type_r = (phase * 14.0 + 1.8).sin() * 0.14;
            let nod = (phase * 2.2).sin() * 0.06;
            (0.14, -0.18, 0.12 + nod, -0.95 + type_l, -0.95 + type_r, 0.0)
        }
        AgentState::Blocked => {
            let shake = (phase * 3.8).sin() * 0.28;
            // Hands raised near temples in deadpan bureaucratic distress!
            (-0.08, shake, -0.06, -2.15, -2.15, 0.24)
        }
        AgentState::Idle => {
            let look = (phase * 0.9).sin() * 0.32;
            (0.02, look, 0.02, -0.45, -0.45, 0.0)
        }
    };

    // Seated thighs + lower legs + shoes (shoe bottom y = 0.065 - 0.055 = 0.010 >= 0.008).
    let pants = [suit[0] * 0.85, suit[1] * 0.85, suit[2] * 0.85, 1.0];
    for side in [-0.11f32, 0.11] {
        mb.push_box_xform(
            base * Mat4::from_translation(Vec3::new(side, 0.56, 0.16)),
            Vec3::new(0.08, 0.075, 0.20),
            tiles::SUIT_FABRIC,
            pants,
            0.0,
        );
        mb.push_box_xform(
            base * Mat4::from_translation(Vec3::new(side, 0.30, 0.32)),
            Vec3::new(0.07, 0.22, 0.075),
            tiles::SUIT_FABRIC,
            pants,
            0.0,
        );
        mb.push_box_xform(
            base * Mat4::from_translation(Vec3::new(side, 0.065, 0.36)),
            Vec3::new(0.075, 0.055, 0.12),
            tiles::SOLID_WHITE,
            [0.14, 0.13, 0.13, 1.0],
            0.0,
        );
    }

    // Torso (with breathing & lean)
    let breathe = (phase * 2.1).sin() * 0.008;
    let torso_xform = base
        * Mat4::from_translation(Vec3::new(0.0, 0.84 + breathe, -0.02))
        * Mat4::from_rotation_x(torso_lean);
    mb.push_box_xform(
        torso_xform,
        Vec3::new(0.21, 0.26, 0.12),
        tiles::SUIT_FABRIC,
        suit,
        0.0,
    );
    // White shirt V + tie on front (+Z in local facing space)
    mb.push_box_xform(
        torso_xform * Mat4::from_translation(Vec3::new(0.0, 0.06, 0.122)),
        Vec3::new(0.065, 0.14, 0.012),
        tiles::SOLID_WHITE,
        [0.94, 0.95, 0.93, 1.0],
        0.0,
    );
    mb.push_box_xform(
        torso_xform * Mat4::from_translation(Vec3::new(0.0, 0.02, 0.13)),
        Vec3::new(0.024, 0.16, 0.01),
        tiles::SOLID_WHITE,
        tie,
        0.0,
    );
    // Corporate ID lanyard badge (crisp violet/lavender accent for Antigravity swarm subagents)
    let (badge_col, badge_emissive) = if is_swarm {
        ([0.78, 0.64, 1.0, 1.0], 0.35)
    } else {
        ([0.92, 0.94, 0.90, 1.0], 0.0)
    };
    mb.push_box_xform(
        torso_xform * Mat4::from_translation(Vec3::new(0.09, 0.04, 0.13)),
        Vec3::new(0.032, 0.045, 0.008),
        tiles::SOLID_WHITE,
        badge_col,
        badge_emissive,
    );
    if is_swarm {
        // Violet lanyard neck-strap wrapping collar & shoulders so swarm workers read clearly from both iso and chase views.
        let lanyard_col = [0.64, 0.44, 0.96, 1.0];
        mb.push_box_xform(
            torso_xform * Mat4::from_translation(Vec3::new(0.0, 0.262, -0.055)),
            Vec3::new(0.115, 0.014, 0.068),
            tiles::SOLID_WHITE,
            lanyard_col,
            0.25,
        );
        mb.push_box_xform(
            torso_xform * Mat4::from_translation(Vec3::new(0.09, 0.145, 0.128)),
            Vec3::new(0.012, 0.115, 0.007),
            tiles::SOLID_WHITE,
            lanyard_col,
            0.25,
        );
    }

    // Head + Hair cap
    let head_xform = torso_xform
        * Mat4::from_translation(Vec3::new(0.0, 0.39, 0.0))
        * Mat4::from_rotation_y(head_yaw)
        * Mat4::from_rotation_x(head_pitch);
    mb.push_box_xform(
        head_xform,
        Vec3::new(0.125, 0.135, 0.125),
        tiles::SOLID_WHITE,
        skin,
        0.0,
    );
    mb.push_box_xform(
        head_xform * Mat4::from_translation(Vec3::new(0.0, 0.09, -0.015)),
        Vec3::new(0.132, 0.065, 0.135),
        tiles::SOLID_WHITE,
        hair,
        0.0,
    );

    // Left & Right Articulated Arms
    for (side, pitch, roll) in [
        (-1.0f32, l_arm_pitch, arm_out),
        (1.0f32, r_arm_pitch, -arm_out),
    ] {
        let shoulder = torso_xform
            * Mat4::from_translation(Vec3::new(side * 0.25, 0.16, 0.0))
            * Mat4::from_rotation_z(roll)
            * Mat4::from_rotation_x(pitch);
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.17, 0.0)),
            Vec3::new(0.065, 0.19, 0.068),
            tiles::SUIT_FABRIC,
            suit,
            0.0,
        );
        // Hand
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.37, 0.0)),
            Vec3::new(0.052, 0.052, 0.055),
            tiles::SOLID_WHITE,
            skin,
            0.0,
        );
    }
}

/// Compute the world-space base position of a standing/walking worker's carried coffee mug
/// so the opaque mug and translucent steam puffs stay aligned.
fn worker_held_mug_pos(motion: &WorkerMotionState, appearance_seed: u32, time: f32) -> Vec3 {
    let (_, _, _, r_arm_pitch, bob, torso_lean) =
        standing_worker_pose(motion, appearance_seed, time);
    let base = Mat4::from_translation(Vec3::new(motion.pos.x, bob, motion.pos.z))
        * Mat4::from_rotation_y(motion.yaw);
    let torso = base
        * Mat4::from_translation(Vec3::new(0.0, 1.02, 0.0))
        * Mat4::from_rotation_x(torso_lean);
    let shoulder = torso
        * Mat4::from_translation(Vec3::new(0.25, 0.18, 0.0))
        * Mat4::from_rotation_x(r_arm_pitch);
    let hand_world = shoulder.transform_point3(Vec3::new(0.0, -0.44, 0.05));
    hand_world + Vec3::new(0.0, -0.02, 0.0)
}

/// Shared pose solver for standing/walking break-room workers:
/// returns `(leg_swing, head_yaw, head_pitch, r_arm_pitch, bob, torso_lean)`.
fn standing_worker_pose(
    motion: &WorkerMotionState,
    appearance_seed: u32,
    time: f32,
) -> (f32, f32, f32, f32, f32, f32) {
    let phase = time + (appearance_seed as f32) * 0.37;
    if motion.is_moving {
        let swing = motion.walk_cycle.sin() * 0.52;
        let bob = (motion.walk_cycle * 2.0).sin().abs() * 0.04;
        let lean = if motion.hurrying_back { 0.12 } else { 0.03 };
        let r_arm = if motion.holding_coffee {
            -0.84 + (motion.walk_cycle * 2.0).sin() * 0.04
        } else {
            swing * 0.68
        };
        (swing, 0.0, 0.02, r_arm, bob, lean)
    } else {
        match motion.phase {
            WorkerBreakPhase::BrewingCoffee => {
                // Slight forward lean & arm extended holding mug under coffee spout
                let pour_bob = (phase * 3.0).sin() * 0.02;
                (0.0, 0.0, 0.15, -1.08 + pour_bob, 0.0, 0.07)
            }
            WorkerBreakPhase::DrinkingCoffee => {
                // Slow deadpan periodic sip: lift mug smoothly toward mouth every few seconds
                let sip_wave = ((phase * 1.15).sin() - 0.35).clamp(0.0, 0.65) / 0.65;
                let sip_smooth = sip_wave * sip_wave * (3.0 - 2.0 * sip_wave);
                let head_yaw = (phase * 0.65).sin() * 0.24 * (1.0 - sip_smooth);
                let head_pitch = -0.10 * sip_smooth;
                let r_arm = -0.88 - 0.58 * sip_smooth;
                (0.0, head_yaw, head_pitch, r_arm, 0.0, 0.01)
            }
            WorkerBreakPhase::WaitingForCoffee => {
                let look = (phase * 0.85).sin() * 0.26;
                (0.0, look, 0.03, -0.10, 0.0, 0.0)
            }
            _ => (0.0, 0.0, 0.0, -0.10, 0.0, 0.0),
        }
    }
}

/// Render an articulated standing/walking AI worker away from their cubicle (coffee run / break room).
fn build_standing_agent(
    mb: &mut MeshBuilder,
    agent: &AgentSession,
    motion: &WorkerMotionState,
    time: f32,
) {
    let (suit, base_tie, skin, hair) = suit_palette(agent.appearance_seed);
    let is_swarm = agent.is_swarm();
    let tie = if is_swarm {
        [0.64, 0.44, 0.96, 1.0]
    } else {
        base_tie
    };
    let pants = [suit[0] * 0.85, suit[1] * 0.85, suit[2] * 0.85, 1.0];
    let phase = time + (agent.appearance_seed as f32) * 0.37;
    let breathe = (phase * 2.1).sin() * 0.007;

    let (swing, head_yaw, head_pitch, r_arm_pitch, bob, torso_lean) =
        standing_worker_pose(motion, agent.appearance_seed, time);
    let l_arm_pitch = if motion.is_moving {
        -swing * 0.68
    } else if motion.phase == WorkerBreakPhase::BrewingCoffee {
        -0.22
    } else {
        -0.08
    };

    let base = Mat4::from_translation(Vec3::new(motion.pos.x, bob, motion.pos.z))
        * Mat4::from_rotation_y(motion.yaw);

    // Legs & shoes (shoe bottom at rest: 0.72 - 0.655 - 0.055 = 0.010 >= 0.008)
    for (side, leg_ang) in [(-0.10f32, swing), (0.10f32, -swing)] {
        let hip = base
            * Mat4::from_translation(Vec3::new(side, 0.72, 0.0))
            * Mat4::from_rotation_x(leg_ang);
        mb.push_box_xform(
            hip * Mat4::from_translation(Vec3::new(0.0, -0.33, 0.0)),
            Vec3::new(0.072, 0.33, 0.080),
            tiles::SUIT_FABRIC,
            pants,
            0.0,
        );
        mb.push_box_xform(
            hip * Mat4::from_translation(Vec3::new(0.0, -0.655, 0.038)),
            Vec3::new(0.075, 0.055, 0.125),
            tiles::SOLID_WHITE,
            [0.14, 0.13, 0.13, 1.0],
            0.0,
        );
    }

    // Suit jacket torso
    let torso = base
        * Mat4::from_translation(Vec3::new(0.0, 1.02 + breathe, 0.0))
        * Mat4::from_rotation_x(torso_lean);
    mb.push_box_xform(
        torso,
        Vec3::new(0.21, 0.28, 0.12),
        tiles::SUIT_FABRIC,
        suit,
        0.0,
    );
    // White shirt V + tie
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.0, 0.06, 0.122)),
        Vec3::new(0.064, 0.15, 0.012),
        tiles::SOLID_WHITE,
        [0.94, 0.95, 0.93, 1.0],
        0.0,
    );
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.0, 0.02, 0.130)),
        Vec3::new(0.024, 0.17, 0.01),
        tiles::SOLID_WHITE,
        tie,
        0.0,
    );
    // Corporate ID badge (+ violet lanyard for swarm workers)
    let (badge_col, badge_emissive) = if is_swarm {
        ([0.78, 0.64, 1.0, 1.0], 0.35)
    } else {
        ([0.92, 0.94, 0.90, 1.0], 0.0)
    };
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.09, 0.04, 0.130)),
        Vec3::new(0.032, 0.045, 0.008),
        tiles::SOLID_WHITE,
        badge_col,
        badge_emissive,
    );
    if is_swarm {
        let lanyard_col = [0.64, 0.44, 0.96, 1.0];
        mb.push_box_xform(
            torso * Mat4::from_translation(Vec3::new(0.0, 0.282, -0.052)),
            Vec3::new(0.112, 0.014, 0.066),
            tiles::SOLID_WHITE,
            lanyard_col,
            0.25,
        );
        mb.push_box_xform(
            torso * Mat4::from_translation(Vec3::new(0.09, 0.155, 0.128)),
            Vec3::new(0.012, 0.120, 0.007),
            tiles::SOLID_WHITE,
            lanyard_col,
            0.25,
        );
    }

    // Head + hair cap
    let head = torso
        * Mat4::from_translation(Vec3::new(0.0, 0.42, 0.0))
        * Mat4::from_rotation_y(head_yaw)
        * Mat4::from_rotation_x(head_pitch);
    mb.push_box_xform(
        head,
        Vec3::new(0.125, 0.138, 0.125),
        tiles::SOLID_WHITE,
        skin,
        0.0,
    );
    mb.push_box_xform(
        head * Mat4::from_translation(Vec3::new(0.0, 0.09, -0.015)),
        Vec3::new(0.132, 0.065, 0.135),
        tiles::SOLID_WHITE,
        hair,
        0.0,
    );

    // Left & right articulated arms
    for (side, arm_ang) in [(-1.0f32, l_arm_pitch), (1.0f32, r_arm_pitch)] {
        let shoulder = torso
            * Mat4::from_translation(Vec3::new(side * 0.25, 0.18, 0.0))
            * Mat4::from_rotation_x(arm_ang);
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.20, 0.0)),
            Vec3::new(0.064, 0.22, 0.068),
            tiles::SUIT_FABRIC,
            suit,
            0.0,
        );
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.43, 0.0)),
            Vec3::new(0.052, 0.052, 0.055),
            tiles::SOLID_WHITE,
            skin,
            0.0,
        );
    }

    // Upright ceramic coffee mug held in right hand while brewing, sipping, or carrying back!
    let show_mug = motion.holding_coffee || motion.phase == WorkerBreakPhase::BrewingCoffee;
    if show_mug {
        let mug_pos = worker_held_mug_pos(motion, agent.appearance_seed, time);
        let filled = motion.holding_coffee || motion.phase_progress > 0.35;
        let mug_xform = Mat4::from_translation(mug_pos) * Mat4::from_rotation_y(motion.yaw);
        build_coffee_mug(mb, mug_xform, [0.95, 0.93, 0.88, 1.0], filled);
    }
}

fn build_player_manager(mb: &mut MeshBuilder, player: &PlayerState) {
    let p = player.pos;
    let swing = if player.is_moving {
        player.walk_cycle.sin() * 0.55
    } else {
        0.0
    };
    let bob = if player.is_moving {
        (player.walk_cycle * 2.0).sin().abs() * 0.045
    } else {
        0.0
    };

    let base =
        Mat4::from_translation(Vec3::new(p.x, bob, p.z)) * Mat4::from_rotation_y(player.yaw);

    // Classic middle-manager taupe-brown suit matching the reference image!
    let suit = [0.49, 0.43, 0.34, 1.0];
    let pants = [0.42, 0.37, 0.29, 1.0];
    let skin = [0.87, 0.72, 0.58, 1.0];
    let hair = [0.26, 0.19, 0.13, 1.0];
    let tie = [0.46, 0.16, 0.16, 1.0];

    // Walking legs (shoe bottom at rest: 0.74 - 0.675 - 0.055 = 0.010 >= 0.008).
    for (side, leg_ang) in [(-0.105f32, swing), (0.105f32, -swing)] {
        let hip = base
            * Mat4::from_translation(Vec3::new(side, 0.74, 0.0))
            * Mat4::from_rotation_x(leg_ang);
        mb.push_box_xform(
            hip * Mat4::from_translation(Vec3::new(0.0, -0.34, 0.0)),
            Vec3::new(0.075, 0.34, 0.085),
            tiles::SUIT_FABRIC,
            pants,
            0.0,
        );
        mb.push_box_xform(
            hip * Mat4::from_translation(Vec3::new(0.0, -0.675, 0.04)),
            Vec3::new(0.078, 0.055, 0.13),
            tiles::SOLID_WHITE,
            [0.14, 0.13, 0.12, 1.0],
            0.0,
        );
    }

    // Suit jacket torso
    let torso = base * Mat4::from_translation(Vec3::new(0.0, 1.06, 0.0));
    mb.push_box_xform(
        torso,
        Vec3::new(0.22, 0.30, 0.13),
        tiles::SUIT_FABRIC,
        suit,
        0.0,
    );
    // White shirt + tie + corporate badge
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.0, 0.07, 0.132)),
        Vec3::new(0.068, 0.16, 0.012),
        tiles::SOLID_WHITE,
        [0.95, 0.96, 0.94, 1.0],
        0.0,
    );
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.0, 0.02, 0.140)),
        Vec3::new(0.026, 0.18, 0.01),
        tiles::SOLID_WHITE,
        tie,
        0.0,
    );
    mb.push_box_xform(
        torso * Mat4::from_translation(Vec3::new(0.10, 0.05, 0.140)),
        Vec3::new(0.036, 0.048, 0.008),
        tiles::SOLID_WHITE,
        [0.95, 0.96, 0.92, 1.0],
        0.0,
    );

    // Head + neat corporate hair
    let head = torso * Mat4::from_translation(Vec3::new(0.0, 0.44, 0.0));
    mb.push_box_xform(
        head,
        Vec3::new(0.13, 0.145, 0.13),
        tiles::SOLID_WHITE,
        skin,
        0.0,
    );
    mb.push_box_xform(
        head * Mat4::from_translation(Vec3::new(0.0, 0.095, -0.015)),
        Vec3::new(0.138, 0.068, 0.14),
        tiles::SOLID_WHITE,
        hair,
        0.0,
    );

    // Swinging arms (opposite to legs)
    for (side, arm_ang) in [(-1.0f32, -swing * 0.7), (1.0f32, swing * 0.7)] {
        let shoulder = torso
            * Mat4::from_translation(Vec3::new(side * 0.27, 0.20, 0.0))
            * Mat4::from_rotation_x(arm_ang);
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.22, 0.0)),
            Vec3::new(0.068, 0.24, 0.072),
            tiles::SUIT_FABRIC,
            suit,
            0.0,
        );
        // Hand
        mb.push_box_xform(
            shoulder * Mat4::from_translation(Vec3::new(0.0, -0.47, 0.0)),
            Vec3::new(0.055, 0.055, 0.058),
            tiles::SOLID_WHITE,
            skin,
            0.0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_kanban_mesh_renders_pins_attention_and_selection_ring() {
        let layout = OfficeLayout::build();
        let static_mb = build_static_office_mesh(&layout);
        assert!(!static_mb.indices.is_empty());

        let player = PlayerState::new(layout.spawn_pos);
        let worker_sim = WorkerBreakSim::new();
        let empty_visuals = HashMap::new();
        let mut empty_dyn = MeshBuilder::default();
        build_dynamic_mesh_with_kanban(
            &mut empty_dyn,
            &layout,
            &[],
            &worker_sim,
            &player,
            &empty_visuals,
            1.0,
        );

        let mut busy_visuals = HashMap::new();
        busy_visuals.insert(
            "alkonost".to_string(),
            KanbanBoardVisual {
                todo: 7,
                in_progress: 2,
                in_review: 1,
                done: 3,
                blocked: 1,
                attention: 1,
                selected: true,
            },
        );
        busy_visuals.insert(
            "macbookpro".to_string(),
            KanbanBoardVisual {
                todo: 2,
                in_progress: 1,
                in_review: 0,
                done: 1,
                blocked: 0,
                attention: 0,
                selected: false,
            },
        );
        let mut busy_dyn = MeshBuilder::default();
        build_dynamic_mesh_with_kanban(
            &mut busy_dyn,
            &layout,
            &[],
            &worker_sim,
            &player,
            &busy_visuals,
            1.0,
        );
        assert!(
            busy_dyn.indices.len() > empty_dyn.indices.len(),
            "kanban pins + overflow pips + attention beacon should add dynamic geometry"
        );

        let mut dec_unselected = MeshBuilder::default();
        build_decal_mesh_with_kanban(
            &mut dec_unselected,
            &layout,
            &[],
            &worker_sim,
            &player,
            None,
            None,
            None,
            &empty_visuals,
            1.0,
        );
        let mut sel_visuals = HashMap::new();
        sel_visuals.insert(
            "matrix".to_string(),
            KanbanBoardVisual {
                selected: true,
                ..Default::default()
            },
        );
        let mut dec_selected = MeshBuilder::default();
        build_decal_mesh_with_kanban(
            &mut dec_selected,
            &layout,
            &[],
            &worker_sim,
            &player,
            None,
            None,
            None,
            &sel_visuals,
            1.0,
        );
        assert!(
            dec_selected.indices.len() > dec_unselected.indices.len(),
            "selected machine wall kanban board should render floor selection ring decals"
        );
    }

    #[test]
    fn room_banners_mesh_emits_one_quad_per_host_office() {
        let layout = OfficeLayout::build();
        let slogans: Vec<&str> = layout.host_pods.iter().map(|p| p.slogan).collect();
        let (_img, uvs) = crate::renderer::textures::build_room_banner_atlas(&slogans);
        let banners = build_room_banners_mesh(&layout, &uvs);
        assert_eq!(banners.vertices.len(), layout.host_pods.len() * 4);
        assert_eq!(banners.indices.len(), layout.host_pods.len() * 6);
    }
}
