use glam::{Mat4, Vec2, Vec3, Vec4};
use mid_core::OfficeLayout;
use mid_core::office::{CfoOffice, WallKanbanBoard, WallKind};

/// Default horizontal chase distance behind the player in meters.
const CHASE_DIST: f32 = 3.10;
/// Default chase eye vertical offset above `target` (`1.38 + 1.32 = 2.70m`, safely below
/// the `2.95m..3.05m` overhead fluorescent fixtures and suspension rods).
const CHASE_HEIGHT: f32 = 1.32;
/// Chase look-at pivot height above floor (upper chest / shoulder height).
const CHASE_PIVOT_Y: f32 = 1.38;
/// Sphere padding around walls for chase camera pullback.
/// Chosen strictly greater than the perspective near-plane corner radius (`0.18 * 1.30 = 0.234m`)
/// and strictly less than `player.radius` (`0.36m`) so the near plane never slices walls and
/// the player pivot never starts inside a padded wall box.
const CHASE_COLLISION_PAD: f32 = 0.26;
/// Perspective near clip plane in ChaseThirdPerson mode.
const CHASE_NEAR: f32 = 0.18;
/// Perspective far clip plane in ChaseThirdPerson mode.
const CHASE_FAR: f32 = 140.0;
/// Default isometric camera pullback distance from target (scales up automatically for large layouts).
const DEFAULT_ISO_DIST: f32 = 56.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    Isometric,
    ChaseThirdPerson,
}

impl CameraMode {
    pub fn label(self) -> &'static str {
        match self {
            CameraMode::Isometric => "ISO",
            CameraMode::ChaseThirdPerson => "CHASE",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            CameraMode::Isometric => CameraMode::ChaseThirdPerson,
            CameraMode::ChaseThirdPerson => CameraMode::Isometric,
        }
    }
}

/// Camera supporting primary isometric orthographic view + toggleable third-person chase camera
/// with dynamic layout framing and wall-collision pullback.
#[derive(Debug, Clone)]
pub struct OfficeCamera {
    pub mode: CameraMode,
    /// Smoothed focus target on the XZ floor (Isometric) or player shoulder pivot (Chase).
    pub target: Vec3,
    /// Orthographic vertical half-extent in world units (smaller = zoomed in).
    pub ortho_half_height: f32,
    /// Isometric azimuth angle in radians (default ~45 deg looking from +X, +Z).
    pub iso_azimuth: f32,
    /// Isometric elevation angle in radians.
    pub iso_elevation: f32,
    /// Chase camera yaw smoothly trailing behind the player.
    pub chase_yaw: f32,
    /// Dynamic isometric pullback distance scaled to enclose arbitrarily large dynamic offices.
    iso_dist: f32,
    /// Smoothed chase arm pullback fraction in `[0.02, 1.0]` (1.0 = unobstructed full distance).
    chase_arm_fraction: f32,
    /// Smoothed vertical fraction in `[0.02, 1.0]` (allows slight overhead clearance when backed
    /// against a full-height wall while respecting overhead lintels).
    chase_vert_fraction: f32,
    /// Previous mode observed in `update*`, used to snap cleanly on mode toggle without wall swoop.
    last_mode: CameraMode,
}

impl Default for OfficeCamera {
    fn default() -> Self {
        Self {
            mode: CameraMode::Isometric,
            target: Vec3::new(-0.3, 0.45, -0.3),
            ortho_half_height: 8.6,
            iso_azimuth: std::f32::consts::FRAC_PI_4,
            iso_elevation: 0.615, // ~35.26 deg classic true isometric!
            chase_yaw: 1.20,
            iso_dist: DEFAULT_ISO_DIST,
            chase_arm_fraction: 1.0,
            chase_vert_fraction: 1.0,
            last_mode: CameraMode::Isometric,
        }
    }
}

impl OfficeCamera {
    pub fn zoom_by(&mut self, scroll_delta: f32) {
        self.ortho_half_height = (self.ortho_half_height - scroll_delta * 0.8).clamp(4.5, 22.0);
    }

    /// Layout-aware camera update:
    /// - In `Isometric` mode, dynamically adapts pullback distance and tracking weights to fit
    ///   arbitrarily large dynamic multi-host offices without near/far plane clipping or letting
    ///   the player walk off-screen.
    /// - In `ChaseThirdPerson` mode, casts a collision ray from the player pivot to the desired
    ///   chase eye against all office walls, outer back bounds, and the break-room doorway lintel
    ///   so the camera pulls in instantly on obstruction and relaxes smoothly when clear.
    pub fn update_with_layout(
        &mut self,
        dt: f32,
        player_pos: Vec3,
        player_yaw: f32,
        layout: &OfficeLayout,
    ) {
        let mode_switched = self.last_mode != self.mode;
        self.last_mode = self.mode;

        let world = layout.world_bounds();
        let center_x = (world.min_x + world.max_x) * 0.5;
        let center_z = (world.min_z + world.max_z) * 0.5;
        let half_w = (world.max_x - world.min_x) * 0.5;
        let half_d = (world.max_z - world.min_z) * 0.5;

        // Guarantee eye stays well outside the entire two-building bounding sphere in ortho view.
        let office_radius = half_w.hypot(half_d);
        self.iso_dist = (office_radius * 1.6 + 34.0).max(DEFAULT_ISO_DIST);

        match self.mode {
            CameraMode::Isometric => {
                // Keep smaller layouts centered like a diorama; smoothly track closer to the
                // player across the two-building compound or as pods expand / zoom increases.
                let size_follow = ((half_w.max(half_d) - 9.0) / 10.0).clamp(0.0, 1.0);
                let zoom_follow = ((8.6 - self.ortho_half_height) / 4.0).clamp(0.0, 1.0) * 0.45;
                let follow = (0.50 + 0.44 * size_follow + zoom_follow).clamp(0.50, 0.94);

                let max_off_x = (half_w - 2.0).max(4.2);
                let max_off_z = (half_d - 2.0).max(3.2);
                let desired = Vec3::new(
                    center_x + ((player_pos.x - center_x) * follow).clamp(-max_off_x, max_off_x),
                    0.45,
                    center_z + ((player_pos.z - center_z) * follow).clamp(-max_off_z, max_off_z),
                );
                if mode_switched {
                    self.target = desired;
                } else {
                    let alpha = exp_alpha(5.0, dt);
                    self.target = self.target.lerp(desired, alpha);
                }
            }
            CameraMode::ChaseThirdPerson => {
                let desired_pivot = player_pos + Vec3::new(0.0, CHASE_PIVOT_Y, 0.0);
                if mode_switched {
                    self.target = desired_pivot;
                    self.chase_yaw = player_yaw;
                } else {
                    let alpha = exp_alpha(10.0, dt);
                    self.target = self.target.lerp(desired_pivot, alpha);
                    let diff = wrap_angle(player_yaw - self.chase_yaw);
                    self.chase_yaw = wrap_angle(self.chase_yaw + diff * exp_alpha(4.5, dt));
                }

                let (hit_arm, hit_vert) =
                    Self::chase_collision_fractions(self.target, self.chase_yaw, layout);

                if mode_switched {
                    self.chase_arm_fraction = hit_arm;
                    self.chase_vert_fraction = hit_vert;
                } else {
                    // Pull in immediately to prevent any single-frame wall penetration;
                    // relax smoothly back out once the obstruction clears.
                    let relax = exp_alpha(6.0, dt);
                    if hit_arm < self.chase_arm_fraction {
                        self.chase_arm_fraction = hit_arm;
                    } else {
                        self.chase_arm_fraction += (hit_arm - self.chase_arm_fraction) * relax;
                    }
                    if hit_vert < self.chase_vert_fraction {
                        self.chase_vert_fraction = hit_vert;
                    } else {
                        self.chase_vert_fraction += (hit_vert - self.chase_vert_fraction) * relax;
                    }
                }
            }
        }
    }

    /// Compute a collision-safe chase eye position along the segment `pivot -> desired_eye`
    /// clamped against `layout.walls`, outer back walls, and the break-room doorway header.
    #[allow(dead_code)]
    pub fn clamp_chase_eye(pivot: Vec3, desired_eye: Vec3, layout: &OfficeLayout) -> Vec3 {
        let delta = desired_eye - pivot;
        let t = raycast_layout_walls(pivot, delta, layout, CHASE_COLLISION_PAD);
        pivot + delta * t.clamp(0.02, 1.0)
    }

    fn chase_collision_fractions(pivot: Vec3, chase_yaw: f32, layout: &OfficeLayout) -> (f32, f32) {
        let back = Vec3::new(-chase_yaw.sin(), 0.0, -chase_yaw.cos());
        let arm = back * CHASE_DIST + Vec3::new(0.0, CHASE_HEIGHT, 0.0);
        let hit_t = raycast_layout_walls(pivot, arm, layout, CHASE_COLLISION_PAD).clamp(0.02, 1.0);

        // When pulled in very tightly against a full-height wall, allow gentle extra vertical lift
        // over the manager's head so we don't clip into the player's own head, while still
        // checking overhead obstacles (like the break-room doorway lintel).
        let desired_vert = hit_t.max(0.38);
        let horiz_pos = pivot + back * (CHASE_DIST * hit_t);
        let vert_delta = Vec3::new(0.0, CHASE_HEIGHT * desired_vert, 0.0);
        let vert_clear = raycast_layout_walls(horiz_pos, vert_delta, layout, CHASE_COLLISION_PAD);
        let safe_vert = (desired_vert * vert_clear).max(hit_t).min(1.0);
        (hit_t, safe_vert)
    }

    pub fn eye_position(&self) -> Vec3 {
        match self.mode {
            CameraMode::Isometric => {
                let dist = self.iso_dist;
                let horiz = dist * self.iso_elevation.cos();
                let y = dist * self.iso_elevation.sin();
                let x = horiz * self.iso_azimuth.cos();
                let z = horiz * self.iso_azimuth.sin();
                self.target + Vec3::new(x, y, z)
            }
            CameraMode::ChaseThirdPerson => {
                let back = Vec3::new(-self.chase_yaw.sin(), 0.0, -self.chase_yaw.cos());
                self.target
                    + back * (CHASE_DIST * self.chase_arm_fraction)
                    + Vec3::new(0.0, CHASE_HEIGHT * self.chase_vert_fraction, 0.0)
            }
        }
    }

    pub fn view_matrix(&self) -> Mat4 {
        glam::camera::rh::view::look_at_mat4(self.eye_position(), self.target, Vec3::Y)
    }

    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        let safe_aspect = aspect.max(0.2);
        match self.mode {
            CameraMode::Isometric => {
                let hh = self.ortho_half_height;
                let hw = hh * safe_aspect;
                let far = (self.iso_dist * 2.5 + 80.0).max(180.0);
                glam::camera::rh::proj::directx::orthographic(-hw, hw, -hh, hh, 1.0, far)
            }
            CameraMode::ChaseThirdPerson => glam::camera::rh::proj::directx::perspective(
                44.0_f32.to_radians(),
                safe_aspect,
                CHASE_NEAR,
                CHASE_FAR,
            ),
        }
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        self.proj_matrix(aspect) * self.view_matrix()
    }

    /// Screen-aligned XZ basis `(right_xz, forward_xz)` so WASD always matches visual screen directions.
    pub fn movement_basis_xz(&self) -> (Vec2, Vec2) {
        let fwd_xz = match self.mode {
            CameraMode::Isometric => {
                let eye = self.eye_position();
                let fwd_3d = self.target - eye;
                Vec2::new(fwd_3d.x, fwd_3d.z).normalize_or_zero()
            }
            CameraMode::ChaseThirdPerson => {
                // Derive directly from chase_yaw so basis never degenerates during tight wall pullback.
                Vec2::new(self.chase_yaw.sin(), self.chase_yaw.cos()).normalize_or_zero()
            }
        };
        // Right-handed Y-up: right = forward x up = (-fwd_z, fwd_x).
        let right_xz = Vec2::new(-fwd_xz.y, fwd_xz.x);
        (right_xz, fwd_xz)
    }

    /// Project a 3D world point into egui logical screen coordinates `(x, y)`.
    pub fn world_to_screen(&self, world: Vec3, width: f32, height: f32) -> Option<Vec2> {
        let vp = self.view_proj(width / height.max(1.0));
        let clip = vp * Vec4::new(world.x, world.y, world.z, 1.0);
        if clip.w <= 0.001 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        if ndc.z < 0.0 || ndc.z > 1.0 {
            return None;
        }
        let sx = (ndc.x * 0.5 + 0.5) * width;
        let sy = (1.0 - (ndc.y * 0.5 + 0.5)) * height;
        Some(Vec2::new(sx, sy))
    }

    /// Unproject a screen pixel `(sx, sy)` into a world-space ray `(origin, direction)`.
    pub fn screen_ray(&self, sx: f32, sy: f32, width: f32, height: f32) -> Option<(Vec3, Vec3)> {
        let vp = self.view_proj(width / height.max(1.0));
        let inv_vp = vp.inverse();
        let ndc_x = (sx / width.max(1.0)) * 2.0 - 1.0;
        let ndc_y = 1.0 - (sy / height.max(1.0)) * 2.0;

        let near_h = inv_vp * Vec4::new(ndc_x, ndc_y, 0.0, 1.0);
        let far_h = inv_vp * Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
        if near_h.w.abs() < 1e-6 || far_h.w.abs() < 1e-6 {
            return None;
        }
        let near = near_h.truncate() / near_h.w;
        let far = far_h.truncate() / far_h.w;
        let dir = far - near;
        if dir.length_squared() < 1e-8 {
            return None;
        }
        Some((near, dir))
    }

    /// Test whether a screen click ray intersects a 3D Wall Kanban Board bounding box,
    /// returning the hit ray parameter `t` for closest-hit disambiguation across multiple boards.
    pub fn ray_hit_kanban_board_dist(
        &self,
        sx: f32,
        sy: f32,
        width: f32,
        height: f32,
        board: &WallKanbanBoard,
    ) -> Option<f32> {
        let (origin, dir) = self.screen_ray(sx, sy, width, height)?;
        let pad = 0.14;
        let hw = board.width * 0.5 + pad;
        let hh = board.height * 0.5 + pad;
        let right = board.right_axis();
        let n = board.normal;
        let c = board.center;
        let corners = [
            c - right * hw - Vec3::Y * hh - n * 0.10,
            c + right * hw + Vec3::Y * hh + n * 0.18,
            c - right * hw + Vec3::Y * hh + n * 0.18,
            c + right * hw - Vec3::Y * hh - n * 0.10,
        ];
        let mut bmin = corners[0];
        let mut bmax = corners[0];
        for p in corners.iter().skip(1) {
            bmin = bmin.min(*p);
            bmax = bmax.max(*p);
        }
        segment_aabb_hit(origin, dir, bmin, bmax)
    }

    /// Test whether a screen click ray intersects the CFO NPC + executive desk volume.
    pub fn ray_hits_cfo_office(
        &self,
        sx: f32,
        sy: f32,
        width: f32,
        height: f32,
        cfo: &CfoOffice,
    ) -> bool {
        let Some((origin, dir)) = self.screen_ray(sx, sy, width, height) else {
            return false;
        };
        let bmin = Vec3::new(cfo.chair_pos.x - 0.55, 0.0, cfo.desk_pos.z - 1.05);
        let bmax = Vec3::new(cfo.desk_pos.x + 0.65, 1.85, cfo.desk_pos.z + 1.05);
        segment_aabb_hit(origin, dir, bmin, bmax).is_some()
    }

    /// Unproject a screen pixel `(sx, sy)` onto the `Y = 0` office floor plane (works in both Iso & Chase).
    pub fn screen_to_floor(&self, sx: f32, sy: f32, width: f32, height: f32) -> Option<Vec2> {
        let (near, dir) = self.screen_ray(sx, sy, width, height)?;
        if dir.y.abs() < 1e-5 {
            return None;
        }
        let t = -near.y / dir.y;
        if t < 0.0 {
            return None;
        }
        let hit = near + dir * t;
        Some(Vec2::new(hit.x, hit.z))
    }
}

/// Frame-rate-independent exponential smoothing factor in `[0, 1]`.
fn exp_alpha(rate: f32, dt: f32) -> f32 {
    if dt <= 0.0 {
        return 0.0;
    }
    (1.0 - (-rate * dt).exp()).clamp(0.0, 1.0)
}

/// Cast segment `origin + delta * t` (`t in [0, 1]`) against all structural walls in `layout`
/// (plus the break-room doorway header) padded by `pad`. Returns earliest `t` in `[0, 1]`.
fn raycast_layout_walls(origin: Vec3, delta: Vec3, layout: &OfficeLayout, pad: f32) -> f32 {
    let mut best_t = 1.0f32;

    for w in &layout.walls {
        if matches!(w.kind, WallKind::OuterCutawayTrim | WallKind::CorridorCutawayRail) {
            continue;
        }
        // Extend outer back walls up to ceiling height so chase camera never escapes behind them.
        let top_y = match w.kind {
            WallKind::OuterBack => 4.5,
            _ => w.height + pad,
        };
        let bmin = Vec3::new(w.min_x - pad, 0.0, w.min_z - pad);
        let bmax = Vec3::new(w.max_x + pad, top_y, w.max_z + pad);
        if let Some(t) = segment_aabb_hit(origin, delta, bmin, bmax)
            && t < best_t
        {
            best_t = t;
        }
    }

    // Break-room doorway lintel header (matches `mesh.rs` build_break_room).
    let lintel_min = Vec3::new(-5.97 - pad, 2.08 - pad, 2.28 - pad);
    let lintel_max = Vec3::new(-5.79 + pad, 2.40 + pad, 3.92 + pad);
    if let Some(t) = segment_aabb_hit(origin, delta, lintel_min, lintel_max)
        && t < best_t
    {
        best_t = t;
    }

    // Executive Corridor portals (Main Building West portal lintel + CFO Building East portal lintel & open door).
    let cb = layout.cfo_corridor.bounds;
    let main_portal_min = Vec3::new(cb.max_x - 0.21 - pad, 2.27 - pad, cb.min_z - pad);
    let main_portal_max = Vec3::new(cb.max_x + 0.02 + pad, 3.20 + pad, cb.max_z + pad);
    if let Some(t) = segment_aabb_hit(origin, delta, main_portal_min, main_portal_max)
        && t < best_t
    {
        best_t = t;
    }
    let cfo_b = layout.cfo_office.bounds;
    let cfo_lintel_min = Vec3::new(cfo_b.max_x - 0.02 - pad, 2.08 - pad, cb.min_z - pad);
    let cfo_lintel_max = Vec3::new(cfo_b.max_x + 0.20 + pad, 2.40 + pad, cb.max_z + pad);
    if let Some(t) = segment_aabb_hit(origin, delta, cfo_lintel_min, cfo_lintel_max)
        && t < best_t
    {
        best_t = t;
    }
    let cfo_door_min = Vec3::new(cfo_b.max_x - 0.88 - pad, 0.0, cb.min_z - 0.04 - pad);
    let cfo_door_max = Vec3::new(cfo_b.max_x + 0.02 + pad, 2.06 + pad, cb.min_z + 0.14 + pad);
    if let Some(t) = segment_aabb_hit(origin, delta, cfo_door_min, cfo_door_max)
        && t < best_t
    {
        best_t = t;
    }

    // Per-host office doorway lintels (matches `mesh.rs` build_host_corridor_and_doorway).
    for pod in &layout.host_pods {
        let cb = pod.corridor.bounds;
        let ob = pod.bounds;
        let lintel_min = Vec3::new(ob.min_x - 0.16 - pad, 2.08 - pad, cb.min_z - pad);
        let lintel_max = Vec3::new(
            ob.min_x + pad,
            pod.corridor.doorway_wall_height + 0.045 + pad,
            cb.max_z + pad,
        );
        if let Some(t) = segment_aabb_hit(origin, delta, lintel_min, lintel_max)
            && t < best_t
        {
            best_t = t;
        }
    }

    best_t
}

/// Slab intersection for 3D segment `P(t) = origin + delta * t`, `t in [0, 1]`, against `[bmin, bmax]`.
fn segment_aabb_hit(origin: Vec3, delta: Vec3, bmin: Vec3, bmax: Vec3) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;

    for axis in 0..3 {
        let o = origin[axis];
        let d = delta[axis];
        let lo = bmin[axis];
        let hi = bmax[axis];

        if d.abs() < 1e-7 {
            if o < lo || o > hi {
                return None;
            }
        } else {
            let inv_d = 1.0 / d;
            let mut t0 = (lo - o) * inv_d;
            let mut t1 = (hi - o) * inv_d;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmax < tmin {
                return None;
            }
        }
    }

    // Ignore grazing exit if origin started barely on the boundary moving strictly outward.
    if tmax <= 1e-4 {
        return None;
    }
    Some(tmin)
}

fn wrap_angle(mut a: f32) -> f32 {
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
    use mid_core::office::HostPodSpec;

    fn large_multi_host_layout() -> OfficeLayout {
        OfficeLayout::build_for_hosts(&[
            HostPodSpec {
                host_name: "alkonost".to_string(),
                is_local: true,
                connected: true,
                agent_count: 6,
            },
            HostPodSpec {
                host_name: "macbookpro".to_string(),
                is_local: false,
                connected: true,
                agent_count: 4,
            },
            HostPodSpec {
                host_name: "matrix".to_string(),
                is_local: false,
                connected: true,
                agent_count: 4,
            },
            HostPodSpec {
                host_name: "gpu-rig".to_string(),
                is_local: false,
                connected: true,
                agent_count: 4,
            },
            HostPodSpec {
                host_name: "build-farm".to_string(),
                is_local: false,
                connected: true,
                agent_count: 4,
            },
        ])
    }

    #[test]
    fn isometric_frustum_never_clips_large_dynamic_office_corners() {
        let layout = large_multi_host_layout();
        let mut cam = OfficeCamera {
            mode: CameraMode::Isometric,
            ..Default::default()
        };

        let world = layout.world_bounds();
        let test_positions = [
            layout.spawn_pos,
            layout.cfo_office.stand_pos,
            Vec3::new(layout.min_x + 1.0, 0.0, layout.min_z + 1.0),
            Vec3::new(layout.max_x - 1.0, 0.0, layout.max_z - 1.0),
            Vec3::new(layout.max_x - 1.0, 0.0, layout.min_z + 1.0),
            Vec3::new(layout.min_x + 1.0, 0.0, layout.max_z - 1.0),
        ];

        for pos in test_positions {
            for _ in 0..30 {
                cam.update_with_layout(0.05, pos, 0.0, &layout);
            }
            let vp = cam.view_proj(16.0 / 9.0);
            for &x in &[world.min_x - 0.2, world.max_x + 0.2] {
                for &y in &[-0.35f32, 3.85] {
                    for &z in &[world.min_z - 0.2, world.max_z + 0.2] {
                        let clip = vp * Vec4::new(x, y, z, 1.0);
                        let ndc_z = clip.z / clip.w;
                        assert!(
                            ndc_z > 0.01 && ndc_z < 0.99,
                            "corner ({x}, {y}, {z}) clipped at player {pos:?}: ndc_z={ndc_z}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn isometric_tracks_player_into_far_dynamic_pods() {
        let layout = large_multi_host_layout();
        let mut cam = OfficeCamera::default();
        let far_pos = Vec3::new(layout.max_x - 1.2, 0.0, layout.max_z - 1.2);
        for _ in 0..60 {
            cam.update_with_layout(0.05, far_pos, 0.0, &layout);
        }
        // Target must follow well past the old hardcoded (4.2, 3.2) clamp.
        assert!(
            cam.target.x > 6.0 && cam.target.z > 6.0,
            "isometric target failed to track into far pod: {:?}",
            cam.target
        );
        // Far player must project strictly inside the 1440x810 viewport.
        let screen = cam
            .world_to_screen(far_pos + Vec3::Y, 1440.0, 810.0)
            .expect("far player should be inside frustum");
        assert!(
            screen.x > 60.0 && screen.x < 1380.0 && screen.y > 40.0 && screen.y < 770.0,
            "far player projected outside viewport: {screen:?}"
        );
    }

    #[test]
    fn chase_camera_pulls_back_before_outer_and_break_room_walls() {
        let layout = OfficeLayout::build();
        let mut cam = OfficeCamera {
            mode: CameraMode::ChaseThirdPerson,
            ..Default::default()
        };

        // 1. Player backed close to North outer wall (min_z = -7.5) inside flagship Office 0,
        //    facing +Z (camera looks toward -Z wall).
        let north_player = Vec3::new(
            layout.host_pods[0].bounds.center().x,
            0.0,
            layout.min_z + 0.55,
        );
        cam.update_with_layout(0.016, north_player, 0.0, &layout);
        let eye = cam.eye_position();
        assert!(
            eye.z >= layout.min_z + CHASE_COLLISION_PAD - 0.02,
            "chase eye penetrated north back wall: eye={eye:?}, min_z={}",
            layout.min_z
        );

        // 2. Player backed close to West outer wall (min_x = -10.0), facing +X (yaw = PI/2, camera looks toward -X).
        let west_player = Vec3::new(layout.min_x + 0.55, 0.0, 4.0);
        cam.mode = CameraMode::Isometric;
        cam.update_with_layout(0.016, west_player, std::f32::consts::FRAC_PI_2, &layout);
        cam.mode = CameraMode::ChaseThirdPerson;
        cam.update_with_layout(0.016, west_player, std::f32::consts::FRAC_PI_2, &layout);
        let eye_west = cam.eye_position();
        assert!(
            eye_west.x >= layout.min_x + CHASE_COLLISION_PAD - 0.02,
            "chase eye penetrated west back wall: eye={eye_west:?}, min_x={}",
            layout.min_x
        );

        // 3. Player in open corridor: chase eye stays below 2.95m ceiling fluorescent tubes.
        let open_player = layout.spawn_pos;
        for _ in 0..80 {
            cam.update_with_layout(0.05, open_player, 0.0, &layout);
        }
        let eye_open = cam.eye_position();
        assert!(
            eye_open.y < 2.85,
            "chase eye too high and risks clipping ceiling fixtures: y={}",
            eye_open.y
        );

        // 4. Movement basis remains unit-length and orthogonal even under tight wall pullback.
        cam.update_with_layout(0.016, north_player, 0.0, &layout);
        let (right, fwd) = cam.movement_basis_xz();
        assert!((right.length() - 1.0).abs() < 1e-4);
        assert!((fwd.length() - 1.0).abs() < 1e-4);
        assert!(right.dot(fwd).abs() < 1e-4);
    }

    #[test]
    fn chase_camera_pulls_in_for_break_room_partition_and_lintel() {
        let layout = OfficeLayout::build();
        let mut cam = OfficeCamera {
            mode: CameraMode::ChaseThirdPerson,
            ..Default::default()
        };

        // Stand just east of break room partition (x = -5.80) at z = 1.2, facing +X (camera behind at -X).
        let player_pos = Vec3::new(-5.25, 0.0, 1.2);
        cam.update_with_layout(0.016, player_pos, std::f32::consts::FRAC_PI_2, &layout);
        let eye = cam.eye_position();
        assert!(
            eye.x >= -5.80 + CHASE_COLLISION_PAD - 0.02,
            "chase eye clipped through break room partition wall: eye={eye:?}"
        );

        // Direct clamp_chase_eye helper test through the break room doorway lintel (x = -5.97..-5.79, y = 2.08..2.35).
        // 1. Angled ray from below stops at the bottom face of the padded lintel (y <= 2.08 - pad).
        let pivot = Vec3::new(-5.20, 1.38, 3.10);
        let desired_through_lintel = Vec3::new(-6.60, 2.30, 3.10);
        let clamped = OfficeCamera::clamp_chase_eye(pivot, desired_through_lintel, &layout);
        assert!(
            clamped.y <= 2.08 - CHASE_COLLISION_PAD + 0.01
                || clamped.x >= -5.79 + CHASE_COLLISION_PAD - 0.01,
            "clamp_chase_eye penetrated doorway lintel: clamped={clamped:?}"
        );
        // 2. Horizontal ray at lintel height stops before the front face (x >= -5.79 + pad).
        let clamped_horiz = OfficeCamera::clamp_chase_eye(
            Vec3::new(-5.20, 2.20, 3.10),
            Vec3::new(-6.60, 2.20, 3.10),
            &layout,
        );
        assert!(
            clamped_horiz.x >= -5.79 + CHASE_COLLISION_PAD - 0.01,
            "clamp_chase_eye failed to stop before doorway lintel front face: clamped={clamped_horiz:?}"
        );
    }

    #[test]
    fn chase_camera_pulls_in_for_host_corridor_wall_and_office_doorway_lintel() {
        let layout = OfficeLayout::build();
        let pod = &layout.host_pods[1]; // macbookpro office
        let cb = pod.corridor.bounds;
        let ob = pod.bounds;

        // Standing inside macbookpro's corridor close to its tall North corridor wall, facing +Z.
        let mut cam = OfficeCamera {
            mode: CameraMode::ChaseThirdPerson,
            ..Default::default()
        };
        let corr_player = Vec3::new(cb.center().x, 0.0, cb.min_z + 0.55);
        cam.update_with_layout(0.016, corr_player, 0.0, &layout);
        let eye = cam.eye_position();
        assert!(
            eye.z >= cb.min_z + CHASE_COLLISION_PAD - 0.02,
            "chase eye penetrated host corridor north wall: eye={eye:?}, min_z={}",
            cb.min_z
        );

        // Horizontal ray at lintel height across macbookpro's office doorway stops before lintel face.
        let door_z = cb.center().y;
        let clamped = OfficeCamera::clamp_chase_eye(
            Vec3::new(ob.min_x + 0.80, 2.20, door_z),
            Vec3::new(ob.min_x - 1.00, 2.20, door_z),
            &layout,
        );
        assert!(
            clamped.x >= ob.min_x + CHASE_COLLISION_PAD - 0.01,
            "clamp_chase_eye failed to stop before host office doorway lintel: clamped={clamped:?}"
        );
    }

    #[test]
    fn chase_camera_stays_safe_inside_cfo_corridor_and_separate_building() {
        let layout = OfficeLayout::build();
        let mut cam = OfficeCamera {
            mode: CameraMode::ChaseThirdPerson,
            ..Default::default()
        };

        // Player standing at CFO briefing spot facing -X (toward the CFO desk; camera trails behind in +X).
        let stand = layout.cfo_office.stand_pos;
        cam.update_with_layout(0.016, stand, -std::f32::consts::FRAC_PI_2, &layout);
        let eye_brief = cam.eye_position();
        assert!(
            eye_brief.y < 2.85 && eye_brief.x >= layout.cfo_office.bounds.min_x + CHASE_COLLISION_PAD,
            "chase eye unsafe inside CFO building: {eye_brief:?}"
        );

        // Player backed close to the CFO Building's West Outer Wall facing +X (camera trails toward -X).
        let cfo_west_player = Vec3::new(layout.cfo_office.bounds.min_x + 0.55, 0.0, stand.z);
        cam.mode = CameraMode::Isometric;
        cam.update_with_layout(0.016, cfo_west_player, std::f32::consts::FRAC_PI_2, &layout);
        cam.mode = CameraMode::ChaseThirdPerson;
        cam.update_with_layout(0.016, cfo_west_player, std::f32::consts::FRAC_PI_2, &layout);
        let eye_west = cam.eye_position();
        assert!(
            eye_west.x >= layout.cfo_office.bounds.min_x + CHASE_COLLISION_PAD - 0.02,
            "chase eye penetrated CFO building west back wall: eye={eye_west:?}, min_x={}",
            layout.cfo_office.bounds.min_x
        );

        // Player crossing mid-corridor facing -X toward the CFO Building.
        let corr_mid = layout.cfo_corridor.bounds.center();
        let corr_player = Vec3::new(corr_mid.x, 0.0, corr_mid.y);
        cam.mode = CameraMode::Isometric;
        cam.update_with_layout(0.016, corr_player, -std::f32::consts::FRAC_PI_2, &layout);
        cam.mode = CameraMode::ChaseThirdPerson;
        cam.update_with_layout(0.016, corr_player, -std::f32::consts::FRAC_PI_2, &layout);
        let eye_corr = cam.eye_position();
        assert!(
            eye_corr.z >= layout.cfo_corridor.bounds.min_z + CHASE_COLLISION_PAD - 0.05
                && eye_corr.y < 2.85,
            "chase eye clipped corridor north glass wall or ceiling: {eye_corr:?}"
        );
    }

    #[test]
    fn shader_wgsl_validates_cleanly() {
        if let Ok((device, _queue)) = crate::renderer::create_headless_device() {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("test_office_shader"),
                source: wgpu::ShaderSource::Wgsl(
                    include_str!("renderer/shader.wgsl").into(),
                ),
            });
            // Verify the 16-light Uniforms buffer layout (352 bytes) is accepted by wgpu/naga.
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("test_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: std::num::NonZeroU64::new(352),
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
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("test_pl"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            let _pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("test_pipe"),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(crate::renderer::mesh::Vertex3D::LAYOUT)],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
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
        }
    }
}
