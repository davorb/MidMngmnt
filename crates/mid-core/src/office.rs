use crate::dialogue::assign_host_wall_slogans;
use crate::model::{AgentSession, HostInfo};
use glam::{Vec2, Vec3};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

/// 2D axis-aligned collision box on the XZ office floor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColliderAabb {
    pub min_x: f32,
    pub max_x: f32,
    pub min_z: f32,
    pub max_z: f32,
}

impl ColliderAabb {
    pub const fn new(min_x: f32, max_x: f32, min_z: f32, max_z: f32) -> Self {
        Self {
            min_x,
            max_x,
            min_z,
            max_z,
        }
    }

    pub fn center(&self) -> Vec2 {
        Vec2::new((self.min_x + self.max_x) * 0.5, (self.min_z + self.max_z) * 0.5)
    }

    pub fn size(&self) -> Vec2 {
        Vec2::new(self.max_x - self.min_x, self.max_z - self.min_z)
    }

    pub fn contains_point(&self, p: Vec2) -> bool {
        p.x >= self.min_x && p.x <= self.max_x && p.y >= self.min_z && p.y <= self.max_z
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_z < other.max_z
            && self.max_z > other.min_z
    }

    pub fn intersects_circle(&self, pos: Vec2, radius: f32) -> bool {
        let closest_x = pos.x.clamp(self.min_x, self.max_x);
        let closest_z = pos.y.clamp(self.min_z, self.max_z);
        let dx = pos.x - closest_x;
        let dz = pos.y - closest_z;
        dx * dx + dz * dz < radius * radius
    }

    /// Resolve circle-vs-AABB overlap on XZ plane, returning pushed position.
    pub fn resolve_circle(&self, pos: Vec2, radius: f32) -> Vec2 {
        let closest_x = pos.x.clamp(self.min_x, self.max_x);
        let closest_z = pos.y.clamp(self.min_z, self.max_z);
        let dx = pos.x - closest_x;
        let dz = pos.y - closest_z;
        let dist_sq = dx * dx + dz * dz;

        if dist_sq >= radius * radius {
            return pos;
        }

        if dist_sq > 1e-6 {
            let dist = dist_sq.sqrt();
            let push = radius - dist;
            Vec2::new(pos.x + (dx / dist) * push, pos.y + (dz / dist) * push)
        } else {
            // Center is inside the box; push out along minimum penetration axis.
            let left = (pos.x - self.min_x).abs();
            let right = (self.max_x - pos.x).abs();
            let top = (pos.y - self.min_z).abs();
            let bottom = (self.max_z - pos.y).abs();
            let m = left.min(right).min(top).min(bottom);
            if m == left {
                Vec2::new(self.min_x - radius, pos.y)
            } else if m == right {
                Vec2::new(self.max_x + radius, pos.y)
            } else if m == top {
                Vec2::new(pos.x, self.min_z - radius)
            } else {
                Vec2::new(pos.x, self.max_z + radius)
            }
        }
    }
}

/// A structural wall segment (outer shell, break room partition, or cubicle divider).
#[derive(Debug, Clone, Copy)]
pub struct WallRect {
    pub min_x: f32,
    pub max_x: f32,
    pub min_z: f32,
    pub max_z: f32,
    pub height: f32,
    pub kind: WallKind,
}

impl WallRect {
    pub const fn as_aabb(&self) -> ColliderAabb {
        ColliderAabb::new(self.min_x, self.max_x, self.min_z, self.max_z)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallKind {
    OuterBack,
    OuterCutawayTrim,
    BreakRoomPartition,
    CfoOfficePartition,
    CorridorGlassWall,
    CorridorCutawayRail,
    CorridorWall,
    HostOfficeWall,
    CubicleDivider,
}

/// Floor surface category for rendering distinct rooms, corridors, and cutaway diorama slabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloorZoneKind {
    CommonHallway,
    BreakRoom,
    CfoCorridor,
    CfoOffice,
    HostCorridor { pod_index: usize },
    HostOffice { pod_index: usize },
}

/// A rectangular walkable floor zone belonging to a room or connecting corridor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloorZone {
    pub bounds: ColliderAabb,
    pub kind: FloorZoneKind,
}

/// Dedicated connecting corridor leading from the central spine hallway to a host's private office.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostCorridor {
    /// Walkable interior footprint of the connecting corridor.
    pub bounds: ColliderAabb,
    /// Center of the spine-side corridor entrance threshold.
    pub spine_entry: Vec3,
    /// Center of the host-office-side doorway threshold.
    pub office_doorway: Vec3,
    /// Clear open width of the corridor & office doorway in meters.
    pub width: f32,
    /// Height of the host office west wall framing the doorway lintel.
    pub doorway_wall_height: f32,
}

/// Input specification for generating one host's dedicated cubicle pod in the office.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPodSpec {
    pub host_name: String,
    pub is_local: bool,
    pub connected: bool,
    pub agent_count: usize,
}

impl HostPodSpec {
    pub fn from_host_info(info: &HostInfo) -> Self {
        Self {
            host_name: info.name.clone(),
            is_local: info.is_local,
            connected: info.connected,
            agent_count: info.agent_count,
        }
    }
}

/// Wall-mounted institutional slogan banner centered on a host office's North back wall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomBanner {
    pub center: Vec3,
    pub half_width: f32,
    pub half_height: f32,
}

/// A dedicated private office room (with its own connecting corridor) for a single machine/host.
#[derive(Debug, Clone)]
pub struct HostPod {
    pub host_name: String,
    pub is_local: bool,
    pub connected: bool,
    /// Interior walkable footprint of this host's dedicated private office room.
    pub bounds: ColliderAabb,
    /// Dedicated corridor connecting the central hallway spine to this host's office.
    pub corridor: HostCorridor,
    /// Exclusive wall-mounted Kanban board inside this machine's private office
    /// (`None` for observe-only swarm pods).
    pub kanban_board: Option<WallKanbanBoard>,
    pub sign_pos: Vec3,
    /// Wall-mounted ironic corporate slogan banner on this room's North interior wall.
    pub banner: RoomBanner,
    /// Deterministic unique wall slogan assigned to this machine/room.
    pub slogan: &'static str,
    pub cubicle_indices: Vec<usize>,
    pub accent_color: [f32; 4],
}

/// Physical desk + chair + CRT cubicle slot that hosts one AI agent.
#[derive(Debug, Clone, Copy)]
pub struct CubicleSlot {
    pub slot_index: usize,
    /// Owning pod index inside `OfficeLayout::host_pods`.
    pub pod_index: usize,
    pub center: Vec3,
    pub desk_pos: Vec3,
    pub chair_pos: Vec3,
    pub crt_pos: Vec3,
    /// Yaw in radians that the seated agent faces (0 = +Z, PI = -Z).
    pub facing_yaw: f32,
    /// Ideal standing point right outside the open cubicle entrance for the manager.
    pub inspect_stand_pos: Vec3,
    /// Anchor height for diegetic floating world-space status nameplate.
    pub label_anchor: Vec3,
    /// World-space center of the cubicle's open entrance doorway threshold.
    pub entrance_center: Vec3,
    /// Clear open width of the cubicle entrance in meters (guaranteed >= 1.1m).
    pub entrance_width: f32,
    /// Outward XZ unit vector pointing from inside the cubicle into the walking aisle.
    pub entrance_dir: Vec2,
}

/// Tall metal 4-drawer filing cabinet placement.
#[derive(Debug, Clone, Copy)]
pub struct FilingCabinet {
    pub pos: Vec3,
    pub yaw: f32,
}

/// Role of a designated standing spot inside the Break Room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BreakRoomSpotKind {
    /// Directly in front of the coffee maker on the west kitchenette counter.
    CoffeeMaker,
    /// Queuing position waiting for the coffee maker to become available.
    CoffeeQueue,
    /// Casual break room standing spot for sipping coffee clear of the counter & doorway.
    Lounge,
}

/// Walkable standing spot inside the Break Room with a natural facing yaw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BreakRoomSpot {
    pub kind: BreakRoomSpotKind,
    pub stand_pos: Vec3,
    pub facing_yaw: f32,
}

/// Overhead suspended fluorescent ceiling fixture.
#[derive(Debug, Clone, Copy)]
pub struct LightFixture {
    pub pos: Vec3,
    pub length: f32,
    pub along_z: bool,
}

/// Wall-mounted physical 4-column Kanban board exclusive to a machine's private office.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallKanbanBoard {
    pub center: Vec3,
    pub width: f32,
    pub height: f32,
    pub normal: Vec3,
    pub stand_pos: Vec3,
    pub label_anchor: Vec3,
}

impl WallKanbanBoard {
    /// Horizontal left-to-right axis along the board face (`right.cross(Vec3::Y) == normal`).
    pub fn right_axis(&self) -> Vec3 {
        if self.normal.x.abs() > 0.5 {
            if self.normal.x >= 0.0 {
                Vec3::NEG_Z
            } else {
                Vec3::Z
            }
        } else if self.normal.z >= 0.0 {
            Vec3::X
        } else {
            Vec3::NEG_X
        }
    }

    /// World-space mounting plane anchor directly behind `center` (`center - normal * 0.04`).
    pub fn wall_origin(&self) -> Vec3 {
        self.center - self.normal * 0.04
    }
}

/// Enclosed skybridge corridor connecting the Main Office Building to the separate CFO Executive Building.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CfoCorridor {
    pub bounds: ColliderAabb,
    /// World-space center of the Main Building portal threshold entering the corridor.
    pub main_portal_center: Vec3,
    /// World-space center of the CFO Building portal threshold exiting the corridor.
    pub cfo_portal_center: Vec3,
}

/// Separate executive building housing the Chief Financial Officer (CFO) and agent analytics desk.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CfoOffice {
    pub bounds: ColliderAabb,
    pub desk_pos: Vec3,
    pub chair_pos: Vec3,
    /// Yaw in radians that the seated CFO faces (+X toward doorway / incoming manager).
    pub facing_yaw: f32,
    /// Walkable briefing spot inside the CFO Building directly across the executive desk.
    pub stand_pos: Vec3,
    /// Anchor height for diegetic floating world-space CFO nameplate.
    pub label_anchor: Vec3,
    /// World-space center of the open executive doorway threshold.
    pub doorway_center: Vec3,
}

// Parametric cubicle, office, & corridor geometry constants (meters).
const DIV_T: f32 = 0.11;
const DIV_H: f32 = 1.38;
const CUBICLE_W: f32 = 2.76;
const CUBICLE_BACK_OFFSET: f32 = 1.31; // outer -Z edge of back divider relative to cz
const CUBICLE_FRONT_OFFSET: f32 = 0.85; // outer +Z edge of side walls & front stub relative to cz
const CUBICLE_DEPTH: f32 = CUBICLE_BACK_OFFSET + CUBICLE_FRONT_OFFSET; // 2.16m
const FRONT_RETURN_LEN: f32 = 0.58; // short -X doorway framing return wall on +Z face
const INTERNAL_AISLE_Z: f32 = 1.89; // clear walking aisle between stacked rows inside an office
const ROW_PITCH_Z: f32 = CUBICLE_DEPTH + INTERNAL_AISLE_Z; // 4.05m

const WALL_T: f32 = 0.16; // structural corridor & host-office partition wall thickness
const CUT_T: f32 = 0.18; // cutaway diorama trim thickness
const CUT_H: f32 = 0.24; // low cutaway trim height for unobstructed isometric sightlines
const CORR_WALL_H: f32 = 2.35; // corridor north wall & south spine west wall height
const OFFICE_WALL_H: f32 = 2.45; // remote/secondary host office back wall height (< void gap for zero iso occlusion)
const OUTER_WALL_H: f32 = 3.15; // full-height diorama back walls on North/West outer shell

const SPINE_MIN_X: f32 = -5.80; // flush with Break Room & CFO Office east partition walls
const SPINE_MAX_X: f32 = -3.20; // 2.60m wide central spine corridor
const CORRIDOR_LEN: f32 = 3.60; // distinct Severance hallway leading from spine to each host office
const CORRIDOR_W: f32 = 2.00; // clear interior width of each host corridor & doorway
const OFFICE_MIN_X: f32 = SPINE_MAX_X + CORRIDOR_LEN; // 0.40m

const OFFICE_PAD_LEFT: f32 = 1.75; // generous west interior Kanban gallery aisle inside each host office
const OFFICE_PAD_RIGHT: f32 = 0.90; // clean east margin inside each host office
const OFFICE_PAD_NORTH: f32 = 1.00; // north wall clearance behind cubicles (fits back filing cabinets)
const OFFICE_AISLE_TO_CORR: f32 = 0.05; // offset from last cubicle row front to corridor north edge
const OFFICE_CORR_SOUTH_NIB: f32 = 0.25; // south doorway jamb pilaster width on host office west wall
const OFFICE_VOID_GAP_Z: f32 = 2.65; // empty dark void separating neighboring host offices (> OFFICE_WALL_H)

const NAV_CELL_SIZE: f32 = 0.25;
const DEFAULT_NAV_RADIUS: f32 = 0.36;

/// Precomputed 2D walkability grid backing sub-millisecond A* click-to-walk queries.
#[derive(Debug, Clone)]
struct NavGrid {
    origin_x: f32,
    origin_z: f32,
    cell_size: f32,
    nx: usize,
    nz: usize,
    radius: f32,
    walkable: Vec<bool>,
}

impl NavGrid {
    fn build(
        min_x: f32,
        max_x: f32,
        min_z: f32,
        max_z: f32,
        floor_zones: &[FloorZone],
        colliders: &[ColliderAabb],
        void_blockers: &[ColliderAabb],
        radius: f32,
    ) -> Self {
        let cell_size = NAV_CELL_SIZE;
        let nx = (((max_x - min_x) / cell_size).ceil() as usize).max(1);
        let nz = (((max_z - min_z) / cell_size).ceil() as usize).max(1);
        let mut walkable = vec![false; nx * nz];

        for iz in 0..nz {
            let wz = min_z + (iz as f32 + 0.5) * cell_size;
            if wz < min_z + radius || wz > max_z - radius {
                continue;
            }
            for ix in 0..nx {
                let wx = min_x + (ix as f32 + 0.5) * cell_size;
                if wx < min_x + radius || wx > max_x - radius {
                    continue;
                }
                let p = Vec2::new(wx, wz);
                if floor_zones.iter().any(|z| z.bounds.contains_point(p))
                    && !colliders.iter().any(|c| c.intersects_circle(p, radius))
                    && !void_blockers.iter().any(|c| c.intersects_circle(p, radius))
                {
                    walkable[iz * nx + ix] = true;
                }
            }
        }

        Self {
            origin_x: min_x,
            origin_z: min_z,
            cell_size,
            nx,
            nz,
            radius,
            walkable,
        }
    }

    #[inline]
    fn idx(&self, ix: usize, iz: usize) -> usize {
        iz * self.nx + ix
    }

    #[inline]
    fn is_walkable(&self, ix: usize, iz: usize) -> bool {
        self.walkable[self.idx(ix, iz)]
    }

    #[inline]
    fn cell_center(&self, ix: usize, iz: usize) -> Vec2 {
        Vec2::new(
            self.origin_x + (ix as f32 + 0.5) * self.cell_size,
            self.origin_z + (iz as f32 + 0.5) * self.cell_size,
        )
    }

    #[inline]
    fn world_to_cell(&self, p: Vec2) -> (usize, usize) {
        let ix = ((p.x - self.origin_x) / self.cell_size)
            .floor()
            .clamp(0.0, (self.nx - 1) as f32) as usize;
        let iz = ((p.y - self.origin_z) / self.cell_size)
            .floor()
            .clamp(0.0, (self.nz - 1) as f32) as usize;
        (ix, iz)
    }

    /// Find the closest walkable grid cell to `target` via expanding BFS rings.
    fn nearest_walkable_cell(&self, target: Vec2) -> Option<(usize, usize)> {
        let start = self.world_to_cell(target);
        if self.is_walkable(start.0, start.1) {
            return Some(start);
        }

        let mut visited = vec![false; self.nx * self.nz];
        let mut queue = VecDeque::new();
        visited[self.idx(start.0, start.1)] = true;
        queue.push_back((start.0, start.1, 0u32));

        let mut best: Option<((usize, usize), f32)> = None;
        let mut found_ring: Option<u32> = None;

        while let Some((cx, cz, dist)) = queue.pop_front() {
            // Once we have inspected one full ring past the first hit, stop.
            if let Some(ring) = found_ring
                && dist > ring + 1
            {
                break;
            }

            if self.is_walkable(cx, cz) {
                let d2 = (self.cell_center(cx, cz) - target).length_squared();
                if best.is_none_or(|(_, bd2)| d2 < bd2) {
                    best = Some(((cx, cz), d2));
                }
                if found_ring.is_none() {
                    found_ring = Some(dist);
                }
            }

            for (dx, dz) in [(-1isize, 0), (1, 0), (0, -1), (0, 1)] {
                let nx_i = cx as isize + dx;
                let nz_i = cz as isize + dz;
                if nx_i >= 0
                    && nx_i < self.nx as isize
                    && nz_i >= 0
                    && nz_i < self.nz as isize
                {
                    let (ux, uz) = (nx_i as usize, nz_i as usize);
                    let id = self.idx(ux, uz);
                    if !visited[id] {
                        visited[id] = true;
                        queue.push_back((ux, uz, dist + 1));
                    }
                }
            }
        }

        best.map(|(cell, _)| cell)
    }

    /// 8-directional A* with octile heuristic and strict no-diagonal-corner-cutting.
    fn astar(&self, start: (usize, usize), goal: (usize, usize)) -> Vec<(usize, usize)> {
        if start == goal {
            return vec![start];
        }

        let total = self.nx * self.nz;
        let start_idx = self.idx(start.0, start.1);
        let goal_idx = self.idx(goal.0, goal.1);

        let mut g_score = vec![u32::MAX; total];
        let mut came_from = vec![usize::MAX; total];
        let mut closed = vec![false; total];
        let mut heap: BinaryHeap<Reverse<(u32, u32, usize)>> = BinaryHeap::new();

        let octile = |a: (usize, usize), b: (usize, usize)| -> u32 {
            let dx = a.0.abs_diff(b.0) as u32;
            let dz = a.1.abs_diff(b.1) as u32;
            let diag = dx.min(dz);
            let straight = dx.max(dz) - diag;
            diag * 1414 + straight * 1000
        };

        let start_h = octile(start, goal);
        g_score[start_idx] = 0;
        heap.push(Reverse((start_h, start_h, start_idx)));

        // Track closest reachable node to goal in case goal lies in a disconnected pocket.
        let mut best_fallback_idx = start_idx;
        let mut best_fallback_h = start_h;

        const DIRS: [(isize, isize, u32); 8] = [
            (-1, 0, 1000),
            (1, 0, 1000),
            (0, -1, 1000),
            (0, 1, 1000),
            (-1, -1, 1414),
            (1, -1, 1414),
            (-1, 1, 1414),
            (1, 1, 1414),
        ];

        let mut target_reached = false;
        while let Some(Reverse((_f, _h, curr))) = heap.pop() {
            if closed[curr] {
                continue;
            }
            closed[curr] = true;

            if curr == goal_idx {
                target_reached = true;
                break;
            }

            let cx = curr % self.nx;
            let cz = curr / self.nx;
            let cur_g = g_score[curr];

            for (dx, dz, step_cost) in DIRS {
                let nx_i = cx as isize + dx;
                let nz_i = cz as isize + dz;
                if nx_i < 0
                    || nx_i >= self.nx as isize
                    || nz_i < 0
                    || nz_i >= self.nz as isize
                {
                    continue;
                }
                let ux = nx_i as usize;
                let uz = nz_i as usize;
                if !self.is_walkable(ux, uz) {
                    continue;
                }
                // Prevent diagonal corner cutting through blocked cardinal neighbors.
                if dx != 0 && dz != 0 && (!self.is_walkable(ux, cz) || !self.is_walkable(cx, uz)) {
                    continue;
                }

                let next_idx = self.idx(ux, uz);
                if closed[next_idx] {
                    continue;
                }

                let tentative_g = cur_g.saturating_add(step_cost);
                if tentative_g < g_score[next_idx] {
                    g_score[next_idx] = tentative_g;
                    came_from[next_idx] = curr;
                    let h = octile((ux, uz), goal);
                    if h < best_fallback_h {
                        best_fallback_h = h;
                        best_fallback_idx = next_idx;
                    }
                    let f = tentative_g.saturating_add(h);
                    heap.push(Reverse((f, h, next_idx)));
                }
            }
        }

        let end_idx = if target_reached {
            goal_idx
        } else {
            best_fallback_idx
        };

        let mut rev_path = Vec::new();
        let mut cursor = end_idx;
        while cursor != usize::MAX {
            rev_path.push((cursor % self.nx, cursor / self.nx));
            if cursor == start_idx {
                break;
            }
            cursor = came_from[cursor];
        }
        rev_path.reverse();
        rev_path
    }
}

/// Complete parametric floorplan of the MidMngmnt dystopian 90s office.
#[derive(Debug, Clone)]
pub struct OfficeLayout {
    pub min_x: f32,
    pub max_x: f32,
    pub min_z: f32,
    pub max_z: f32,
    /// Walkable footprint of the central hallway spine connecting common rooms & host corridors.
    pub spine_bounds: ColliderAabb,
    /// Disjoint/connected rectangular floor slabs forming the non-rectangular room-and-corridor layout.
    pub floor_zones: Vec<FloorZone>,
    pub break_room_bounds: ColliderAabb,
    /// World-space center of the coffee maker resting on the Break Room left counter.
    pub coffee_maker_pos: Vec3,
    /// Ordered walkable Break Room standing spots (index 0 is always `CoffeeMaker`).
    pub break_room_spots: Vec<BreakRoomSpot>,
    /// Enclosed executive corridor linking the Main Office Building to the separate CFO Building.
    pub cfo_corridor: CfoCorridor,
    /// Separate executive building west of the Main Building housing the CFO NPC.
    pub cfo_office: CfoOffice,
    pub host_pods: Vec<HostPod>,
    pub walls: Vec<WallRect>,
    pub cubicles: Vec<CubicleSlot>,
    pub filing_cabinets: Vec<FilingCabinet>,
    pub lights: Vec<LightFixture>,
    pub colliders: Vec<ColliderAabb>,
    /// Exterior empty-space blockers outside the two buildings and connecting corridor.
    void_blockers: Vec<ColliderAabb>,
    pub banner_center: Vec3,
    pub spawn_pos: Vec3,
    signature: u64,
    nav_grid: NavGrid,
}

impl Default for OfficeLayout {
    fn default() -> Self {
        Self::build()
    }
}

impl OfficeLayout {
    /// Minimum number of physical cubicles provisioned for a host pod.
    pub fn pod_cubicle_count(agent_count: usize) -> usize {
        agent_count.max(2)
    }

    /// Sensible default 3-host office layout matching the default mock workforce
    /// (`alkonost` local [3], `macbookpro` remote [2], `matrix` remote [2]).
    pub fn build() -> Self {
        let default_hosts = [
            HostPodSpec {
                host_name: "alkonost".to_string(),
                is_local: true,
                connected: true,
                agent_count: 3,
            },
            HostPodSpec {
                host_name: "macbookpro".to_string(),
                is_local: false,
                connected: true,
                agent_count: 2,
            },
            HostPodSpec {
                host_name: "matrix".to_string(),
                is_local: false,
                connected: true,
                agent_count: 2,
            },
        ];
        Self::build_for_hosts(&default_hosts)
    }

    /// Convenience builder from `HerdrAdapter::hosts()` output.
    pub fn build_for_host_infos(hosts: &[HostInfo]) -> Self {
        let specs: Vec<HostPodSpec> = hosts.iter().map(HostPodSpec::from_host_info).collect();
        Self::build_for_hosts(&specs)
    }

    /// Compute the deterministic layout signature for a host list without allocating geometry.
    /// Guaranteed to equal `OfficeLayout::build_for_hosts(hosts).layout_signature()`.
    pub fn signature_for_hosts(hosts: &[HostPodSpec]) -> u64 {
        let normalized = Self::normalize_specs(hosts);
        Self::hash_normalized_specs(&normalized)
    }

    /// Compute the deterministic layout signature directly from `HostInfo` summaries.
    pub fn signature_for_host_infos(hosts: &[HostInfo]) -> u64 {
        let specs: Vec<HostPodSpec> = hosts.iter().map(HostPodSpec::from_host_info).collect();
        Self::signature_for_hosts(&specs)
    }

    /// Stable hash representing the host pods and pod sizes in this layout.
    /// The 3D renderer compares this against `signature_for_host_infos` to decide when
    /// to rebuild static office meshes.
    pub fn layout_signature(&self) -> u64 {
        self.signature
    }

    /// Build a complete parametric office floorplan with one dedicated open-entrance cubicle pod
    /// per host, dynamically sized floor/walls/lights/cabinets, and the fixed Break Room wing.
    pub fn build_for_hosts(hosts: &[HostPodSpec]) -> Self {
        let specs = Self::normalize_specs(hosts);
        let signature = Self::hash_normalized_specs(&specs);

        // Anchor Break Room at its canonical front-left footprint so renderer fixtures stay flush.
        let min_x = -10.0f32;
        let min_z = -7.5f32;
        let break_room_bounds = ColliderAabb::new(-10.0, -5.8, 0.2, 7.5);

        let mut walls = Vec::new();
        let mut colliders = Vec::new();
        let mut cubicles = Vec::new();
        let mut host_pods = Vec::new();

        // Break Room partition walls (left-front wing, cutaway height 2.35m for clear iso sightlines).
        let br_back = WallRect {
            min_x: -10.0,
            max_x: -5.8,
            min_z: 0.05,
            max_z: 0.22,
            height: 2.35,
            kind: WallKind::BreakRoomPartition,
        };
        let br_right_top = WallRect {
            min_x: -5.96,
            max_x: -5.8,
            min_z: 0.22,
            max_z: 2.3,
            height: 2.35,
            kind: WallKind::BreakRoomPartition,
        };
        let br_right_bot = WallRect {
            min_x: -5.96,
            max_x: -5.8,
            min_z: 3.9,
            max_z: 7.5,
            height: 2.35,
            kind: WallKind::BreakRoomPartition,
        };
        for w in [br_back, br_right_top, br_right_bot] {
            walls.push(w);
            colliders.push(w.as_aabb());
        }

        // Break Room furniture colliders (counter, fridge, break table).
        colliders.push(ColliderAabb::new(-9.95, -9.05, 0.4, 4.4)); // L-counter left
        colliders.push(ColliderAabb::new(-9.95, -7.2, 0.3, 1.15)); // L-counter back
        colliders.push(ColliderAabb::new(-6.95, -6.05, 0.35, 1.25)); // Fridge
        colliders.push(ColliderAabb::new(-8.45, -7.15, 4.75, 5.95)); // Break table + chairs

        // Executive Skybridge Corridor + Separate CFO Executive Building west of the Main Building.
        // The CFO sits in an entirely separate architectural building across a 5.60m open void,
        // connected only by a 2.00m-wide enclosed executive corridor exiting the Main Building's
        // northwest lobby (`Z in [-3.40, -1.40]`).
        const CORRIDOR_MIN_Z: f32 = -3.40;
        const CORRIDOR_MAX_Z: f32 = -1.40;
        const CORRIDOR_CENTER_Z: f32 = -2.40;
        const CFO_MAX_X: f32 = -15.60;
        const CFO_MIN_X: f32 = -21.20;
        const CFO_MIN_Z: f32 = -5.20;
        const CFO_MAX_Z: f32 = 0.40;

        let cfo_corridor = CfoCorridor {
            bounds: ColliderAabb::new(CFO_MAX_X, min_x, CORRIDOR_MIN_Z, CORRIDOR_MAX_Z),
            main_portal_center: Vec3::new(min_x - 0.10, 0.0, CORRIDOR_CENTER_Z),
            cfo_portal_center: Vec3::new(CFO_MAX_X + 0.09, 0.0, CORRIDOR_CENTER_Z),
        };

        // Corridor side walls (spanning cleanly between CFO east facade -15.42 and Main west wall -10.20).
        let corridor_north = WallRect {
            min_x: CFO_MAX_X + 0.18,
            max_x: min_x - 0.20,
            min_z: CORRIDOR_MIN_Z - 0.16,
            max_z: CORRIDOR_MIN_Z,
            height: 2.55,
            kind: WallKind::CorridorGlassWall,
        };
        let corridor_south = WallRect {
            min_x: CFO_MAX_X + 0.18,
            max_x: min_x - 0.20,
            min_z: CORRIDOR_MAX_Z,
            max_z: CORRIDOR_MAX_Z + 0.16,
            height: 0.42,
            kind: WallKind::CorridorCutawayRail,
        };
        for w in [corridor_north, corridor_south] {
            walls.push(w);
            colliders.push(w.as_aabb());
        }

        // Separate CFO Executive Building shell (cutaway diorama matching Main Building).
        let cfo_bounds = ColliderAabb::new(CFO_MIN_X, CFO_MAX_X, CFO_MIN_Z, CFO_MAX_Z);
        let cfo_outer_north = WallRect {
            min_x: CFO_MIN_X - 0.20,
            max_x: CFO_MAX_X + 0.18,
            min_z: CFO_MIN_Z - 0.20,
            max_z: CFO_MIN_Z,
            height: 3.15,
            kind: WallKind::OuterBack,
        };
        let cfo_outer_west = WallRect {
            min_x: CFO_MIN_X - 0.20,
            max_x: CFO_MIN_X,
            min_z: CFO_MIN_Z,
            max_z: CFO_MAX_Z + 0.18,
            height: 3.15,
            kind: WallKind::OuterBack,
        };
        let cfo_east_north = WallRect {
            min_x: CFO_MAX_X,
            max_x: CFO_MAX_X + 0.18,
            min_z: CFO_MIN_Z,
            max_z: CORRIDOR_MIN_Z,
            height: 2.35,
            kind: WallKind::CfoOfficePartition,
        };
        let cfo_east_south = WallRect {
            min_x: CFO_MAX_X,
            max_x: CFO_MAX_X + 0.18,
            min_z: CORRIDOR_MAX_Z,
            max_z: CFO_MAX_Z,
            height: 0.22,
            kind: WallKind::OuterCutawayTrim,
        };
        let cfo_outer_south = WallRect {
            min_x: CFO_MIN_X,
            max_x: CFO_MAX_X + 0.18,
            min_z: CFO_MAX_Z,
            max_z: CFO_MAX_Z + 0.18,
            height: 0.22,
            kind: WallKind::OuterCutawayTrim,
        };
        for w in [
            cfo_outer_north,
            cfo_outer_west,
            cfo_east_north,
            cfo_east_south,
            cfo_outer_south,
        ] {
            walls.push(w);
            colliders.push(w.as_aabb());
        }

        // CFO Building interior furniture colliders (executive desk, leather chair, north credenza,
        // twin potted corner ficus plants, and twin guest briefing chairs).
        colliders.push(ColliderAabb::new(-19.45, -18.25, -3.42, -1.38)); // Executive mahogany desk
        colliders.push(ColliderAabb::new(-20.25, -19.40, -2.80, -2.00)); // CFO leather swivel chair
        colliders.push(ColliderAabb::new(-20.25, -16.75, -5.20, -4.52)); // North mahogany credenza
        colliders.push(ColliderAabb::new(-21.05, -20.30, -5.05, -4.30)); // NW potted ficus plant
        colliders.push(ColliderAabb::new(-21.05, -20.30, -0.50, 0.25)); // SW potted ficus plant
        colliders.push(ColliderAabb::new(-17.90, -17.20, -3.90, -3.20)); // North guest briefing chair
        colliders.push(ColliderAabb::new(-17.90, -17.20, -1.60, -0.90)); // South guest briefing chair

        let cfo_office = CfoOffice {
            bounds: cfo_bounds,
            desk_pos: Vec3::new(-18.85, 0.0, CORRIDOR_CENTER_Z),
            chair_pos: Vec3::new(-19.80, 0.0, CORRIDOR_CENTER_Z),
            facing_yaw: std::f32::consts::FRAC_PI_2,
            stand_pos: Vec3::new(-17.45, 0.0, CORRIDOR_CENTER_Z),
            label_anchor: Vec3::new(-18.95, 2.65, -3.45),
            doorway_center: Vec3::new(CFO_MAX_X + 0.09, 0.0, CORRIDOR_CENTER_Z),
        };

        // Place each host/machine in its own dedicated enclosed office east of the central spine,
        // connected by its own dedicated corridor and separated by dark void from other machines.
        struct PlacedOffice {
            spec: HostPodSpec,
            cubicle_count: usize,
            cols: usize,
            rows: usize,
            office_min_x: f32,
            office_max_x: f32,
            office_min_z: f32,
            office_max_z: f32,
            cubicles_x_start: f32,
            cubicles_z_start: f32,
            corr_min_z: f32,
            corr_max_z: f32,
            wall_height: f32,
        }

        let mut placed = Vec::with_capacity(specs.len());
        let mut cursor_z = min_z;
        let mut content_max_x = OFFICE_MIN_X;
        let mut content_max_z = 7.50f32;

        for (idx, spec) in specs.into_iter().enumerate() {
            let cubicle_count = Self::pod_cubicle_count(spec.agent_count);
            let (cols, rows) = pod_grid_dims(cubicle_count);
            let cubicles_w = cols as f32 * CUBICLE_W;
            let cubicles_d = (rows.saturating_sub(1)) as f32 * ROW_PITCH_Z + CUBICLE_DEPTH;

            let office_min_x = OFFICE_MIN_X;
            let cubicles_x_start = office_min_x + OFFICE_PAD_LEFT;
            let office_max_x = cubicles_x_start + cubicles_w + OFFICE_PAD_RIGHT;

            let office_min_z = cursor_z;
            let cubicles_z_start = office_min_z + OFFICE_PAD_NORTH;
            let last_row_front_z = cubicles_z_start + cubicles_d;
            let corr_min_z = last_row_front_z + OFFICE_AISLE_TO_CORR;
            let corr_max_z = corr_min_z + CORRIDOR_W;
            let office_max_z = corr_max_z + OFFICE_CORR_SOUTH_NIB;
            let wall_height = if idx == 0 {
                OUTER_WALL_H
            } else {
                OFFICE_WALL_H
            };

            content_max_x = content_max_x.max(office_max_x);
            content_max_z = content_max_z.max(office_max_z);
            cursor_z = office_max_z + OFFICE_VOID_GAP_Z;

            placed.push(PlacedOffice {
                spec,
                cubicle_count,
                cols,
                rows,
                office_min_x,
                office_max_x,
                office_min_z,
                office_max_z,
                cubicles_x_start,
                cubicles_z_start,
                corr_min_z,
                corr_max_z,
                wall_height,
            });
        }

        // Central Spine Corridor extends from north wall (-7.50) down past the Break Room and
        // flush with the southernmost host office/corridor.
        let spine_max_z = placed
            .last()
            .map(|p| p.office_max_z.max(7.50))
            .unwrap_or(7.50);
        let spine_bounds = ColliderAabb::new(SPINE_MIN_X, SPINE_MAX_X, min_z, spine_max_z);
        let max_x = content_max_x.max(10.0);
        let max_z = content_max_z.max(spine_max_z).max(7.50);

        // Floor zones forming the non-rectangular room-and-corridor diorama
        // (Main Hub Lobby + Break Room + Spine + CFO Skybridge + CFO Building + per-host corridors & offices).
        let mut floor_zones = Vec::with_capacity(5 + placed.len() * 2);
        // Open Northwest Lobby (Wall Kanban Gallery + CFO Skybridge Corridor portal)
        floor_zones.push(FloorZone {
            bounds: ColliderAabb::new(min_x, SPINE_MIN_X, min_z, 0.05),
            kind: FloorZoneKind::CommonHallway,
        });
        // Executive Skybridge Corridor linking Main Hub West Wall to separate CFO Building
        floor_zones.push(FloorZone {
            bounds: cfo_corridor.bounds,
            kind: FloorZoneKind::CfoCorridor,
        });
        // Separate CFO Executive Building
        floor_zones.push(FloorZone {
            bounds: cfo_bounds,
            kind: FloorZoneKind::CfoOffice,
        });
        // Break Room
        floor_zones.push(FloorZone {
            bounds: ColliderAabb::new(min_x, SPINE_MIN_X, 0.05, 7.50),
            kind: FloorZoneKind::BreakRoom,
        });
        // Central Spine Corridor
        floor_zones.push(FloorZone {
            bounds: spine_bounds,
            kind: FloorZoneKind::CommonHallway,
        });

        // Helper to push a structural wall + matching collider.
        let add_wall = |walls: &mut Vec<WallRect>,
                        colliders: &mut Vec<ColliderAabb>,
                        min_x: f32,
                        max_x: f32,
                        min_z: f32,
                        max_z: f32,
                        height: f32,
                        kind: WallKind| {
            if max_x <= min_x + 1e-4 || max_z <= min_z + 1e-4 {
                return;
            }
            let w = WallRect {
                min_x,
                max_x,
                min_z,
                max_z,
                height,
                kind,
            };
            walls.push(w);
            colliders.push(w.as_aabb());
        };

        // Helper to push a cubicle divider wall & matching collider.
        let add_divider =
            |walls: &mut Vec<WallRect>, colliders: &mut Vec<ColliderAabb>, x0: f32, x1: f32, z0: f32, z1: f32| {
                add_wall(walls, colliders, x0, x1, z0, z1, DIV_H, WallKind::CubicleDivider);
            };

        // Common Wing Outer Back Walls (North wall over Kanban + Spine; West wall split cleanly
        // around the Executive Skybridge Corridor portal `Z in [-3.40, -1.40]`).
        add_wall(
            &mut walls,
            &mut colliders,
            min_x - 0.20,
            SPINE_MAX_X + CUT_T,
            min_z - 0.20,
            min_z,
            OUTER_WALL_H,
            WallKind::OuterBack,
        );
        add_wall(
            &mut walls,
            &mut colliders,
            min_x - 0.20,
            min_x,
            min_z,
            CORRIDOR_MIN_Z,
            OUTER_WALL_H,
            WallKind::OuterBack,
        );
        add_wall(
            &mut walls,
            &mut colliders,
            min_x - 0.20,
            min_x,
            CORRIDOR_MAX_Z,
            7.50 + CUT_T,
            OUTER_WALL_H,
            WallKind::OuterBack,
        );

        // Break Room South cutaway closure wall (stops cleanly before Spine West wall if spine extends south).
        let br_south_max_x = if spine_max_z > 7.50 + 1e-3 {
            SPINE_MIN_X - WALL_T
        } else {
            SPINE_MIN_X
        };
        add_wall(
            &mut walls,
            &mut colliders,
            min_x,
            br_south_max_x,
            7.50,
            7.50 + CUT_T,
            CUT_H,
            WallKind::OuterCutawayTrim,
        );

        // Spine West wall south of Break Room (frames spine cleanly against south-west void).
        if spine_max_z > 7.50 + 1e-3 {
            add_wall(
                &mut walls,
                &mut colliders,
                SPINE_MIN_X - WALL_T,
                SPINE_MIN_X,
                7.50,
                spine_max_z + CUT_T,
                CORR_WALL_H,
                WallKind::CorridorWall,
            );
        }

        // Spine South cutaway closure wall.
        add_wall(
            &mut walls,
            &mut colliders,
            SPINE_MIN_X,
            SPINE_MAX_X + CUT_T,
            spine_max_z,
            spine_max_z + CUT_T,
            CUT_H,
            WallKind::OuterCutawayTrim,
        );

        // Spine East cutaway wall segments between corridor openings (sealed cleanly against void).
        let mut spine_east_cursor_z = min_z;
        for po in &placed {
            let seg_end_z = po.corr_min_z - WALL_T;
            if seg_end_z > spine_east_cursor_z + 1e-3 {
                add_wall(
                    &mut walls,
                    &mut colliders,
                    SPINE_MAX_X,
                    SPINE_MAX_X + CUT_T,
                    spine_east_cursor_z,
                    seg_end_z,
                    CUT_H,
                    WallKind::OuterCutawayTrim,
                );
            }
            spine_east_cursor_z = po.corr_max_z + CUT_T;
        }
        if spine_max_z > spine_east_cursor_z + 1e-3 {
            add_wall(
                &mut walls,
                &mut colliders,
                SPINE_MAX_X,
                SPINE_MAX_X + CUT_T,
                spine_east_cursor_z,
                spine_max_z,
                CUT_H,
                WallKind::OuterCutawayTrim,
            );
        }

        let pod_slogans =
            assign_host_wall_slogans(placed.iter().map(|po| po.spec.host_name.as_str()));

        let mut remote_palette_idx = 0usize;
        let mut pod_light_positions: Vec<(Vec3, f32)> = Vec::new();
        let mut corridor_light_positions: Vec<(Vec3, f32)> = Vec::new();
        let mut filing_cabinets = Vec::new();

        for (pod_idx, po) in placed.into_iter().enumerate() {
            let accent_color = if po.spec.is_local {
                LOCAL_ACCENT_COLOR
            } else {
                let c = REMOTE_ACCENT_PALETTE[remote_palette_idx % REMOTE_ACCENT_PALETTE.len()];
                remote_palette_idx += 1;
                c
            };

            // Register this host's dedicated corridor & private office floor zones.
            let corr_bounds =
                ColliderAabb::new(SPINE_MAX_X, po.office_min_x, po.corr_min_z, po.corr_max_z);
            let office_bounds = ColliderAabb::new(
                po.office_min_x,
                po.office_max_x,
                po.office_min_z,
                po.office_max_z,
            );
            floor_zones.push(FloorZone {
                bounds: corr_bounds,
                kind: FloorZoneKind::HostCorridor { pod_index: pod_idx },
            });
            floor_zones.push(FloorZone {
                bounds: office_bounds,
                kind: FloorZoneKind::HostOffice { pod_index: pod_idx },
            });

            // Corridor walls: tall North corridor wall + low cutaway South corridor wall.
            add_wall(
                &mut walls,
                &mut colliders,
                SPINE_MAX_X,
                po.office_min_x - WALL_T,
                po.corr_min_z - WALL_T,
                po.corr_min_z,
                CORR_WALL_H,
                WallKind::CorridorWall,
            );
            add_wall(
                &mut walls,
                &mut colliders,
                SPINE_MAX_X,
                po.office_min_x - WALL_T,
                po.corr_max_z,
                po.corr_max_z + CUT_T,
                CUT_H,
                WallKind::OuterCutawayTrim,
            );

            // Host Office North back wall (full 3.15m on Office 0 for the banner; 2.45m on subsequent offices).
            let north_t = if pod_idx == 0 { 0.20 } else { WALL_T };
            let north_kind = if pod_idx == 0 {
                WallKind::OuterBack
            } else {
                WallKind::HostOfficeWall
            };
            add_wall(
                &mut walls,
                &mut colliders,
                po.office_min_x - WALL_T,
                po.office_max_x + CUT_T,
                po.office_min_z - north_t,
                po.office_min_z,
                po.wall_height,
                north_kind,
            );

            // Host Office West wall split cleanly around the corridor doorway opening `[corr_min_z, corr_max_z]`.
            add_wall(
                &mut walls,
                &mut colliders,
                po.office_min_x - WALL_T,
                po.office_min_x,
                po.office_min_z,
                po.corr_min_z,
                po.wall_height,
                WallKind::HostOfficeWall,
            );
            add_wall(
                &mut walls,
                &mut colliders,
                po.office_min_x - WALL_T,
                po.office_min_x,
                po.corr_max_z,
                po.office_max_z + CUT_T,
                po.wall_height,
                WallKind::HostOfficeWall,
            );

            // Host Office East & South cutaway perimeter walls (unobstructed isometric sightlines).
            add_wall(
                &mut walls,
                &mut colliders,
                po.office_max_x,
                po.office_max_x + CUT_T,
                po.office_min_z,
                po.office_max_z,
                CUT_H,
                WallKind::OuterCutawayTrim,
            );
            add_wall(
                &mut walls,
                &mut colliders,
                po.office_min_x,
                po.office_max_x + CUT_T,
                po.office_max_z,
                po.office_max_z + CUT_T,
                CUT_H,
                WallKind::OuterCutawayTrim,
            );

            // Corridor overhead fluorescent light centered above the connecting hallway.
            let corr_mid_x = (SPINE_MAX_X + po.office_min_x) * 0.5;
            let corr_mid_z = (po.corr_min_z + po.corr_max_z) * 0.5;
            corridor_light_positions.push((Vec3::new(corr_mid_x, 2.95, corr_mid_z), 1.65));

            // Cubicles inside this host's private office.
            let mut cubicle_indices = Vec::with_capacity(po.cubicle_count);
            let mut remaining = po.cubicle_count;

            for r in 0..po.rows {
                let cols_in_row = remaining.min(po.cols);
                remaining = remaining.saturating_sub(cols_in_row);
                if cols_in_row == 0 {
                    break;
                }

                let row_z_back = po.cubicles_z_start + r as f32 * ROW_PITCH_Z;
                let cz = row_z_back + CUBICLE_BACK_OFFSET;
                let row_z_front = cz + CUBICLE_FRONT_OFFSET;
                let row_x_end = po.cubicles_x_start + cols_in_row as f32 * CUBICLE_W;

                // Continuous back divider wall along -Z for this row.
                add_divider(
                    &mut walls,
                    &mut colliders,
                    po.cubicles_x_start - DIV_T * 0.5,
                    row_x_end + DIV_T * 0.5,
                    row_z_back,
                    row_z_back + DIV_T,
                );

                // Shared vertical side dividers between/around cubicles in this row.
                for d in 0..=cols_in_row {
                    let dx = po.cubicles_x_start + d as f32 * CUBICLE_W;
                    add_divider(
                        &mut walls,
                        &mut colliders,
                        dx - DIV_T * 0.5,
                        dx + DIV_T * 0.5,
                        row_z_back + DIV_T,
                        row_z_front,
                    );
                }

                // Individual open-entrance cubicles along this row.
                for c in 0..cols_in_row {
                    let col_x0 = po.cubicles_x_start + c as f32 * CUBICLE_W;
                    let cx = col_x0 + CUBICLE_W * 0.5;
                    let left_inner_x = col_x0 + DIV_T * 0.5;
                    let right_inner_x = col_x0 + CUBICLE_W - DIV_T * 0.5;

                    // Short front doorway return wing on the -X corner ONLY.
                    // Leaves a ~2.07m wide unobstructed open entrance on +Z!
                    let return_end_x = left_inner_x + FRONT_RETURN_LEN;
                    add_divider(
                        &mut walls,
                        &mut colliders,
                        left_inner_x,
                        return_end_x,
                        row_z_front - DIV_T,
                        row_z_front,
                    );

                    let entrance_width = right_inner_x - return_end_x;
                    let entrance_x = (return_end_x + right_inner_x) * 0.5;
                    let entrance_z = row_z_front - DIV_T * 0.5;

                    let desk_pos = Vec3::new(cx, 0.0, cz - 0.65);
                    let chair_pos = Vec3::new(cx - 0.18, 0.0, cz + 0.15);
                    let crt_pos = Vec3::new(cx + 0.34, 0.76, cz - 0.72);
                    let inspect_stand_pos = Vec3::new(entrance_x, 0.0, row_z_front + 0.57);
                    let label_anchor = Vec3::new(cx, 2.15, cz - 0.35);

                    // Accurate desk + chair interior colliders so the open doorway and
                    // front-right floor inside the cubicle are genuinely walkable!
                    colliders.push(ColliderAabb::new(
                        cx - 1.15,
                        cx + 1.15,
                        cz - 1.12,
                        cz - 0.22,
                    ));
                    colliders.push(ColliderAabb::new(
                        cx - 0.46,
                        cx + 0.10,
                        cz - 0.12,
                        cz + 0.44,
                    ));

                    let slot_index = cubicles.len();
                    cubicles.push(CubicleSlot {
                        slot_index,
                        pod_index: pod_idx,
                        center: Vec3::new(cx, 0.0, cz),
                        desk_pos,
                        chair_pos,
                        crt_pos,
                        facing_yaw: std::f32::consts::PI,
                        inspect_stand_pos,
                        label_anchor,
                        entrance_center: Vec3::new(entrance_x, 0.0, entrance_z),
                        entrance_width,
                        entrance_dir: Vec2::new(0.0, 1.0),
                    });
                    cubicle_indices.push(slot_index);
                }

                // Overhead fluorescent tube centered above this row of the office.
                let row_mid_x = (po.cubicles_x_start + row_x_end) * 0.5;
                let tube_len = ((cols_in_row as f32) * 1.1).clamp(1.9, 3.2);
                pod_light_positions.push((Vec3::new(row_mid_x, 3.05, cz - 0.15), tube_len));
            }

            // Filing cabinets neatly tucked along each host office's North back wall behind cubicles
            // (strictly clear of the West-wall machine Kanban board gallery).
            if pod_idx == 0 {
                let office0_mid_x = (po.office_min_x + po.office_max_x) * 0.5;
                for &fx in &[
                    office0_mid_x - 3.25,
                    office0_mid_x - 3.90,
                    office0_mid_x + 3.25,
                    office0_mid_x + 3.90,
                ] {
                    if fx >= po.cubicles_x_start + 0.35 && fx <= po.office_max_x - 0.45 {
                        filing_cabinets.push(FilingCabinet {
                            pos: Vec3::new(fx, 0.0, po.office_min_z + 0.42),
                            yaw: 0.0,
                        });
                        colliders.push(ColliderAabb::new(
                            fx - 0.30,
                            fx + 0.30,
                            po.office_min_z + 0.05,
                            po.office_min_z + 0.80,
                        ));
                    }
                }
            } else {
                for &fx in &[po.cubicles_x_start + 0.45, po.office_max_x - 0.55] {
                    filing_cabinets.push(FilingCabinet {
                        pos: Vec3::new(fx, 0.0, po.office_min_z + 0.42),
                        yaw: 0.0,
                    });
                    colliders.push(ColliderAabb::new(
                        fx - 0.30,
                        fx + 0.30,
                        po.office_min_z + 0.05,
                        po.office_min_z + 0.80,
                    ));
                }
            }

            // Exclusive physical 4-column Wall Kanban Board mounted on this machine office's
            // interior West wall (`+X` normal) immediately beside its entrance doorway.
            let kanban_board = if !crate::ag_swarm::is_swarm_host_name(&po.spec.host_name) {
                let board_center_z = po.corr_min_z - 1.56;
                Some(WallKanbanBoard {
                    center: Vec3::new(po.office_min_x + 0.04, 1.44, board_center_z),
                    width: 2.36,
                    height: 1.24,
                    normal: Vec3::X,
                    stand_pos: Vec3::new(po.office_min_x + 1.05, 0.0, board_center_z),
                    label_anchor: Vec3::new(po.office_min_x + 0.08, 2.38, board_center_z),
                })
            } else {
                None
            };

            let corridor = HostCorridor {
                bounds: corr_bounds,
                spine_entry: Vec3::new(SPINE_MAX_X, 0.0, corr_mid_z),
                office_doorway: Vec3::new(po.office_min_x - WALL_T * 0.5, 0.0, corr_mid_z),
                width: CORRIDOR_W,
                doorway_wall_height: po.wall_height,
            };

            // Prominent institutional wall slogan banner centered on every host office's North wall.
            let room_w = po.office_max_x - po.office_min_x;
            let banner_mid_x = (po.office_min_x + po.office_max_x) * 0.5;
            let (banner_y, banner_hw, banner_hh) = if pod_idx == 0 {
                let hw = ((room_w - 0.90) * 0.5).clamp(1.60, 2.65);
                (2.15, hw, 0.56)
            } else {
                // Secondary host rooms have a 2.45m north back wall (clear above 1.38m dividers
                // & 1.36m filing cabinets, cleanly below the 2.45m wall trim cap).
                let hw = ((room_w - 1.20) * 0.5).clamp(1.60, 2.25);
                (1.94, hw, 0.44)
            };
            let banner = RoomBanner {
                center: Vec3::new(banner_mid_x, banner_y, po.office_min_z + 0.03),
                half_width: banner_hw,
                half_height: banner_hh,
            };

            host_pods.push(HostPod {
                host_name: po.spec.host_name,
                is_local: po.spec.is_local,
                connected: po.spec.connected,
                bounds: office_bounds,
                corridor,
                kanban_board,
                sign_pos: Vec3::new(corr_mid_x, 2.10, po.corr_min_z),
                banner,
                slogan: pod_slogans[pod_idx],
                cubicle_indices,
                accent_color,
            });
        }

        // Flagship banner anchor (kept in sync with host_pods[0].banner for legacy callers/tests).
        let banner_x = host_pods
            .first()
            .map(|p| p.banner.center.x)
            .unwrap_or(4.5);
        let banner_center = Vec3::new(banner_x, 2.15, min_z + 0.05);

        // Two filing cabinets beside the Break Room in the Spine Corridor.
        for &fz in &[4.55, 5.25] {
            filing_cabinets.push(FilingCabinet {
                pos: Vec3::new(-5.42, 0.0, fz),
                yaw: std::f32::consts::FRAC_PI_2,
            });
            colliders.push(ColliderAabb::new(-5.80, -5.05, fz - 0.30, fz + 0.30));
        }

        // Suspended overhead fluorescent ceiling lights prioritized so the shader's 16 local
        // light pools evenly illuminate all host offices, common rooms, corridors, and spine.
        let mut lights =
            Vec::with_capacity(pod_light_positions.len() + corridor_light_positions.len() + 6);
        for (pos, length) in pod_light_positions {
            lights.push(LightFixture {
                pos,
                length,
                along_z: false,
            });
        }
        // Main spine corridor light outside the Break Room doorway.
        lights.push(LightFixture {
            pos: Vec3::new(-4.50, 3.05, 1.8),
            length: 2.0,
            along_z: true,
        });
        // Break Room overhead tube.
        lights.push(LightFixture {
            pos: Vec3::new(-7.9, 2.95, 3.4),
            length: 1.8,
            along_z: true,
        });
        // Executive Corridor overhead light fixture bridging the two buildings.
        lights.push(LightFixture {
            pos: Vec3::new(-12.80, 2.95, CORRIDOR_CENTER_Z),
            length: 2.2,
            along_z: false,
        });
        // Separate CFO Executive Building overhead fixture.
        lights.push(LightFixture {
            pos: Vec3::new(-18.40, 2.95, CORRIDOR_CENTER_Z),
            length: 2.2,
            along_z: true,
        });
        // Northwest lobby overhead fluorescent tube illuminating the CFO corridor entrance.
        lights.push(LightFixture {
            pos: Vec3::new(-7.9, 3.05, min_z + 2.2),
            length: 1.8,
            along_z: true,
        });
        // Dedicated overhead fluorescent tubes down each host's connecting corridor.
        for (pos, length) in corridor_light_positions {
            lights.push(LightFixture {
                pos,
                length,
                along_z: false,
            });
        }
        // Additional spine corridor lights when many host offices extend the spine southward.
        let mut spine_lz = 9.5f32;
        while spine_lz < spine_max_z - 1.5 {
            lights.push(LightFixture {
                pos: Vec3::new(-4.50, 3.05, spine_lz),
                length: 2.0,
                along_z: true,
            });
            spine_lz += 7.5;
        }

        // Manager spawns in the open central spine corridor right outside the Break Room doorway.
        let spawn_pos = Vec3::new(-4.20, 0.0, 3.10);

        // Break Room coffee station & well-spaced standing spots (all clear of counters,
        // fridge, doorway, ajar door leaf, break table + chair meshes, and south wall).
        let coffee_maker_pos = Vec3::new(-9.55, 0.94, 3.58);
        let coffee_xz = Vec2::new(coffee_maker_pos.x, coffee_maker_pos.z);
        let table_xz = Vec2::new(-7.80, 5.35);
        let room_mid_xz = Vec2::new(-7.70, 3.30);
        let make_spot = |kind: BreakRoomSpotKind, x: f32, z: f32, look_at: Vec2| BreakRoomSpot {
            kind,
            stand_pos: Vec3::new(x, 0.0, z),
            facing_yaw: yaw_toward(Vec2::new(x, z), look_at),
        };
        let break_room_spots = vec![
            // Primary pour spot directly facing the coffee maker on the west counter.
            make_spot(BreakRoomSpotKind::CoffeeMaker, -8.55, 3.58, coffee_xz),
            // Two queue positions lined up neatly behind the pour spot, clear of doorway & door leaf.
            make_spot(BreakRoomSpotKind::CoffeeQueue, -7.65, 3.65, coffee_xz),
            make_spot(BreakRoomSpotKind::CoffeeQueue, -7.65, 2.75, coffee_xz),
            // Six lounge sipping spots (>= 0.90m pairwise spacing, outside chair footprint).
            make_spot(BreakRoomSpotKind::Lounge, -8.55, 2.05, room_mid_xz),
            make_spot(BreakRoomSpotKind::Lounge, -6.60, 1.85, room_mid_xz),
            make_spot(BreakRoomSpotKind::Lounge, -7.60, 1.80, room_mid_xz),
            make_spot(BreakRoomSpotKind::Lounge, -9.25, 5.45, table_xz),
            make_spot(BreakRoomSpotKind::Lounge, -7.80, 6.60, table_xz),
            make_spot(BreakRoomSpotKind::Lounge, -6.50, 6.50, table_xz),
        ];

        // Exterior void blockers outside the two buildings & connecting CFO corridor so neither
        // player movement nor A* pathfinding can cut across the open exterior gap.
        let void_blockers = vec![
            ColliderAabb::new(CFO_MAX_X, min_x, min_z, CORRIDOR_MIN_Z),
            ColliderAabb::new(CFO_MAX_X, min_x, CORRIDOR_MAX_Z, max_z),
            ColliderAabb::new(CFO_MIN_X - 0.20, CFO_MAX_X, min_z, CFO_MIN_Z),
            ColliderAabb::new(CFO_MIN_X - 0.20, CFO_MAX_X, CFO_MAX_Z, max_z),
        ];

        let world_min_x = min_x.min(cfo_bounds.min_x);
        let world_max_x = max_x.max(cfo_bounds.max_x);
        let world_min_z = min_z.min(cfo_bounds.min_z);
        let world_max_z = max_z.max(cfo_bounds.max_z);

        let nav_grid = NavGrid::build(
            world_min_x,
            world_max_x,
            world_min_z,
            world_max_z,
            &floor_zones,
            &colliders,
            &void_blockers,
            DEFAULT_NAV_RADIUS,
        );

        Self {
            min_x,
            max_x,
            min_z,
            max_z,
            spine_bounds,
            floor_zones,
            break_room_bounds,
            coffee_maker_pos,
            break_room_spots,
            cfo_corridor,
            cfo_office,
            host_pods,
            walls,
            cubicles,
            filing_cabinets,
            lights,
            colliders,
            void_blockers,
            banner_center,
            spawn_pos,
            signature,
            nav_grid,
        }
    }

    /// Tight outer XZ bounding box enclosing the Main Office Building, Executive Corridor,
    /// and separate CFO Executive Building.
    pub fn world_bounds(&self) -> ColliderAabb {
        ColliderAabb::new(
            self.min_x.min(self.cfo_office.bounds.min_x),
            self.max_x.max(self.cfo_office.bounds.max_x),
            self.min_z.min(self.cfo_office.bounds.min_z),
            self.max_z.max(self.cfo_office.bounds.max_z),
        )
    }

    /// Floor bounds of the Main Office Building housing the Break Room, Kanban Board, and worker pods.
    pub fn main_building_bounds(&self) -> ColliderAabb {
        ColliderAabb::new(self.min_x, self.max_x, self.min_z, self.max_z)
    }

    /// Primary Break Room standing spot directly in front of the coffee maker.
    pub fn coffee_maker_spot(&self) -> BreakRoomSpot {
        self.break_room_spots[0]
    }

    /// Look up the `HostPod` owning a given cubicle slot index.
    pub fn pod_for_cubicle(&self, slot_index: usize) -> Option<&HostPod> {
        let slot = self.cubicles.get(slot_index)?;
        self.host_pods.get(slot.pod_index)
    }

    /// Look up a `HostPod` by host name.
    pub fn pod_for_host(&self, host_name: &str) -> Option<&HostPod> {
        self.host_pods.iter().find(|p| p.host_name == host_name)
    }

    /// Look up the exclusive `WallKanbanBoard` belonging to `host_name`.
    pub fn kanban_board_for_host(&self, host_name: &str) -> Option<&WallKanbanBoard> {
        self.pod_for_host(host_name)?.kanban_board.as_ref()
    }

    /// Iterate over every machine/host office that has an exclusive `WallKanbanBoard`.
    pub fn kanban_boards(&self) -> impl Iterator<Item = (&HostPod, &WallKanbanBoard)> {
        self.host_pods
            .iter()
            .filter_map(|pod| pod.kanban_board.as_ref().map(|b| (pod, b)))
    }

    /// Return the primary machine's `WallKanbanBoard` (local machine first, else first machine).
    pub fn primary_kanban_board(&self) -> Option<(&HostPod, &WallKanbanBoard)> {
        self.kanban_boards()
            .find(|(pod, _)| pod.is_local)
            .or_else(|| self.kanban_boards().next())
    }

    /// Return the non-swarm machine name whose office or corridor contains floor point `p`.
    pub fn machine_host_at_point(&self, p: Vec2) -> Option<&str> {
        self.host_pods
            .iter()
            .find(|pod| {
                pod.kanban_board.is_some()
                    && (pod.bounds.contains_point(p) || pod.corridor.bounds.contains_point(p))
            })
            .map(|pod| pod.host_name.as_str())
    }

    /// Return `true` if any active `AgentSession` currently occupies `slot_index`.
    pub fn is_cubicle_occupied(&self, slot_index: usize, sessions: &[AgentSession]) -> bool {
        sessions.iter().any(|s| s.cubicle_slot == slot_index)
    }

    /// Return the first unoccupied `CubicleSlot` inside `host_name`'s pod, if any.
    pub fn first_free_cubicle_for_host(
        &self,
        host_name: &str,
        sessions: &[AgentSession],
    ) -> Option<&CubicleSlot> {
        let pod = self.pod_for_host(host_name)?;
        pod.cubicle_indices
            .iter()
            .copied()
            .find(|&slot_idx| !self.is_cubicle_occupied(slot_idx, sessions))
            .and_then(|slot_idx| self.cubicles.get(slot_idx))
    }

    /// Assign each `AgentSession`'s `cubicle_slot` so every agent sits inside its own host's pod.
    ///
    /// Preserves existing valid in-pod slot assignments when possible so workers don't jump desks
    /// when neighboring agents join or leave.
    pub fn assign_cubicle_slots(&self, sessions: &mut [AgentSession]) {
        let pod_by_host: HashMap<&str, &HostPod> = self
            .host_pods
            .iter()
            .map(|p| (p.host_name.as_str(), p))
            .collect();

        let mut used: HashSet<usize> = HashSet::with_capacity(sessions.len());
        let mut assigned = vec![false; sessions.len()];

        // Pass 1: keep any agent already seated in a valid, unclaimed cubicle inside its own host pod.
        for (i, s) in sessions.iter().enumerate() {
            if let Some(pod) = pod_by_host.get(s.host.as_str())
                && pod.cubicle_indices.contains(&s.cubicle_slot)
                && used.insert(s.cubicle_slot)
            {
                assigned[i] = true;
            }
        }

        // Pass 2: assign remaining agents to the lowest free cubicle in their own host pod.
        for (i, s) in sessions.iter_mut().enumerate() {
            if assigned[i] {
                continue;
            }
            if let Some(pod) = pod_by_host.get(s.host.as_str())
                && let Some(&free_slot) =
                    pod.cubicle_indices.iter().find(|slot| !used.contains(slot))
            {
                s.cubicle_slot = free_slot;
                used.insert(free_slot);
                assigned[i] = true;
            }
        }

        // Pass 3: fallback for any agent whose host had no pod or overflowed pod capacity.
        let mut next_overflow = self.cubicles.len();
        for (i, s) in sessions.iter_mut().enumerate() {
            if assigned[i] {
                continue;
            }
            if let Some(free_slot) = (0..self.cubicles.len()).find(|slot| !used.contains(slot)) {
                s.cubicle_slot = free_slot;
                used.insert(free_slot);
            } else {
                while !used.insert(next_overflow) {
                    next_overflow += 1;
                }
                s.cubicle_slot = next_overflow;
                next_overflow += 1;
            }
        }
    }

    /// Return `true` if `pos` lies inside at least one walkable room or corridor floor zone
    /// (i.e. not inside an empty void gap between offices/corridors).
    pub fn is_in_floor_zones(&self, pos: Vec2) -> bool {
        self.floor_zones
            .iter()
            .any(|z| z.bounds.contains_point(pos))
    }

    fn nearest_point_in_floor_zones(&self, pos: Vec2) -> Vec2 {
        let mut best = Vec2::new(self.spawn_pos.x, self.spawn_pos.z);
        let mut best_d2 = f32::INFINITY;
        for z in &self.floor_zones {
            let b = z.bounds;
            let clamped = Vec2::new(pos.x.clamp(b.min_x, b.max_x), pos.y.clamp(b.min_z, b.max_z));
            let d2 = (clamped - pos).length_squared();
            if d2 < best_d2 {
                best_d2 = d2;
                best = clamped;
            }
        }
        best
    }

    /// Return `true` if a circle of `radius` at `pos` fits inside a valid room or corridor floor
    /// (Main Hub, Executive Corridor, separate CFO Building, or any Host Corridor/Office) without
    /// intersecting any wall, furniture collider, or exterior void.
    pub fn is_point_walkable(&self, pos: Vec2, radius: f32) -> bool {
        let world = self.world_bounds();
        if pos.x < world.min_x + radius
            || pos.x > world.max_x - radius
            || pos.y < world.min_z + radius
            || pos.y > world.max_z - radius
        {
            return false;
        }
        if !self.is_in_floor_zones(pos) {
            return false;
        }
        !self.colliders.iter().any(|c| c.intersects_circle(pos, radius))
            && !self
                .void_blockers
                .iter()
                .any(|c| c.intersects_circle(pos, radius))
    }

    /// Return `true` if a circle of `radius` can move in a straight line from `a` to `b`
    /// without clipping any wall, desk, chair, exterior void, or floor boundary.
    pub fn has_clear_line_of_sight(&self, a: Vec2, b: Vec2, radius: f32) -> bool {
        if !self.is_in_floor_zones(a) || !self.is_in_floor_zones(b) {
            return false;
        }
        let world = self.world_bounds();
        if a.x < world.min_x + radius
            || a.x > world.max_x - radius
            || a.y < world.min_z + radius
            || a.y > world.max_z - radius
            || b.x < world.min_x + radius
            || b.x > world.max_x - radius
            || b.y < world.min_z + radius
            || b.y > world.max_z - radius
        {
            return false;
        }
        let r_sq = radius * radius;
        !self
            .colliders
            .iter()
            .chain(&self.void_blockers)
            .any(|c| segment_distance_sq_to_aabb(a, b, *c) < r_sq)
    }

    /// Compute a smooth, obstacle-avoiding waypoint path from `start` to `goal` using
    /// 8-directional grid A* with octile heuristic, no diagonal corner-cutting, nearest-walkable
    /// goal snapping when clicking inside an obstacle or void, and circle-swept LOS string-pulling.
    pub fn find_path(&self, start: Vec2, goal: Vec2, radius: f32) -> Vec<Vec2> {
        let world = self.world_bounds();
        let clamped_goal = Vec2::new(
            goal.x.clamp(world.min_x + radius, world.max_x - radius),
            goal.y.clamp(world.min_z + radius, world.max_z - radius),
        );

        // Fast path: straight line is completely clear and goal is walkable.
        if self.is_point_walkable(clamped_goal, radius)
            && self.has_clear_line_of_sight(start, clamped_goal, radius)
        {
            return if (clamped_goal - start).length_squared() > 0.0004 {
                vec![clamped_goal]
            } else {
                Vec::new()
            };
        }

        // Reuse the precomputed nav grid for the standard player radius; build on demand otherwise.
        let temp_grid;
        let grid = if (radius - self.nav_grid.radius).abs() < 0.015 {
            &self.nav_grid
        } else {
            temp_grid = NavGrid::build(
                world.min_x,
                world.max_x,
                world.min_z,
                world.max_z,
                &self.floor_zones,
                &self.colliders,
                &self.void_blockers,
                radius,
            );
            &temp_grid
        };

        let Some(start_cell) = grid.nearest_walkable_cell(start) else {
            return Vec::new();
        };
        let Some(goal_cell) = grid.nearest_walkable_cell(clamped_goal) else {
            return Vec::new();
        };

        let cell_path = grid.astar(start_cell, goal_cell);
        if cell_path.is_empty() {
            return Vec::new();
        }

        // Build raw world-space polyline beginning at `start`.
        let mut raw: Vec<Vec2> = Vec::with_capacity(cell_path.len() + 2);
        raw.push(start);
        for &(ix, iz) in &cell_path {
            let p = grid.cell_center(ix, iz);
            if (p - *raw.last().unwrap()).length_squared() > 0.0004 {
                raw.push(p);
            }
        }

        // If the exact clicked goal is walkable and reached cleanly from the last cell,
        // snap the final endpoint to the exact clicked position rather than cell center.
        if cell_path.last().copied() == Some(goal_cell)
            && self.is_point_walkable(clamped_goal, radius)
            && let Some(&last_cell_pt) = raw.last()
            && self.has_clear_line_of_sight(last_cell_pt, clamped_goal, radius)
            && (clamped_goal - last_cell_pt).length_squared() > 0.0004
        {
            if raw.len() > 1 {
                // Replace the final quantized cell center if penultimate also sees goal.
                let prev = raw[raw.len() - 2];
                if self.has_clear_line_of_sight(prev, clamped_goal, radius) {
                    *raw.last_mut().unwrap() = clamped_goal;
                } else {
                    raw.push(clamped_goal);
                }
            } else {
                raw.push(clamped_goal);
            }
        }

        if raw.len() <= 1 {
            return Vec::new();
        }

        // Greedy LOS string-pulling with slight safety margin so turns stay crisp and clean.
        let smooth_radius = radius + 0.01;
        let mut smoothed = Vec::new();
        let mut anchor_idx = 0usize;
        while anchor_idx + 1 < raw.len() {
            let anchor = raw[anchor_idx];
            let mut furthest = anchor_idx + 1;
            for j in (anchor_idx + 2..raw.len()).rev() {
                if self.has_clear_line_of_sight(anchor, raw[j], smooth_radius) {
                    furthest = j;
                    break;
                }
            }
            smoothed.push(raw[furthest]);
            anchor_idx = furthest;
        }

        smoothed
    }

    /// Resolve player XZ movement against floor zones, exterior voids, walls, and interior colliders.
    pub fn clamp_and_collide(&self, pos: Vec2, radius: f32) -> Vec2 {
        let world = self.world_bounds();
        let mut p = Vec2::new(
            pos.x.clamp(world.min_x + radius, world.max_x - radius),
            pos.y.clamp(world.min_z + radius, world.max_z - radius),
        );
        if !self.is_in_floor_zones(p) {
            p = self.nearest_point_in_floor_zones(p);
        }
        // Three relaxation passes prevent corner tunneling at corridor junctions.
        for _ in 0..3 {
            for c in self.colliders.iter().chain(&self.void_blockers) {
                p = c.resolve_circle(p, radius);
            }
            p.x = p.x.clamp(world.min_x + radius, world.max_x - radius);
            p.y = p.y.clamp(world.min_z + radius, world.max_z - radius);
        }
        if !self.is_in_floor_zones(p) {
            if let Some((ix, iz)) = self.nav_grid.nearest_walkable_cell(p) {
                p = self.nav_grid.cell_center(ix, iz);
            } else {
                p = Vec2::new(self.spawn_pos.x, self.spawn_pos.z);
            }
        }
        p
    }

    /// Look up the physical cubicle slot for a given slot index (falling back safely for overflow).
    pub fn cubicle_for_slot(&self, slot_index: usize) -> CubicleSlot {
        if slot_index < self.cubicles.len() {
            self.cubicles[slot_index]
        } else {
            let extra = (slot_index - self.cubicles.len()) as f32;
            let cx = (self.max_x - 4.2 + (extra % 2.0) * 2.6).min(self.max_x - 1.5);
            let cz = (self.max_z - 2.4 + (extra / 2.0).floor() * 2.2).min(self.max_z - 1.2);
            CubicleSlot {
                slot_index,
                pod_index: 0,
                center: Vec3::new(cx, 0.0, cz),
                desk_pos: Vec3::new(cx, 0.0, cz - 0.65),
                chair_pos: Vec3::new(cx - 0.18, 0.0, cz + 0.15),
                crt_pos: Vec3::new(cx + 0.34, 0.76, cz - 0.72),
                facing_yaw: std::f32::consts::PI,
                inspect_stand_pos: Vec3::new(cx + 0.29, 0.0, cz + 1.35),
                label_anchor: Vec3::new(cx, 2.15, cz - 0.35),
                entrance_center: Vec3::new(cx + 0.29, 0.0, cz + 0.80),
                entrance_width: 2.07,
                entrance_dir: Vec2::new(0.0, 1.0),
            }
        }
    }

    fn normalize_specs(hosts: &[HostPodSpec]) -> Vec<HostPodSpec> {
        if hosts.is_empty() {
            return vec![HostPodSpec {
                host_name: "local".to_string(),
                is_local: true,
                connected: true,
                agent_count: 2,
            }];
        }

        let mut merged: Vec<HostPodSpec> = Vec::with_capacity(hosts.len());
        for h in hosts {
            let name = if h.host_name.trim().is_empty() {
                "local".to_string()
            } else {
                h.host_name.trim().to_string()
            };
            if let Some(existing) = merged.iter_mut().find(|m| m.host_name == name) {
                existing.is_local |= h.is_local;
                existing.connected |= h.connected;
                existing.agent_count += h.agent_count;
            } else {
                merged.push(HostPodSpec {
                    host_name: name,
                    is_local: h.is_local,
                    connected: h.connected,
                    agent_count: h.agent_count,
                });
            }
        }

        // Local host(s) always placed first (hero pod), preserving relative order otherwise.
        let mut local: Vec<HostPodSpec> = Vec::new();
        let mut remote: Vec<HostPodSpec> = Vec::new();
        for spec in merged {
            if spec.is_local {
                local.push(spec);
            } else {
                remote.push(spec);
            }
        }
        local.extend(remote);
        local
    }

    fn hash_normalized_specs(specs: &[HostPodSpec]) -> u64 {
        // Deterministic 64-bit FNV-1a hash.
        let mut h: u64 = 0xcbf29ce484222325;
        let mix_byte = |h: &mut u64, b: u8| {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        };
        let mix_usize = |h: &mut u64, v: usize| {
            for b in (v as u64).to_le_bytes() {
                mix_byte(h, b);
            }
        };

        mix_usize(&mut h, specs.len());
        for s in specs {
            for b in s.host_name.as_bytes() {
                mix_byte(&mut h, *b);
            }
            mix_byte(&mut h, 0xff);
            mix_byte(&mut h, u8::from(s.is_local));
            mix_byte(&mut h, u8::from(s.connected));
            mix_usize(&mut h, Self::pod_cubicle_count(s.agent_count));
        }
        h
    }
}

const LOCAL_ACCENT_COLOR: [f32; 4] = [0.28, 0.74, 0.56, 1.0];
const REMOTE_ACCENT_PALETTE: [[f32; 4]; 5] = [
    [0.86, 0.64, 0.24, 1.0], // retro amber-gold
    [0.32, 0.64, 0.86, 1.0], // cool steel-cyan
    [0.82, 0.44, 0.36, 1.0], // dusty coral
    [0.64, 0.48, 0.78, 1.0], // muted violet
    [0.56, 0.72, 0.38, 1.0], // sage olive
];

fn pod_grid_dims(cubicle_count: usize) -> (usize, usize) {
    let count = cubicle_count.max(2);
    let cols = match count {
        0..=2 => 2,
        3 => 3,
        4 => 2,
        5..=9 => 3,
        _ => 4,
    };
    let rows = count.div_ceil(cols);
    (cols, rows)
}

/// Walkable middle-manager player state.
#[derive(Debug, Clone)]
pub struct PlayerState {
    pub pos: Vec3,
    pub yaw: f32,
    pub walk_cycle: f32,
    pub is_moving: bool,
    /// Ordered A* click-to-walk waypoints leading to `walk_target`.
    pub walk_path: VecDeque<Vec2>,
    /// Final click-to-walk destination (used for the glowing floor target reticle).
    pub walk_target: Option<Vec2>,
    pub speed: f32,
    pub radius: f32,
}

impl PlayerState {
    pub fn new(spawn: Vec3) -> Self {
        Self {
            pos: spawn,
            yaw: 1.20,
            walk_cycle: 0.0,
            is_moving: false,
            walk_path: VecDeque::new(),
            walk_target: None,
            speed: 4.1,
            radius: DEFAULT_NAV_RADIUS,
        }
    }

    /// Compute a smooth A* path from the player's current position to `goal` and start walking.
    /// Synchronizes `walk_target` to the final walkable destination so the floor reticle renders.
    pub fn set_walk_destination(&mut self, goal: Vec2, layout: &OfficeLayout) {
        let start = Vec2::new(self.pos.x, self.pos.z);
        let path = layout.find_path(start, goal, self.radius);
        self.walk_path = VecDeque::from(path);
        self.walk_target = self.walk_path.back().copied();
    }

    /// Update player movement from either WASD directional vector (world XZ) or click-to-walk path.
    pub fn update(&mut self, dt: f32, move_dir_xz: Vec2, layout: &OfficeLayout) {
        let cur = Vec2::new(self.pos.x, self.pos.z);
        let mut max_step = self.speed * dt;

        let dir = if move_dir_xz.length_squared() > 0.01 {
            // Manual WASD cancels active click-to-walk path & reticle.
            self.walk_path.clear();
            self.walk_target = None;
            move_dir_xz.normalize()
        } else if !self.walk_path.is_empty() {
            // Advance smoothly through intermediate waypoints; snap cleanly on final goal.
            while let Some(&wp) = self.walk_path.front() {
                let threshold = if self.walk_path.len() > 1 { 0.20 } else { 0.12 };
                if (wp - cur).length() <= threshold {
                    self.walk_path.pop_front();
                } else {
                    break;
                }
            }
            if let Some(&wp) = self.walk_path.front() {
                let delta = wp - cur;
                let dist = delta.length();
                if self.walk_path.len() == 1 {
                    max_step = max_step.min(dist);
                }
                if dist > 1e-5 {
                    delta / dist
                } else {
                    Vec2::ZERO
                }
            } else {
                self.walk_target = None;
                Vec2::ZERO
            }
        } else if let Some(target) = self.walk_target {
            // Backwards-compatible direct walk when a caller sets `walk_target` directly.
            let delta = target - cur;
            let dist = delta.length();
            if dist < 0.16 {
                self.walk_target = None;
                Vec2::ZERO
            } else {
                max_step = max_step.min(dist);
                delta / dist
            }
        } else {
            Vec2::ZERO
        };

        if dir.length_squared() > 0.001 && max_step > 0.0 {
            let next = cur + dir * max_step;
            let resolved = layout.clamp_and_collide(next, self.radius);
            let moved = (resolved - cur).length();

            self.pos.x = resolved.x;
            self.pos.z = resolved.y;

            // If click-to-walk gets blocked against a wall for a frame, clear if barely moving.
            if (self.walk_target.is_some() || !self.walk_path.is_empty())
                && moved < 0.001
                && dt > 0.001
            {
                self.walk_path.clear();
                self.walk_target = None;
            }

            let target_yaw = dir.x.atan2(dir.y);
            let diff = wrap_angle(target_yaw - self.yaw);
            self.yaw = wrap_angle(self.yaw + diff * (dt * 12.0).min(1.0));
            self.is_moving = moved > 0.0005;
            if self.is_moving {
                self.walk_cycle += dt * 9.5;
            }
        } else {
            self.is_moving = false;
            // Relax walk cycle smoothly back to neutral stance.
            self.walk_cycle *= (1.0 - dt * 6.0).max(0.0);
        }
    }
}

/// Exact squared distance between 2D segment `a..b` and axis-aligned box `c`.
fn segment_distance_sq_to_aabb(a: Vec2, b: Vec2, c: ColliderAabb) -> f32 {
    if segment_intersects_aabb(a, b, c) {
        return 0.0;
    }

    let point_to_aabb_sq = |p: Vec2| -> f32 {
        let cx = p.x.clamp(c.min_x, c.max_x);
        let cz = p.y.clamp(c.min_z, c.max_z);
        let dx = p.x - cx;
        let dz = p.y - cz;
        dx * dx + dz * dz
    };

    let mut min_sq = point_to_aabb_sq(a).min(point_to_aabb_sq(b));
    let corners = [
        Vec2::new(c.min_x, c.min_z),
        Vec2::new(c.max_x, c.min_z),
        Vec2::new(c.min_x, c.max_z),
        Vec2::new(c.max_x, c.max_z),
    ];
    for corner in corners {
        min_sq = min_sq.min(point_to_segment_dist_sq(corner, a, b));
    }
    min_sq
}

fn segment_intersects_aabb(a: Vec2, b: Vec2, c: ColliderAabb) -> bool {
    let d = b - a;
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;

    if d.x.abs() < 1e-8 {
        if a.x < c.min_x || a.x > c.max_x {
            return false;
        }
    } else {
        let inv = 1.0 / d.x;
        let mut t1 = (c.min_x - a.x) * inv;
        let mut t2 = (c.max_x - a.x) * inv;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
        }
        tmin = tmin.max(t1);
        tmax = tmax.min(t2);
        if tmin > tmax {
            return false;
        }
    }

    if d.y.abs() < 1e-8 {
        if a.y < c.min_z || a.y > c.max_z {
            return false;
        }
    } else {
        let inv = 1.0 / d.y;
        let mut t1 = (c.min_z - a.y) * inv;
        let mut t2 = (c.max_z - a.y) * inv;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
        }
        tmin = tmin.max(t1);
        tmax = tmax.min(t2);
        if tmin > tmax {
            return false;
        }
    }

    true
}

fn point_to_segment_dist_sq(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq < 1e-8 {
        return (p - a).length_squared();
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    let proj = a + ab * t;
    (p - proj).length_squared()
}

pub(crate) fn yaw_toward(from: Vec2, to: Vec2) -> f32 {
    let d = to - from;
    if d.length_squared() > 1e-8 {
        d.x.atan2(d.y)
    } else {
        0.0
    }
}

pub(crate) fn wrap_angle(mut a: f32) -> f32 {
    while a > std::f32::consts::PI {
        a -= std::f32::consts::TAU;
    }
    while a < -std::f32::consts::PI {
        a += std::f32::consts::TAU;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::HerdrAdapter;
    use crate::mock::MockHerdrAdapter;

    fn assert_layout_invariants(layout: &OfficeLayout, label: &str) {
        let player_radius = 0.36f32;

        // 1. Spawn position must not intersect any collider and must lie inside floor bounds.
        let spawn_xz = Vec2::new(layout.spawn_pos.x, layout.spawn_pos.z);
        let resolved_spawn = layout.clamp_and_collide(spawn_xz, player_radius);
        assert!(
            (resolved_spawn - spawn_xz).length() < 0.01,
            "[{label}] spawn_pos {spawn_xz:?} overlapped a collider (pushed to {resolved_spawn:?})"
        );

        // 2. Host pods must not overlap each other or the Break Room, and must fit inside floor bounds.
        for (i, pod) in layout.host_pods.iter().enumerate() {
            assert!(
                pod.cubicle_indices.len() >= 2,
                "[{label}] pod '{}' must have at least 2 cubicles",
                pod.host_name
            );
            assert!(
                !pod.bounds.overlaps(&layout.break_room_bounds),
                "[{label}] pod '{}' overlaps break room",
                pod.host_name
            );
            assert!(
                !pod.bounds.overlaps(&layout.cfo_office.bounds),
                "[{label}] pod '{}' overlaps CFO office",
                pod.host_name
            );
            assert!(
                pod.bounds.min_x >= layout.min_x && pod.bounds.max_x <= layout.max_x
                    && pod.bounds.min_z >= layout.min_z && pod.bounds.max_z <= layout.max_z,
                "[{label}] pod '{}' bounds {:?} exceed floor [{}, {}] x [{}, {}]",
                pod.host_name,
                pod.bounds,
                layout.min_x,
                layout.max_x,
                layout.min_z,
                layout.max_z
            );
            for other in layout.host_pods.iter().skip(i + 1) {
                assert!(
                    !pod.bounds.overlaps(&other.bounds),
                    "[{label}] pod '{}' overlaps pod '{}'",
                    pod.host_name,
                    other.host_name
                );
            }

            // Every host room must have a non-empty slogan and a wall banner fitted cleanly inside its North wall.
            assert!(
                !pod.slogan.trim().is_empty(),
                "[{label}] pod '{}' has an empty slogan",
                pod.host_name
            );
            let wall_h = pod.corridor.doorway_wall_height;
            assert!(
                pod.banner.center.x - pod.banner.half_width >= pod.bounds.min_x + 0.25
                    && pod.banner.center.x + pod.banner.half_width <= pod.bounds.max_x - 0.25,
                "[{label}] pod '{}' banner X [{}, {}] exceeds room north wall [{}, {}]",
                pod.host_name,
                pod.banner.center.x - pod.banner.half_width,
                pod.banner.center.x + pod.banner.half_width,
                pod.bounds.min_x,
                pod.bounds.max_x
            );
            assert!(
                pod.banner.center.y - pod.banner.half_height >= 1.44
                    && pod.banner.center.y + pod.banner.half_height <= wall_h - 0.05,
                "[{label}] pod '{}' banner Y [{}, {}] outside north wall safe band [1.44, {}]",
                pod.host_name,
                pod.banner.center.y - pod.banner.half_height,
                pod.banner.center.y + pod.banner.half_height,
                wall_h - 0.05
            );
        }
        if layout.host_pods.len() <= crate::dialogue::WALL_SLOGANS.len() {
            let unique_slogans: HashSet<&str> = layout.host_pods.iter().map(|p| p.slogan).collect();
            assert_eq!(
                unique_slogans.len(),
                layout.host_pods.len(),
                "[{label}] every host room must receive a unique wall slogan"
            );
        }

        // 3. Banner and every machine's exclusive Wall Kanban Board must fit cleanly inside their rooms.
        assert!(
            layout.banner_center.x - 2.65 >= layout.min_x
                && layout.banner_center.x + 2.65 <= layout.max_x,
            "[{label}] banner at {:?} exceeds back wall X [{}, {}]",
            layout.banner_center,
            layout.min_x,
            layout.max_x
        );
        for pod in &layout.host_pods {
            let is_swarm = crate::ag_swarm::is_swarm_host_name(&pod.host_name);
            if is_swarm {
                assert!(
                    pod.kanban_board.is_none(),
                    "[{label}] swarm pod '{}' must not have a machine kanban board",
                    pod.host_name
                );
                continue;
            }
            let kb = pod.kanban_board.unwrap_or_else(|| {
                panic!(
                    "[{label}] machine pod '{}' must have an exclusive kanban board",
                    pod.host_name
                )
            });
            let kb_min_z = kb.center.z - kb.width * 0.5;
            let kb_max_z = kb.center.z + kb.width * 0.5;
            assert!(
                kb_min_z >= pod.bounds.min_z + 0.25 && kb_max_z <= pod.corridor.bounds.min_z - 0.15,
                "[{label}] pod '{}' kanban board Z [{kb_min_z}, {kb_max_z}] exceeds office West wall [{}, {}]",
                pod.host_name,
                pod.bounds.min_z,
                pod.corridor.bounds.min_z
            );
            let kb_stand_xz = Vec2::new(kb.stand_pos.x, kb.stand_pos.z);
            assert!(
                pod.bounds.contains_point(kb_stand_xz),
                "[{label}] pod '{}' kanban stand_pos {kb_stand_xz:?} must be inside its own office {:?}",
                pod.host_name,
                pod.bounds
            );
            assert!(
                layout.is_point_walkable(kb_stand_xz, player_radius),
                "[{label}] pod '{}' kanban board stand_pos {kb_stand_xz:?} is not walkable",
                pod.host_name
            );
            let kb_resolved = layout.clamp_and_collide(kb_stand_xz, player_radius);
            assert!(
                (kb_resolved - kb_stand_xz).length() < 0.01,
                "[{label}] pod '{}' kanban board stand_pos {kb_stand_xz:?} overlapped a collider (pushed to {kb_resolved:?})",
                pod.host_name
            );
        }

        let wall_boxes: Vec<ColliderAabb> = layout
            .walls
            .iter()
            .filter(|w| w.kind != WallKind::OuterCutawayTrim)
            .map(WallRect::as_aabb)
            .collect();

        // 4. Every cubicle must have a clear open entrance (>= 1.1m wide) and unobstructed inspect point.
        for slot in &layout.cubicles {
            assert!(
                slot.entrance_width >= 1.1,
                "[{label}] cubicle #{} entrance width {:.2}m < 1.1m",
                slot.slot_index,
                slot.entrance_width
            );

            // inspect_stand_pos must be completely free of ALL colliders (walls + furniture).
            let stand_xz = Vec2::new(slot.inspect_stand_pos.x, slot.inspect_stand_pos.z);
            let resolved_stand = layout.clamp_and_collide(stand_xz, player_radius);
            assert!(
                (resolved_stand - stand_xz).length() < 0.01,
                "[{label}] cubicle #{} inspect_stand_pos {stand_xz:?} intersects collider (pushed to {resolved_stand:?})",
                slot.slot_index
            );

            // Swept entrance path from inspect_stand_pos -> entrance_center -> inside doorway
            // must have ZERO overlap with any wall collider!
            let dir = slot.entrance_dir.normalize();
            let perp = Vec2::new(-dir.y, dir.x);
            let entrance_xz = Vec2::new(slot.entrance_center.x, slot.entrance_center.z);
            let inside_xz = entrance_xz - dir * 0.28;

            for step in 0..=16 {
                let t = step as f32 / 16.0;
                let sample = stand_xz.lerp(inside_xz, t);
                for wb in &wall_boxes {
                    assert!(
                        !wb.intersects_circle(sample, player_radius),
                        "[{label}] cubicle #{} entrance path blocked at {sample:?} by wall {wb:?}",
                        slot.slot_index
                    );
                }
            }

            // Also verify at least 1.1m of continuous wall-free width across the entrance threshold.
            let half_clear = 0.55f32;
            for step in 0..=10 {
                let offset = -half_clear + (step as f32 / 10.0) * (half_clear * 2.0);
                let sample = entrance_xz + perp * offset;
                for wb in &wall_boxes {
                    assert!(
                        !wb.contains_point(sample),
                        "[{label}] cubicle #{} doorway threshold at {sample:?} blocked by wall {wb:?}",
                        slot.slot_index
                    );
                }
            }
        }

        // 5. Verify a continuous walkable path (BFS with player radius 0.36m) from spawn_pos
        //    to every cubicle's inspect_stand_pos AND entrance_center.
        let step = 0.125f32;
        let nx = (((layout.max_x - layout.min_x) / step).ceil() as usize).max(1);
        let nz = (((layout.max_z - layout.min_z) / step).ceil() as usize).max(1);
        let to_cell = |p: Vec2| -> (usize, usize) {
            let ix = ((p.x - layout.min_x) / step).round().clamp(0.0, (nx - 1) as f32) as usize;
            let iz = ((p.y - layout.min_z) / step).round().clamp(0.0, (nz - 1) as f32) as usize;
            (ix, iz)
        };
        let to_world = |ix: usize, iz: usize| -> Vec2 {
            Vec2::new(
                layout.min_x + ix as f32 * step,
                layout.min_z + iz as f32 * step,
            )
        };
        let mut walkable = vec![false; nx * nz];
        for iz in 0..nz {
            for ix in 0..nx {
                let p = to_world(ix, iz);
                let resolved = layout.clamp_and_collide(p, player_radius);
                walkable[iz * nx + ix] = (resolved - p).length() < 0.02;
            }
        }
        let start = to_cell(spawn_xz);
        assert!(walkable[start.1 * nx + start.0], "[{label}] spawn cell not walkable");
        let mut visited = vec![false; nx * nz];
        let mut queue = std::collections::VecDeque::new();
        visited[start.1 * nx + start.0] = true;
        queue.push_back(start);
        while let Some((cx, cz)) = queue.pop_front() {
            for (dx, dz) in [(-1isize, 0), (1, 0), (0, -1), (0, 1)] {
                let nxi = cx as isize + dx;
                let nzi = cz as isize + dz;
                if nxi >= 0 && nxi < nx as isize && nzi >= 0 && nzi < nz as isize {
                    let (ux, uz) = (nxi as usize, nzi as usize);
                    let idx = uz * nx + ux;
                    if walkable[idx] && !visited[idx] {
                        visited[idx] = true;
                        queue.push_back((ux, uz));
                    }
                }
            }
        }
        for slot in &layout.cubicles {
            let stand_cell = to_cell(Vec2::new(
                slot.inspect_stand_pos.x,
                slot.inspect_stand_pos.z,
            ));
            assert!(
                visited[stand_cell.1 * nx + stand_cell.0],
                "[{label}] cubicle #{} inspect_stand_pos {:?} is NOT reachable on foot from spawn_pos {:?}",
                slot.slot_index,
                slot.inspect_stand_pos,
                layout.spawn_pos
            );
            let entry_cell = to_cell(Vec2::new(slot.entrance_center.x, slot.entrance_center.z));
            assert!(
                visited[entry_cell.1 * nx + entry_cell.0],
                "[{label}] cubicle #{} entrance_center {:?} is NOT reachable on foot from spawn_pos {:?}",
                slot.slot_index,
                slot.entrance_center,
                layout.spawn_pos
            );
        }
    }

    #[test]
    fn default_layout_has_three_host_pods_and_valid_invariants() {
        let layout = OfficeLayout::build();
        assert_eq!(layout.host_pods.len(), 3);
        assert_eq!(layout.host_pods[0].host_name, "alkonost");
        assert!(layout.host_pods[0].is_local);
        assert_eq!(layout.host_pods[0].cubicle_indices.len(), 3);
        assert_eq!(layout.host_pods[1].host_name, "macbookpro");
        assert_eq!(layout.host_pods[1].cubicle_indices.len(), 2);
        assert_eq!(layout.host_pods[2].host_name, "matrix");
        assert_eq!(layout.host_pods[2].cubicle_indices.len(), 2);
        assert_eq!(layout.cubicles.len(), 7);
        assert_layout_invariants(&layout, "default-3-hosts");
    }

    #[test]
    fn every_cubicle_has_open_entrance_in_large_and_multi_host_layouts() {
        // Large pod with 6 agents + 2 remote pods
        let large_pod_specs = [
            HostPodSpec {
                host_name: "alkonost".into(),
                is_local: true,
                connected: true,
                agent_count: 6,
            },
            HostPodSpec {
                host_name: "macbookpro".into(),
                is_local: false,
                connected: true,
                agent_count: 2,
            },
            HostPodSpec {
                host_name: "matrix".into(),
                is_local: false,
                connected: true,
                agent_count: 4,
            },
        ];
        let large_layout = OfficeLayout::build_for_hosts(&large_pod_specs);
        assert_eq!(large_layout.cubicles.len(), 12);
        assert_layout_invariants(&large_layout, "large-6-2-4");

        // Many hosts triggering dynamic floor expansion in +X / +Z
        let many_hosts = [
            HostPodSpec { host_name: "alkonost".into(), is_local: true, connected: true, agent_count: 5 },
            HostPodSpec { host_name: "macbookpro".into(), is_local: false, connected: true, agent_count: 3 },
            HostPodSpec { host_name: "matrix".into(), is_local: false, connected: true, agent_count: 2 },
            HostPodSpec { host_name: "gpu-rig".into(), is_local: false, connected: true, agent_count: 6 },
            HostPodSpec { host_name: "staging".into(), is_local: false, connected: false, agent_count: 1 },
        ];
        let expanded = OfficeLayout::build_for_hosts(&many_hosts);
        assert_eq!(expanded.host_pods.len(), 5);
        assert_eq!(expanded.cubicles.len(), 5 + 3 + 2 + 6 + 2);
        assert!(expanded.max_z > 7.5, "expected expanded floor max_z > 7.5, got {}", expanded.max_z);
        assert_layout_invariants(&expanded, "expanded-5-hosts");
    }

    #[test]
    fn assign_cubicle_slots_places_agents_in_their_host_pods() {
        let mock = MockHerdrAdapter::new("unit-test");
        let hosts = mock.hosts();
        let layout = OfficeLayout::build_for_host_infos(&hosts);
        let mut sessions = mock.poll_sessions();

        // Scramble initial slots to verify assign_cubicle_slots fixes them cleanly.
        for s in &mut sessions {
            s.cubicle_slot = 99;
        }
        layout.assign_cubicle_slots(&mut sessions);

        let mut seen = HashSet::new();
        for s in &sessions {
            assert!(seen.insert(s.cubicle_slot), "duplicate cubicle slot {}", s.cubicle_slot);
            let pod = layout
                .pod_for_cubicle(s.cubicle_slot)
                .expect("cubicle should belong to a host pod");
            assert_eq!(
                pod.host_name, s.host,
                "agent {} ({}) assigned to wrong host pod '{}'",
                s.codename, s.host, pod.host_name
            );
        }

        // Calling a second time must be stable (no desk shuffling).
        let before: Vec<(String, usize)> =
            sessions.iter().map(|s| (s.id.clone(), s.cubicle_slot)).collect();
        layout.assign_cubicle_slots(&mut sessions);
        let after: Vec<(String, usize)> =
            sessions.iter().map(|s| (s.id.clone(), s.cubicle_slot)).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn layout_signature_tracks_host_and_pod_capacity_changes() {
        let base = vec![
            HostPodSpec { host_name: "alkonost".into(), is_local: true, connected: true, agent_count: 1 },
            HostPodSpec { host_name: "matrix".into(), is_local: false, connected: true, agent_count: 2 },
        ];
        let l1 = OfficeLayout::build_for_hosts(&base);
        assert_eq!(l1.layout_signature(), OfficeLayout::signature_for_hosts(&base));

        // 1 -> 2 agents still uses minimum 2 cubicles, so geometry signature stays unchanged.
        let mut same_cap = base.clone();
        same_cap[0].agent_count = 2;
        assert_eq!(l1.layout_signature(), OfficeLayout::signature_for_hosts(&same_cap));

        // 2 -> 3 agents grows alkonost pod to 3 cubicles, so signature must change.
        let mut bigger = base.clone();
        bigger[0].agent_count = 3;
        assert_ne!(l1.layout_signature(), OfficeLayout::signature_for_hosts(&bigger));

        // Adding a new host must change signature.
        let mut added = base.clone();
        added.push(HostPodSpec {
            host_name: "macbookpro".into(),
            is_local: false,
            connected: true,
            agent_count: 2,
        });
        assert_ne!(l1.layout_signature(), OfficeLayout::signature_for_hosts(&added));
    }

    #[test]
    fn player_respects_wall_collision() {
        let layout = OfficeLayout::build();
        let mut p = PlayerState::new(layout.spawn_pos);
        for _ in 0..200 {
            p.update(0.05, Vec2::new(-1.0, 0.0), &layout);
        }
        assert!(p.pos.x >= layout.min_x + p.radius);
    }

    fn simulate_walk_to(layout: &OfficeLayout, player: &mut PlayerState, goal: Vec2) -> Vec2 {
        player.set_walk_destination(goal, layout);
        let expected_end = player
            .walk_target
            .expect("pathfinder should produce a reachable walk_target");
        assert!(!player.walk_path.is_empty());

        for _ in 0..600 {
            player.update(1.0 / 60.0, Vec2::ZERO, layout);
            if player.walk_path.is_empty() && player.walk_target.is_none() {
                break;
            }
        }
        let final_pos = Vec2::new(player.pos.x, player.pos.z);
        assert!(
            (final_pos - expected_end).length() < 0.25,
            "player stopped at {final_pos:?} far from expected {expected_end:?} (remaining path: {:?})",
            player.walk_path
        );
        final_pos
    }

    #[test]
    fn astar_routes_into_break_room_through_doorway() {
        let layout = OfficeLayout::build();
        let start = Vec2::new(layout.spawn_pos.x, layout.spawn_pos.z);
        // Deep inside the Break Room, behind the right partition wall (requires going through doorway).
        let break_room_goal = Vec2::new(-7.6, 2.8);
        assert!(layout.is_point_walkable(break_room_goal, DEFAULT_NAV_RADIUS));

        let path = layout.find_path(start, break_room_goal, DEFAULT_NAV_RADIUS);
        assert!(!path.is_empty(), "expected path into break room");
        assert!(
            (*path.last().unwrap() - break_room_goal).length() < 0.05,
            "expected path to end at exact break room goal {break_room_goal:?}, got {:?}",
            path.last()
        );
        // Verify every smoothed segment has obstacle-free line of sight.
        let mut prev = start;
        for &wp in &path {
            assert!(
                layout.has_clear_line_of_sight(prev, wp, DEFAULT_NAV_RADIUS),
                "segment {prev:?} -> {wp:?} clipped an obstacle"
            );
            prev = wp;
        }

        // Also verify routing from front-right of break room partition (requires going around wall into doorway!).
        let mut player = PlayerState::new(Vec3::new(-4.2, 0.0, 6.0));
        let final_pos = simulate_walk_to(&layout, &mut player, Vec2::new(-8.2, 2.2));
        assert!(layout.break_room_bounds.contains_point(final_pos));
    }

    #[test]
    fn astar_routes_around_cubicle_pods_to_every_back_row_cubicle() {
        let specs = [
            HostPodSpec { host_name: "alkonost".into(), is_local: true, connected: true, agent_count: 6 },
            HostPodSpec { host_name: "macbookpro".into(), is_local: false, connected: true, agent_count: 2 },
            HostPodSpec { host_name: "matrix".into(), is_local: false, connected: true, agent_count: 2 },
        ];
        let layout = OfficeLayout::build_for_hosts(&specs);

        // Walk from spawn to EVERY cubicle's inspect_stand_pos (including back-row & far-right pods!).
        for slot in &layout.cubicles {
            let mut player = PlayerState::new(layout.spawn_pos);
            let goal = Vec2::new(slot.inspect_stand_pos.x, slot.inspect_stand_pos.z);
            let path = layout.find_path(
                Vec2::new(layout.spawn_pos.x, layout.spawn_pos.z),
                goal,
                player.radius,
            );
            assert!(
                !path.is_empty(),
                "empty path to cubicle #{} at {goal:?}",
                slot.slot_index
            );
            // String-pulling should keep waypoint counts compact (far fewer than raw grid cells).
            assert!(
                path.len() <= 10,
                "path to cubicle #{} was not smoothed ({} waypoints): {:?}",
                slot.slot_index,
                path.len(),
                path
            );
            let final_pos = simulate_walk_to(&layout, &mut player, goal);
            assert!(
                (final_pos - goal).length() < 0.25,
                "failed to reach cubicle #{} inspect_stand_pos {goal:?} (ended at {final_pos:?})",
                slot.slot_index
            );
        }
    }

    #[test]
    fn astar_snaps_obstacle_clicks_to_nearest_walkable_point_and_wasd_cancels() {
        let layout = OfficeLayout::build();
        let hero_slot = layout.cubicles[0];
        // Click directly on top of the desk collider inside cubicle #0!
        let desk_goal = Vec2::new(hero_slot.desk_pos.x, hero_slot.desk_pos.z);
        assert!(
            !layout.is_point_walkable(desk_goal, DEFAULT_NAV_RADIUS),
            "desk center should be non-walkable"
        );

        let mut player = PlayerState::new(layout.spawn_pos);
        let final_pos = simulate_walk_to(&layout, &mut player, desk_goal);
        assert!(
            layout.is_point_walkable(final_pos, player.radius),
            "snapped destination must be walkable"
        );
        assert!(
            (final_pos - desk_goal).length() < 2.2,
            "snapped point {final_pos:?} should be right beside clicked desk {desk_goal:?}"
        );

        // Verify manual WASD input immediately cancels active walk_path & walk_target.
        player.set_walk_destination(Vec2::new(7.0, 2.0), &layout);
        assert!(!player.walk_path.is_empty());
        assert!(player.walk_target.is_some());
        player.update(1.0 / 60.0, Vec2::new(1.0, 0.0), &layout);
        assert!(player.walk_path.is_empty());
        assert!(player.walk_target.is_none());
    }

    #[test]
    fn occupancy_and_first_free_cubicle_helpers_work_for_empty_partial_and_full_pods() {
        let specs = [
            HostPodSpec {
                host_name: "alkonost".into(),
                is_local: true,
                connected: true,
                agent_count: 1,
            },
            HostPodSpec {
                host_name: "macbookpro".into(),
                is_local: false,
                connected: true,
                agent_count: 0,
            },
            HostPodSpec {
                host_name: "matrix".into(),
                is_local: false,
                connected: true,
                agent_count: 2,
            },
        ];
        let layout = OfficeLayout::build_for_hosts(&specs);

        let mock = MockHerdrAdapter::new("occupancy-test");
        let mut sessions: Vec<AgentSession> = mock
            .poll_sessions()
            .into_iter()
            .filter(|s| s.host == "matrix" || s.id == "mock-t1")
            .collect();
        layout.assign_cubicle_slots(&mut sessions);

        // alkonost: 1 occupied, 1 free (pod has 2 cubicles).
        let alk_pod = layout.pod_for_host("alkonost").unwrap();
        assert!(layout.is_cubicle_occupied(alk_pod.cubicle_indices[0], &sessions));
        assert!(!layout.is_cubicle_occupied(alk_pod.cubicle_indices[1], &sessions));
        let alk_free = layout
            .first_free_cubicle_for_host("alkonost", &sessions)
            .expect("alkonost should have 1 free cubicle");
        assert_eq!(alk_free.slot_index, alk_pod.cubicle_indices[1]);

        // macbookpro: 0 agents -> first cubicle is free.
        let mbp_pod = layout.pod_for_host("macbookpro").unwrap();
        assert!(!layout.is_cubicle_occupied(mbp_pod.cubicle_indices[0], &sessions));
        let mbp_free = layout
            .first_free_cubicle_for_host("macbookpro", &sessions)
            .expect("macbookpro should have a free cubicle");
        assert_eq!(mbp_free.slot_index, mbp_pod.cubicle_indices[0]);

        // matrix: 2/2 occupied -> None free.
        let mtx_pod = layout.pod_for_host("matrix").unwrap();
        assert!(layout.is_cubicle_occupied(mtx_pod.cubicle_indices[0], &sessions));
        assert!(layout.is_cubicle_occupied(mtx_pod.cubicle_indices[1], &sessions));
        assert!(layout.first_free_cubicle_for_host("matrix", &sessions).is_none());

        // Unknown host -> None.
        assert!(layout.first_free_cubicle_for_host("nonexistent", &sessions).is_none());
    }

    #[test]
    fn kanban_board_stand_pos_is_walkable_non_colliding_and_reachable() {
        let layout = OfficeLayout::build();
        let boards: Vec<_> = layout.kanban_boards().collect();
        assert_eq!(
            boards.len(),
            3,
            "default 3-machine office must have 3 exclusive wall kanban boards"
        );

        for (pod, kb) in boards {
            let stand_xz = Vec2::new(kb.stand_pos.x, kb.stand_pos.z);

            // Must be strictly inside this machine's own private office.
            assert!(
                pod.bounds.contains_point(stand_xz),
                "kanban stand_pos {stand_xz:?} must lie inside {}'s office {:?}",
                pod.host_name,
                pod.bounds
            );

            // Must be walkable and completely collision-free with manager radius.
            assert!(
                layout.is_point_walkable(stand_xz, DEFAULT_NAV_RADIUS),
                "kanban stand_pos {stand_xz:?} for {} must be walkable",
                pod.host_name
            );
            let resolved = layout.clamp_and_collide(stand_xz, DEFAULT_NAV_RADIUS);
            assert!(
                (resolved - stand_xz).length() < 0.001,
                "kanban stand_pos {stand_xz:?} for {} collided (pushed to {resolved:?})",
                pod.host_name
            );

            // Must sit cleanly on the office West wall clear of filing cabinets and Break Room.
            assert!(
                !layout.break_room_bounds.contains_point(stand_xz),
                "kanban stand_pos must be outside Break Room"
            );
            for cab in &layout.filing_cabinets {
                let dist = Vec2::new(cab.pos.x, cab.pos.z).distance(stand_xz);
                assert!(
                    dist > 0.85,
                    "kanban stand_pos for {} is too close ({dist:.2}m) to filing cabinet at {:?}",
                    pod.host_name,
                    cab.pos
                );
            }

            // Manager must be able to A* path and walk cleanly from spawn_pos through this machine's
            // corridor into its private office directly to its Kanban board.
            let mut player = PlayerState::new(layout.spawn_pos);
            let final_pos = simulate_walk_to(&layout, &mut player, stand_xz);
            assert!(
                (final_pos - stand_xz).length() < 0.25,
                "manager stopped at {final_pos:?} instead of {}'s kanban stand_pos {stand_xz:?}",
                pod.host_name
            );
        }
    }

    #[test]
    fn cfo_office_is_disjoint_walkable_and_astar_reachable() {
        let layout = OfficeLayout::build();
        let cfo = layout.cfo_office;
        let corridor = layout.cfo_corridor;
        let main_bounds = layout.main_building_bounds();
        let stand_xz = Vec2::new(cfo.stand_pos.x, cfo.stand_pos.z);

        // CFO Building must be physically separate from the Main Office Building (strict gap between them).
        assert!(
            !cfo.bounds.overlaps(&main_bounds),
            "CFO building {:?} must be outside Main Building {:?}",
            cfo.bounds,
            main_bounds
        );
        assert!(
            cfo.bounds.max_x < main_bounds.min_x - 3.0,
            "expected a clear architectural separation (> 3m) between CFO building and Main Building"
        );
        assert!(!cfo.bounds.overlaps(&layout.break_room_bounds));
        for (_, kb) in layout.kanban_boards() {
            assert!(!cfo.bounds.contains_point(Vec2::new(
                kb.stand_pos.x,
                kb.stand_pos.z
            )));
        }
        assert!(cfo.bounds.contains_point(stand_xz));

        // Executive corridor must bridge Main Building and CFO Building cleanly.
        assert!((corridor.bounds.max_x - main_bounds.min_x).abs() < 1e-4);
        assert!((corridor.bounds.min_x - cfo.bounds.max_x).abs() < 1e-4);
        let corridor_mid = corridor.bounds.center();
        assert!(
            layout.is_point_walkable(corridor_mid, DEFAULT_NAV_RADIUS),
            "corridor midpoint {corridor_mid:?} must be walkable"
        );

        // Exterior void north & south of the corridor must NOT be walkable.
        assert!(
            !layout.is_point_walkable(
                Vec2::new(corridor_mid.x, corridor.bounds.min_z - 1.5),
                DEFAULT_NAV_RADIUS
            ),
            "exterior void north of corridor must not be walkable"
        );
        assert!(
            !layout.is_point_walkable(
                Vec2::new(corridor_mid.x, corridor.bounds.max_z + 1.5),
                DEFAULT_NAV_RADIUS
            ),
            "exterior void south of corridor must not be walkable"
        );

        // Briefing stand spot inside CFO Building must be walkable and collision-free.
        assert!(
            layout.is_point_walkable(stand_xz, DEFAULT_NAV_RADIUS),
            "CFO stand_pos {stand_xz:?} must be walkable"
        );
        let resolved = layout.clamp_and_collide(stand_xz, DEFAULT_NAV_RADIUS);
        assert!(
            (resolved - stand_xz).length() < 0.001,
            "CFO stand_pos {stand_xz:?} collided (pushed to {resolved:?})"
        );

        // Manager must A* path from spawn_pos THROUGH the corridor into the separate CFO Building.
        let start = Vec2::new(layout.spawn_pos.x, layout.spawn_pos.z);
        let path = layout.find_path(start, stand_xz, DEFAULT_NAV_RADIUS);
        assert!(!path.is_empty(), "expected A* path into CFO building");
        let mut prev = start;
        let mut crossed_corridor = false;
        for &wp in &path {
            assert!(
                layout.has_clear_line_of_sight(prev, wp, DEFAULT_NAV_RADIUS),
                "CFO path segment {prev:?} -> {wp:?} clipped an obstacle or exterior void"
            );
            for step in 0..=16 {
                let sample = prev.lerp(wp, step as f32 / 16.0);
                if corridor.bounds.contains_point(sample) {
                    crossed_corridor = true;
                }
            }
            prev = wp;
        }
        assert!(
            crossed_corridor,
            "path from Main Building to CFO Building must cross through cfo_corridor"
        );

        let mut player = PlayerState::new(layout.spawn_pos);
        let final_pos = simulate_walk_to(&layout, &mut player, stand_xz);
        assert!(
            (final_pos - stand_xz).length() < 0.25,
            "manager stopped at {final_pos:?} instead of CFO stand_pos {stand_xz:?}"
        );
    }

    #[test]
    fn every_host_has_separate_office_with_dedicated_corridor_and_void_separation() {
        let specs = [
            HostPodSpec {
                host_name: "alkonost".into(),
                is_local: true,
                connected: true,
                agent_count: 3,
            },
            HostPodSpec {
                host_name: "macbookpro".into(),
                is_local: false,
                connected: true,
                agent_count: 2,
            },
            HostPodSpec {
                host_name: "matrix".into(),
                is_local: false,
                connected: true,
                agent_count: 4,
            },
            HostPodSpec {
                host_name: "swarm:demo".into(),
                is_local: true,
                connected: true,
                agent_count: 3,
            },
        ];
        let layout = OfficeLayout::build_for_hosts(&specs);
        assert_eq!(layout.host_pods.len(), 4);
        assert_layout_invariants(&layout, "4-host-separate-offices");

        for (i, pod) in layout.host_pods.iter().enumerate() {
            // Corridor must have generous width and connect central spine directly to host office.
            assert!(
                pod.corridor.width >= 1.8,
                "corridor for '{}' too narrow: {:.2}m",
                pod.host_name,
                pod.corridor.width
            );
            assert!(
                (pod.corridor.bounds.min_x - layout.spine_bounds.max_x).abs() < 0.01,
                "corridor for '{}' must connect to spine_bounds.max_x",
                pod.host_name
            );
            assert!(
                (pod.corridor.bounds.max_x - pod.bounds.min_x).abs() < 0.01,
                "corridor for '{}' must connect to office bounds.min_x",
                pod.host_name
            );

            // Swept walk straight down the center of the corridor into the office must be 100% clear.
            let corr_start = Vec2::new(
                pod.corridor.spine_entry.x - 0.30,
                pod.corridor.spine_entry.z,
            );
            let corr_end = Vec2::new(
                pod.corridor.office_doorway.x + 0.65,
                pod.corridor.office_doorway.z,
            );
            assert!(
                layout.has_clear_line_of_sight(corr_start, corr_end, DEFAULT_NAV_RADIUS),
                "corridor for '{}' blocked between {corr_start:?} and {corr_end:?}",
                pod.host_name
            );

            // Every pair of host offices must be disjoint and have no direct floor LOS.
            for (offset, other) in layout.host_pods.iter().skip(i + 1).enumerate() {
                assert!(!pod.bounds.overlaps(&other.bounds));
                assert!(!pod.corridor.bounds.overlaps(&other.corridor.bounds));
                assert!(!pod.corridor.bounds.overlaps(&other.bounds));
                assert!(!other.corridor.bounds.overlaps(&pod.bounds));

                // Consecutive offices must be separated by an explicit empty dark void band.
                if offset == 0 {
                    let gap_z = (pod.bounds.max_z + other.bounds.min_z) * 0.5;
                    let gap_pt = Vec2::new(pod.bounds.center().x, gap_z);
                    assert!(
                        other.bounds.min_z - pod.bounds.max_z >= 2.0,
                        "expected >= 2.0m void gap between '{}' and '{}'",
                        pod.host_name,
                        other.host_name
                    );
                    assert!(
                        !layout.is_in_floor_zones(gap_pt),
                        "expected empty void at {gap_pt:?} between '{}' and '{}'",
                        pod.host_name,
                        other.host_name
                    );
                    assert!(
                        !layout.is_point_walkable(gap_pt, DEFAULT_NAV_RADIUS),
                        "void midpoint {gap_pt:?} between '{}' and '{}' must not be walkable",
                        pod.host_name,
                        other.host_name
                    );
                }

                // Direct straight-line LOS between cubicles in different host offices must be blocked.
                let a = layout.cubicles[pod.cubicle_indices[0]].inspect_stand_pos;
                let b = layout.cubicles[other.cubicle_indices[0]].inspect_stand_pos;
                let a_xz = Vec2::new(a.x, a.z);
                let b_xz = Vec2::new(b.x, b.z);
                assert!(
                    !layout.has_clear_line_of_sight(a_xz, b_xz, DEFAULT_NAV_RADIUS),
                    "different host offices '{}' and '{}' should not have direct floor LOS",
                    pod.host_name,
                    other.host_name
                );

                // A* path between the two offices MUST traverse the spine corridor!
                let path = layout.find_path(a_xz, b_xz, DEFAULT_NAV_RADIUS);
                assert!(!path.is_empty());
                let visits_spine = path.iter().any(|&p| layout.spine_bounds.contains_point(p));
                assert!(
                    visits_spine,
                    "path from '{}' to '{}' must route through central spine corridor, got {:?}",
                    pod.host_name,
                    other.host_name,
                    path
                );
            }
        }

        // Clicking inside the void gap between offices 0 and 1 must snap onto valid walkable floor.
        let void_click = Vec2::new(
            layout.host_pods[0].bounds.center().x,
            (layout.host_pods[0].bounds.max_z + layout.host_pods[1].bounds.min_z) * 0.5,
        );
        assert!(!layout.is_point_walkable(void_click, DEFAULT_NAV_RADIUS));
        let mut player = PlayerState::new(layout.spawn_pos);
        let landed = simulate_walk_to(&layout, &mut player, void_click);
        assert!(
            layout.is_point_walkable(landed, player.radius),
            "void click snapped to non-walkable point {landed:?}"
        );
    }
}
