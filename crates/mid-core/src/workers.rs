use crate::dialogue;
use crate::model::{AgentSession, AgentState};
use crate::office::{BreakRoomSpotKind, CubicleSlot, OfficeLayout, wrap_angle};
use glam::{Vec2, Vec3};
use std::collections::{HashMap, HashSet, VecDeque};

/// Current behavioral phase of an AI worker's break-room coffee routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerBreakPhase {
    /// Seated normally at their assigned cubicle desk.
    AtDesk,
    /// Walking from their cubicle toward the Break Room coffee station (or queue).
    WalkingToBreakRoom,
    /// Standing in the Break Room coffee queue waiting for the coffee maker to free up.
    WaitingForCoffee,
    /// Standing at the coffee maker pouring a fresh mug.
    BrewingCoffee,
    /// Stepping to a Break Room lounge spot and sipping their coffee.
    DrinkingCoffee,
    /// Walking back to their assigned cubicle (with coffee, or hurrying back for new work).
    WalkingToDesk,
}

impl WorkerBreakPhase {
    pub const fn is_seated(self) -> bool {
        matches!(self, Self::AtDesk)
    }

    pub const fn is_in_break_room(self) -> bool {
        matches!(
            self,
            Self::WaitingForCoffee | Self::BrewingCoffee | Self::DrinkingCoffee
        )
    }

    pub const fn is_away_from_desk(self) -> bool {
        !self.is_seated()
    }

    /// Optional world-space nameplate badge override while away on a break.
    pub const fn badge_text(self) -> Option<&'static str> {
        match self {
            Self::AtDesk => None,
            Self::WalkingToBreakRoom => Some("[COFFEE RUN]"),
            Self::WaitingForCoffee => Some("[COFFEE QUEUE]"),
            Self::BrewingCoffee => Some("[BREWING...]"),
            Self::DrinkingCoffee => Some("[COFFEE BREAK]"),
            Self::WalkingToDesk => Some("[RETURNING]"),
        }
    }

    /// Short uppercase label for HUD panels and inspection headers.
    pub const fn label_short(self) -> Option<&'static str> {
        match self {
            Self::AtDesk => None,
            Self::WalkingToBreakRoom => Some("COFFEE RUN"),
            Self::WaitingForCoffee => Some("IN QUEUE"),
            Self::BrewingCoffee => Some("BREWING"),
            Self::DrinkingCoffee => Some("COFFEE BREAK"),
            Self::WalkingToDesk => Some("RETURNING"),
        }
    }
}

/// One-shot transition events emitted by `WorkerBreakSim::update` for speech bubbles / audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerSimEventKind {
    HeadingForCoffee,
    StartedBrewing,
    GotCoffee,
    InterruptedToWork,
    ReturnedToDesk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSimEvent {
    pub agent_id: String,
    pub kind: WorkerSimEventKind,
    pub line: &'static str,
}

/// Read-only visual and spatial state of a single worker tracked by `WorkerBreakSim`.
#[derive(Debug, Clone)]
pub struct WorkerMotionState {
    pub agent_id: String,
    pub pos: Vec3,
    /// Facing yaw in radians (`0 = +Z`, `PI = -Z`, `-PI/2 = -X`), matching `PlayerState`.
    pub yaw: f32,
    pub walk_cycle: f32,
    pub is_moving: bool,
    pub phase: WorkerBreakPhase,
    /// Normalized `0.0..=1.0` progress during `BrewingCoffee` and stationary `DrinkingCoffee`.
    pub phase_progress: f32,
    /// True while carrying a poured coffee mug in hand (sipping & walking back).
    pub holding_coffee: bool,
    /// True for a while after returning to desk with a mug so a steaming cup rests on the desk.
    pub has_desk_coffee: bool,
    /// Remaining seconds for the coffee mug on the worker's desk.
    pub desk_coffee_remaining: f32,
    /// True when the worker's break was interrupted by `Working`/`Blocked` and they are hustling back.
    pub hurrying_back: bool,
    /// World-space anchor for the floating nameplate & speech bubble.
    pub label_anchor: Vec3,
}

/// Tunable timings and movement speeds for idle worker break-room coffee routines.
#[derive(Debug, Clone, Copy)]
pub struct BreakSimConfig {
    /// Minimum idle duration (seconds) before a worker's first coffee break.
    pub initial_idle_min_secs: f32,
    /// Per-worker deterministic stagger spread (seconds) added onto `initial_idle_min_secs`.
    pub initial_idle_stagger_secs: f32,
    /// Minimum idle duration (seconds) after returning from a break before the next coffee run.
    pub repeat_idle_min_secs: f32,
    /// Per-worker stagger spread (seconds) added onto `repeat_idle_min_secs`.
    pub repeat_idle_stagger_secs: f32,
    /// Time spent pouring coffee at the Break Room coffee maker.
    pub brew_duration_secs: f32,
    /// Minimum time spent sipping coffee at a Break Room lounge spot.
    pub lounge_sip_min_secs: f32,
    /// Per-worker stagger spread (seconds) added onto `lounge_sip_min_secs`.
    pub lounge_sip_stagger_secs: f32,
    /// How long a steaming coffee mug remains on the worker's desk after returning.
    pub desk_coffee_duration_secs: f32,
    /// Casual walking speed (m/s) during normal coffee runs.
    pub walk_speed: f32,
    /// Brisk walking speed (m/s) when interrupted by new work.
    pub hurry_speed: f32,
    /// Collision radius (m) matching `OfficeLayout`'s precomputed `NavGrid`.
    pub worker_radius: f32,
    /// Maximum number of workers simultaneously away on a break (keeps Break Room uncluttered).
    pub max_concurrent_visitors: usize,
}

impl Default for BreakSimConfig {
    fn default() -> Self {
        Self {
            initial_idle_min_secs: 10.0,
            initial_idle_stagger_secs: 14.0,
            repeat_idle_min_secs: 35.0,
            repeat_idle_stagger_secs: 20.0,
            brew_duration_secs: 4.2,
            lounge_sip_min_secs: 6.5,
            lounge_sip_stagger_secs: 5.0,
            desk_coffee_duration_secs: 26.0,
            walk_speed: 2.15,
            hurry_speed: 3.45,
            worker_radius: 0.36,
            max_concurrent_visitors: 6,
        }
    }
}

#[derive(Debug, Clone)]
struct WorkerRecord {
    state: WorkerMotionState,
    cubicle_slot: usize,
    appearance_seed: u32,
    idle_elapsed: f32,
    idle_threshold: f32,
    phase_timer: f32,
    phase_duration: f32,
    cycle_count: u32,
    speed_scale: f32,
    walk_path: VecDeque<Vec2>,
    /// True while traversing the initial `chair_pos -> entrance_center` step clear of own chair.
    leaving_desk: bool,
    /// True while traversing the final `entrance_center -> chair_pos` step back into own chair.
    entering_desk: bool,
    /// Chair XZ position appended after reaching `slot.entrance_center` on return.
    pending_chair_seat: Option<Vec2>,
    /// Reserved index inside `OfficeLayout::break_room_spots`, if any.
    reserved_spot: Option<usize>,
    /// FIFO ticket assigned when joining the coffee run so queue promotion is fair.
    queue_seq: u64,
}

/// Adapter-agnostic simulation controller for idle workers visiting the Break Room for coffee.
///
/// Works identically across live `herdr-core`, Antigravity swarm, and mock adapters: call
/// `update(dt, &layout, &sessions)` each frame and read per-agent motion state via `get(id)`.
#[derive(Debug, Clone)]
pub struct WorkerBreakSim {
    config: BreakSimConfig,
    records: HashMap<String, WorkerRecord>,
    /// Publicly readable motion snapshot map kept in sync with `records`.
    states: HashMap<String, WorkerMotionState>,
    last_layout_signature: Option<u64>,
    next_queue_seq: u64,
}

impl Default for WorkerBreakSim {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerBreakSim {
    pub fn new() -> Self {
        Self::with_config(BreakSimConfig::default())
    }

    pub fn with_config(config: BreakSimConfig) -> Self {
        Self {
            config,
            records: HashMap::new(),
            states: HashMap::new(),
            last_layout_signature: None,
            next_queue_seq: 1,
        }
    }

    pub fn config(&self) -> &BreakSimConfig {
        &self.config
    }

    /// Look up the current motion and break-room state for an agent id.
    pub fn get(&self, agent_id: &str) -> Option<&WorkerMotionState> {
        self.states.get(agent_id)
    }

    /// Read-only map of all tracked worker motion states keyed by `agent.id`.
    pub fn states(&self) -> &HashMap<String, WorkerMotionState> {
        &self.states
    }

    /// Returns `true` if any worker is currently pouring coffee at the coffee maker.
    pub fn is_coffee_brewing(&self) -> bool {
        self.records
            .values()
            .any(|r| r.state.phase == WorkerBreakPhase::BrewingCoffee)
    }

    /// Count of workers currently away from their desk on a coffee run or in the break room.
    pub fn active_break_room_count(&self) -> usize {
        self.records
            .values()
            .filter(|r| r.state.phase.is_away_from_desk())
            .count()
    }

    /// Convenience helper returning the worker's current world position (falling back to desk chair).
    pub fn worker_world_pos(&self, agent: &AgentSession, layout: &OfficeLayout) -> Vec3 {
        self.states
            .get(&agent.id)
            .map(|s| s.pos)
            .unwrap_or_else(|| layout.cubicle_for_slot(agent.cubicle_slot).chair_pos)
    }

    /// Convenience helper returning the worker's floating nameplate/bubble anchor.
    pub fn worker_label_anchor(&self, agent: &AgentSession, layout: &OfficeLayout) -> Vec3 {
        self.states
            .get(&agent.id)
            .map(|s| s.label_anchor)
            .unwrap_or_else(|| layout.cubicle_for_slot(agent.cubicle_slot).label_anchor)
    }

    /// Ideal walkable position for the manager to stand when selecting/inspecting `agent`.
    /// Returns `slot.inspect_stand_pos` while seated (or stepping in/out of chair), or a nearby
    /// clear point on the same side of any walls/dividers when away on a break.
    pub fn worker_inspect_stand_pos(&self, agent: &AgentSession, layout: &OfficeLayout) -> Vec3 {
        let slot = layout.cubicle_for_slot(agent.cubicle_slot);
        let Some(rec) = self.records.get(&agent.id) else {
            return slot.inspect_stand_pos;
        };
        if rec.state.phase.is_seated() || rec.leaving_desk || rec.entering_desk {
            return slot.inspect_stand_pos;
        }
        let base = Vec2::new(rec.state.pos.x, rec.state.pos.z);
        // Pick the closest walkable offset ~0.85m from the worker with clear line-of-sight so
        // the manager never lands across a thin cubicle divider or break-room partition wall.
        let candidates = [
            Vec2::new(0.85, 0.0),
            Vec2::new(0.0, 0.85),
            Vec2::new(0.0, -0.85),
            Vec2::new(-0.85, 0.0),
            Vec2::new(0.65, 0.65),
            Vec2::new(0.65, -0.65),
            Vec2::new(-0.65, 0.65),
            Vec2::new(-0.65, -0.65),
        ];
        for offset in candidates {
            let cand = base + offset;
            if layout.is_point_walkable(cand, self.config.worker_radius)
                && layout.has_clear_line_of_sight(base, cand, 0.16)
            {
                return Vec3::new(cand.x, 0.0, cand.y);
            }
        }
        let clamped = layout.clamp_and_collide(base, self.config.worker_radius);
        Vec3::new(clamped.x, 0.0, clamped.y)
    }

    /// Deterministically trigger a coffee break immediately for an idle `AtDesk` worker
    /// (useful for tests and scripted demos). Returns `true` if the break started.
    pub fn force_start_coffee_break(
        &mut self,
        agent_id: &str,
        layout: &OfficeLayout,
        sessions: &[AgentSession],
    ) -> bool {
        self.sync_sessions(layout, sessions);
        let Some(session) = sessions.iter().find(|s| s.id == agent_id) else {
            return false;
        };
        if session.state != AgentState::Idle {
            return false;
        }
        let is_at_desk = self
            .records
            .get(agent_id)
            .is_some_and(|r| r.state.phase == WorkerBreakPhase::AtDesk);
        if !is_at_desk {
            return false;
        }
        let Some(spot_idx) = self.find_free_coffee_or_queue_spot(layout) else {
            return false;
        };
        let slot = layout.cubicle_for_slot(session.cubicle_slot);
        let started = self.begin_coffee_run(agent_id, spot_idx, &slot, layout);
        self.refresh_public_states();
        started
    }

    /// Advance the worker break simulation by `dt` seconds and return any one-shot dialogue events.
    pub fn update(
        &mut self,
        dt: f32,
        layout: &OfficeLayout,
        sessions: &[AgentSession],
    ) -> Vec<WorkerSimEvent> {
        let mut events = Vec::new();
        self.sync_sessions(layout, sessions);

        let total_dt = dt.clamp(0.0, 300.0);
        if total_dt <= 0.0 {
            self.refresh_public_states();
            return events;
        }

        const MAX_SUBSTEP: f32 = 0.1;
        let mut remaining = total_dt;
        while remaining > 1e-6 {
            let step = remaining.min(MAX_SUBSTEP);
            remaining -= step;
            self.step_once(step, layout, sessions, &mut events);
        }

        self.refresh_public_states();
        events
    }

    fn sync_sessions(&mut self, layout: &OfficeLayout, sessions: &[AgentSession]) {
        let active_ids: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        let mut freed_any = false;
        self.records.retain(|id, rec| {
            let keep = active_ids.contains(id.as_str());
            if !keep && rec.reserved_spot.is_some() {
                freed_any = true;
            }
            keep
        });

        let sig = layout.layout_signature();
        let layout_changed = self.last_layout_signature.is_some_and(|prev| prev != sig);
        self.last_layout_signature = Some(sig);

        for session in sessions {
            let slot = layout.cubicle_for_slot(session.cubicle_slot);
            if let Some(rec) = self.records.get_mut(&session.id) {
                let slot_changed = rec.cubicle_slot != session.cubicle_slot;
                rec.cubicle_slot = session.cubicle_slot;
                rec.appearance_seed = session.appearance_seed;

                if rec.state.phase == WorkerBreakPhase::AtDesk {
                    rec.state.pos = slot.chair_pos;
                    rec.state.yaw = slot.facing_yaw;
                    rec.state.label_anchor = slot.label_anchor;
                } else if layout_changed || slot_changed {
                    if !rec.leaving_desk && !rec.entering_desk {
                        let clamped = layout.clamp_and_collide(
                            Vec2::new(rec.state.pos.x, rec.state.pos.z),
                            self.config.worker_radius,
                        );
                        rec.state.pos.x = clamped.x;
                        rec.state.pos.z = clamped.y;
                    }
                    match rec.state.phase {
                        WorkerBreakPhase::WalkingToBreakRoom
                        | WorkerBreakPhase::WaitingForCoffee
                        | WorkerBreakPhase::DrinkingCoffee => {
                            if let Some(spot_idx) = rec.reserved_spot
                                && let Some(spot) = layout.break_room_spots.get(spot_idx)
                                && (!rec.walk_path.is_empty()
                                    || rec.state.phase == WorkerBreakPhase::WalkingToBreakRoom)
                            {
                                let goal = Vec2::new(spot.stand_pos.x, spot.stand_pos.z);
                                retarget_worker_path(
                                    rec,
                                    goal,
                                    &slot,
                                    layout,
                                    self.config.worker_radius,
                                );
                            }
                        }
                        WorkerBreakPhase::WalkingToDesk => {
                            build_return_path(rec, &slot, layout, self.config.worker_radius);
                        }
                        WorkerBreakPhase::BrewingCoffee | WorkerBreakPhase::AtDesk => {}
                    }
                }
            } else {
                let unit = deterministic_unit(&session.id, session.appearance_seed, 0);
                let speed_unit = deterministic_unit(&session.id, session.appearance_seed, 991);
                let idle_threshold = self.config.initial_idle_min_secs
                    + unit * self.config.initial_idle_stagger_secs;
                let speed_scale = 0.94 + speed_unit * 0.12;

                let state = WorkerMotionState {
                    agent_id: session.id.clone(),
                    pos: slot.chair_pos,
                    yaw: slot.facing_yaw,
                    walk_cycle: 0.0,
                    is_moving: false,
                    phase: WorkerBreakPhase::AtDesk,
                    phase_progress: 0.0,
                    holding_coffee: false,
                    has_desk_coffee: false,
                    desk_coffee_remaining: 0.0,
                    hurrying_back: false,
                    label_anchor: slot.label_anchor,
                };
                self.records.insert(
                    session.id.clone(),
                    WorkerRecord {
                        state,
                        cubicle_slot: session.cubicle_slot,
                        appearance_seed: session.appearance_seed,
                        idle_elapsed: 0.0,
                        idle_threshold,
                        phase_timer: 0.0,
                        phase_duration: 0.0,
                        cycle_count: 0,
                        speed_scale,
                        walk_path: VecDeque::new(),
                        leaving_desk: false,
                        entering_desk: false,
                        pending_chair_seat: None,
                        reserved_spot: None,
                        queue_seq: 0,
                    },
                );
            }
        }

        if freed_any {
            self.promote_coffee_queue(layout, sessions);
        }
    }

    fn step_once(
        &mut self,
        dt: f32,
        layout: &OfficeLayout,
        sessions: &[AgentSession],
        events: &mut Vec<WorkerSimEvent>,
    ) {
        let mut queue_needs_check = false;

        for session in sessions {
            let slot = layout.cubicle_for_slot(session.cubicle_slot);

            // 1. Tick desk coffee timer & handle non-idle interruptions.
            let mut should_try_depart = false;
            let mut finished_brewing = false;
            {
                let Some(rec) = self.records.get_mut(&session.id) else {
                    continue;
                };

                if rec.state.desk_coffee_remaining > 0.0 {
                    rec.state.desk_coffee_remaining =
                        (rec.state.desk_coffee_remaining - dt).max(0.0);
                    rec.state.has_desk_coffee = rec.state.desk_coffee_remaining > 0.0;
                }

                // Handle transition to active work / blocked state.
                if session.state != AgentState::Idle {
                    rec.idle_elapsed = 0.0;
                    if rec.state.phase != WorkerBreakPhase::AtDesk {
                        if rec.state.phase != WorkerBreakPhase::WalkingToDesk {
                            if rec.reserved_spot.take().is_some() {
                                queue_needs_check = true;
                            }
                            rec.state.hurrying_back = true;
                            rec.state.phase = WorkerBreakPhase::WalkingToDesk;
                            rec.state.phase_progress = 0.0;
                            build_return_path(rec, &slot, layout, self.config.worker_radius);
                            let seed = event_seed(rec);
                            events.push(WorkerSimEvent {
                                agent_id: session.id.clone(),
                                kind: WorkerSimEventKind::InterruptedToWork,
                                line: dialogue::pick_coffee_interrupt_line(seed),
                            });
                        } else if !rec.state.hurrying_back {
                            rec.state.hurrying_back = true;
                            let seed = event_seed(rec);
                            events.push(WorkerSimEvent {
                                agent_id: session.id.clone(),
                                kind: WorkerSimEventKind::InterruptedToWork,
                                line: dialogue::pick_coffee_interrupt_line(seed),
                            });
                        }
                    }
                } else if rec.state.phase == WorkerBreakPhase::WalkingToDesk
                    && rec.state.hurrying_back
                {
                    // Became idle again mid-return; finish walking back calmly.
                    rec.state.hurrying_back = false;
                }

                // 2. Advance active phase.
                match rec.state.phase {
                    WorkerBreakPhase::AtDesk => {
                        rec.state.pos = slot.chair_pos;
                        rec.state.yaw = slot.facing_yaw;
                        rec.state.walk_cycle = 0.0;
                        rec.state.is_moving = false;
                        rec.state.phase_progress = 0.0;
                        rec.state.label_anchor = slot.label_anchor;

                        if session.state == AgentState::Idle {
                            rec.idle_elapsed += dt;
                            if rec.idle_elapsed >= rec.idle_threshold {
                                should_try_depart = true;
                            }
                        }
                    }

                    WorkerBreakPhase::WalkingToBreakRoom => {
                        let speed = self.config.walk_speed * rec.speed_scale;
                        advance_worker_walk(rec, dt, speed, layout, self.config.worker_radius);
                        if rec.walk_path.is_empty() {
                            if let Some(spot_idx) = rec.reserved_spot
                                && let Some(spot) = layout.break_room_spots.get(spot_idx)
                            {
                                rotate_toward(&mut rec.state.yaw, spot.facing_yaw, dt);
                                match spot.kind {
                                    BreakRoomSpotKind::CoffeeMaker => {
                                        rec.state.phase = WorkerBreakPhase::BrewingCoffee;
                                        rec.phase_timer = 0.0;
                                        rec.phase_duration =
                                            self.config.brew_duration_secs.max(0.1);
                                        rec.state.phase_progress = 0.0;
                                        rec.state.is_moving = false;
                                        let seed = event_seed(rec);
                                        events.push(WorkerSimEvent {
                                            agent_id: session.id.clone(),
                                            kind: WorkerSimEventKind::StartedBrewing,
                                            line: dialogue::pick_coffee_brew_line(seed),
                                        });
                                    }
                                    BreakRoomSpotKind::CoffeeQueue => {
                                        rec.state.phase = WorkerBreakPhase::WaitingForCoffee;
                                        rec.state.phase_progress = 0.0;
                                        rec.state.is_moving = false;
                                    }
                                    BreakRoomSpotKind::Lounge => {
                                        rec.state.phase = WorkerBreakPhase::DrinkingCoffee;
                                        rec.phase_timer = 0.0;
                                        rec.phase_duration = lounge_sip_duration(
                                            &self.config,
                                            &session.id,
                                            rec.appearance_seed,
                                            rec.cycle_count,
                                        );
                                        rec.state.phase_progress = 0.0;
                                        rec.state.is_moving = false;
                                    }
                                }
                            } else {
                                // Defensive fallback if spot disappeared: return to desk.
                                rec.state.phase = WorkerBreakPhase::WalkingToDesk;
                                build_return_path(rec, &slot, layout, self.config.worker_radius);
                            }
                        }
                    }

                    WorkerBreakPhase::WaitingForCoffee => {
                        if !rec.walk_path.is_empty() {
                            let speed = self.config.walk_speed * rec.speed_scale;
                            advance_worker_walk(rec, dt, speed, layout, self.config.worker_radius);
                        } else {
                            rec.state.is_moving = false;
                            rec.state.walk_cycle *= (1.0 - dt * 6.0).max(0.0);
                            if let Some(spot_idx) = rec.reserved_spot
                                && let Some(spot) = layout.break_room_spots.get(spot_idx)
                            {
                                rotate_toward(&mut rec.state.yaw, spot.facing_yaw, dt);
                            }
                        }
                    }

                    WorkerBreakPhase::BrewingCoffee => {
                        rec.state.is_moving = false;
                        rec.state.walk_cycle *= (1.0 - dt * 6.0).max(0.0);
                        if let Some(spot_idx) = rec.reserved_spot
                            && let Some(spot) = layout.break_room_spots.get(spot_idx)
                        {
                            rotate_toward(&mut rec.state.yaw, spot.facing_yaw, dt);
                        }
                        rec.phase_timer += dt;
                        rec.state.phase_progress =
                            (rec.phase_timer / rec.phase_duration.max(0.01)).clamp(0.0, 1.0);
                        if rec.phase_timer >= rec.phase_duration {
                            rec.state.holding_coffee = true;
                            rec.state.phase_progress = 1.0;
                            let seed = event_seed(rec);
                            events.push(WorkerSimEvent {
                                agent_id: session.id.clone(),
                                kind: WorkerSimEventKind::GotCoffee,
                                line: dialogue::pick_coffee_got_line(seed),
                            });
                            finished_brewing = true;
                        }
                    }

                    WorkerBreakPhase::DrinkingCoffee => {
                        if !rec.walk_path.is_empty() {
                            let speed = self.config.walk_speed * rec.speed_scale;
                            advance_worker_walk(rec, dt, speed, layout, self.config.worker_radius);
                            rec.state.phase_progress = 0.0;
                        } else {
                            rec.state.is_moving = false;
                            rec.state.walk_cycle *= (1.0 - dt * 6.0).max(0.0);
                            if let Some(spot_idx) = rec.reserved_spot
                                && let Some(spot) = layout.break_room_spots.get(spot_idx)
                            {
                                rotate_toward(&mut rec.state.yaw, spot.facing_yaw, dt);
                            }
                            rec.phase_timer += dt;
                            rec.state.phase_progress =
                                (rec.phase_timer / rec.phase_duration.max(0.01)).clamp(0.0, 1.0);
                            if rec.phase_timer >= rec.phase_duration {
                                rec.reserved_spot = None;
                                rec.state.phase = WorkerBreakPhase::WalkingToDesk;
                                rec.state.phase_progress = 0.0;
                                build_return_path(rec, &slot, layout, self.config.worker_radius);
                            }
                        }
                    }

                    WorkerBreakPhase::WalkingToDesk => {
                        let base_speed = if rec.state.hurrying_back {
                            self.config.hurry_speed
                        } else {
                            self.config.walk_speed
                        };
                        let speed = base_speed * rec.speed_scale;
                        advance_worker_walk(rec, dt, speed, layout, self.config.worker_radius);
                        if rec.walk_path.is_empty() {
                            if let Some(chair_xz) = rec.pending_chair_seat.take() {
                                rec.entering_desk = true;
                                rec.walk_path.push_back(chair_xz);
                            } else {
                                // Seated back at desk!
                                rec.entering_desk = false;
                                rec.leaving_desk = false;
                                rec.state.pos = slot.chair_pos;
                                rec.state.yaw = slot.facing_yaw;
                                rec.state.walk_cycle = 0.0;
                                rec.state.is_moving = false;
                                rec.state.phase = WorkerBreakPhase::AtDesk;
                                rec.state.phase_progress = 0.0;
                                rec.state.hurrying_back = false;
                                rec.state.label_anchor = slot.label_anchor;

                                let had_coffee = rec.state.holding_coffee;
                                if had_coffee {
                                    rec.state.holding_coffee = false;
                                    rec.state.has_desk_coffee =
                                        self.config.desk_coffee_duration_secs > 0.0;
                                    rec.state.desk_coffee_remaining =
                                        self.config.desk_coffee_duration_secs.max(0.0);
                                }

                                rec.cycle_count = rec.cycle_count.wrapping_add(1);
                                rec.idle_elapsed = 0.0;
                                let u = deterministic_unit(
                                    &session.id,
                                    rec.appearance_seed,
                                    rec.cycle_count,
                                );
                                rec.idle_threshold = self.config.repeat_idle_min_secs
                                    + u * self.config.repeat_idle_stagger_secs;

                                let seed = event_seed(rec);
                                let line = if had_coffee {
                                    dialogue::pick_coffee_return_line(seed)
                                } else {
                                    dialogue::pick_coffee_return_empty_line(seed)
                                };
                                events.push(WorkerSimEvent {
                                    agent_id: session.id.clone(),
                                    kind: WorkerSimEventKind::ReturnedToDesk,
                                    line,
                                });
                            }
                        }
                    }
                }

                // Keep floating nameplate / bubble anchored above the worker.
                if rec.state.phase == WorkerBreakPhase::AtDesk {
                    rec.state.label_anchor = slot.label_anchor;
                } else {
                    rec.state.label_anchor = Vec3::new(rec.state.pos.x, 2.15, rec.state.pos.z);
                }
            }

            // 3. Handle cross-worker spot transitions outside the single-record borrow.
            if should_try_depart
                && self.active_break_room_count() < self.config.max_concurrent_visitors
                && let Some(spot_idx) = self.find_free_coffee_or_queue_spot(layout)
                && self.begin_coffee_run(&session.id, spot_idx, &slot, layout)
                && let Some(rec) = self.records.get(&session.id)
            {
                let seed = event_seed(rec);
                events.push(WorkerSimEvent {
                    agent_id: session.id.clone(),
                    kind: WorkerSimEventKind::HeadingForCoffee,
                    line: dialogue::pick_coffee_departure_line(seed),
                });
            }

            if finished_brewing {
                let (seed_num, cycle) = self
                    .records
                    .get(&session.id)
                    .map(|r| (r.appearance_seed, r.cycle_count))
                    .unwrap_or((0, 0));

                // Release CoffeeMaker spot first so queue can advance immediately.
                if let Some(rec) = self.records.get_mut(&session.id) {
                    rec.reserved_spot = None;
                }
                queue_needs_check = true;

                let preferred_lounge =
                    self.find_free_lounge_spot(layout, &session.id, seed_num, cycle);
                if let Some(rec) = self.records.get_mut(&session.id) {
                    if let Some(lounge_idx) = preferred_lounge {
                        rec.reserved_spot = Some(lounge_idx);
                        rec.state.phase = WorkerBreakPhase::DrinkingCoffee;
                        rec.phase_timer = 0.0;
                        rec.phase_duration =
                            lounge_sip_duration(&self.config, &session.id, seed_num, cycle);
                        rec.state.phase_progress = 0.0;
                        let target = layout.break_room_spots[lounge_idx].stand_pos;
                        retarget_worker_path(
                            rec,
                            Vec2::new(target.x, target.z),
                            &slot,
                            layout,
                            self.config.worker_radius,
                        );
                    } else {
                        rec.state.phase = WorkerBreakPhase::WalkingToDesk;
                        rec.state.phase_progress = 0.0;
                        build_return_path(rec, &slot, layout, self.config.worker_radius);
                    }
                }
            }
        }

        if queue_needs_check {
            self.promote_coffee_queue(layout, sessions);
        }
    }

    fn begin_coffee_run(
        &mut self,
        agent_id: &str,
        spot_idx: usize,
        slot: &CubicleSlot,
        layout: &OfficeLayout,
    ) -> bool {
        let Some(spot) = layout.break_room_spots.get(spot_idx) else {
            return false;
        };
        let ticket = self.next_queue_seq;
        self.next_queue_seq += 1;

        let Some(rec) = self.records.get_mut(agent_id) else {
            return false;
        };
        rec.reserved_spot = Some(spot_idx);
        rec.queue_seq = ticket;
        rec.state.phase = WorkerBreakPhase::WalkingToBreakRoom;
        rec.state.phase_progress = 0.0;
        rec.state.holding_coffee = false;
        rec.state.hurrying_back = false;
        rec.idle_elapsed = 0.0;
        rec.entering_desk = false;
        rec.pending_chair_seat = None;
        rec.leaving_desk = true;

        let entrance_xz = Vec2::new(slot.entrance_center.x, slot.entrance_center.z);
        let goal_xz = Vec2::new(spot.stand_pos.x, spot.stand_pos.z);
        rec.walk_path.clear();
        rec.walk_path.push_back(entrance_xz);
        rec.walk_path
            .extend(layout.find_path(entrance_xz, goal_xz, self.config.worker_radius));
        true
    }

    fn is_spot_reserved(&self, spot_idx: usize) -> bool {
        self.records
            .values()
            .any(|r| r.reserved_spot == Some(spot_idx))
    }

    fn find_free_coffee_or_queue_spot(&self, layout: &OfficeLayout) -> Option<usize> {
        for (idx, spot) in layout.break_room_spots.iter().enumerate() {
            if matches!(
                spot.kind,
                BreakRoomSpotKind::CoffeeMaker | BreakRoomSpotKind::CoffeeQueue
            ) && !self.is_spot_reserved(idx)
            {
                return Some(idx);
            }
        }
        None
    }

    fn find_free_lounge_spot(
        &self,
        layout: &OfficeLayout,
        agent_id: &str,
        seed: u32,
        cycle: u32,
    ) -> Option<usize> {
        let lounge_indices: Vec<usize> = layout
            .break_room_spots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.kind == BreakRoomSpotKind::Lounge).then_some(i))
            .collect();
        if lounge_indices.is_empty() {
            return None;
        }
        let start = (fnv1a_hash(agent_id, seed, cycle.wrapping_add(17)) as usize)
            % lounge_indices.len();
        for offset in 0..lounge_indices.len() {
            let idx = lounge_indices[(start + offset) % lounge_indices.len()];
            if !self.is_spot_reserved(idx) {
                return Some(idx);
            }
        }
        None
    }

    fn promote_coffee_queue(&mut self, layout: &OfficeLayout, sessions: &[AgentSession]) {
        let coffee_maker_idx = match layout
            .break_room_spots
            .iter()
            .position(|s| s.kind == BreakRoomSpotKind::CoffeeMaker)
        {
            Some(i) => i,
            None => return,
        };

        let queue_indices: Vec<usize> = layout
            .break_room_spots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.kind == BreakRoomSpotKind::CoffeeQueue).then_some(i))
            .collect();

        // 1. If the coffee maker is free, promote the earliest queued worker to CoffeeMaker.
        if !self.is_spot_reserved(coffee_maker_idx) {
            let candidate_id = sessions
                .iter()
                .filter_map(|s| {
                    let rec = self.records.get(&s.id)?;
                    let spot_idx = rec.reserved_spot?;
                    let is_queued = layout
                        .break_room_spots
                        .get(spot_idx)
                        .is_some_and(|sp| sp.kind == BreakRoomSpotKind::CoffeeQueue);
                    let eligible = matches!(
                        rec.state.phase,
                        WorkerBreakPhase::WaitingForCoffee | WorkerBreakPhase::WalkingToBreakRoom
                    );
                    (is_queued && eligible).then_some((rec.queue_seq, s.id.clone(), s.cubicle_slot))
                })
                .min_by_key(|(seq, _, _)| *seq);

            if let Some((_, id, cubicle_slot)) = candidate_id {
                let slot = layout.cubicle_for_slot(cubicle_slot);
                let target = layout.break_room_spots[coffee_maker_idx].stand_pos;
                if let Some(rec) = self.records.get_mut(&id) {
                    rec.reserved_spot = Some(coffee_maker_idx);
                    rec.state.phase = WorkerBreakPhase::WalkingToBreakRoom;
                    retarget_worker_path(
                        rec,
                        Vec2::new(target.x, target.z),
                        &slot,
                        layout,
                        self.config.worker_radius,
                    );
                }
            }
        }

        // 2. Compact queue spots forward (e.g. Queue 1 steps up to Queue 0 when Queue 0 opens).
        for pos in 0..queue_indices.len() {
            let target_spot_idx = queue_indices[pos];
            if self.is_spot_reserved(target_spot_idx) {
                continue;
            }
            let tail_spots = &queue_indices[pos + 1..];
            if tail_spots.is_empty() {
                break;
            }
            let next_in_line = sessions
                .iter()
                .filter_map(|s| {
                    let rec = self.records.get(&s.id)?;
                    let cur_spot = rec.reserved_spot?;
                    let eligible = matches!(
                        rec.state.phase,
                        WorkerBreakPhase::WaitingForCoffee | WorkerBreakPhase::WalkingToBreakRoom
                    );
                    (eligible && tail_spots.contains(&cur_spot))
                        .then_some((rec.queue_seq, s.id.clone(), s.cubicle_slot))
                })
                .min_by_key(|(seq, _, _)| *seq);

            if let Some((_, id, cubicle_slot)) = next_in_line {
                let slot = layout.cubicle_for_slot(cubicle_slot);
                let target = layout.break_room_spots[target_spot_idx].stand_pos;
                if let Some(rec) = self.records.get_mut(&id) {
                    rec.reserved_spot = Some(target_spot_idx);
                    retarget_worker_path(
                        rec,
                        Vec2::new(target.x, target.z),
                        &slot,
                        layout,
                        self.config.worker_radius,
                    );
                }
            }
        }
    }

    fn refresh_public_states(&mut self) {
        self.states
            .retain(|id, _| self.records.contains_key(id.as_str()));
        for (id, rec) in &self.records {
            self.states.insert(id.clone(), rec.state.clone());
        }
    }
}

fn retarget_worker_path(
    rec: &mut WorkerRecord,
    goal_xz: Vec2,
    slot: &CubicleSlot,
    layout: &OfficeLayout,
    radius: f32,
) {
    if rec.leaving_desk {
        let entrance_xz = Vec2::new(slot.entrance_center.x, slot.entrance_center.z);
        rec.walk_path.clear();
        rec.walk_path.push_back(entrance_xz);
        rec.walk_path
            .extend(layout.find_path(entrance_xz, goal_xz, radius));
    } else {
        let cur_xz = Vec2::new(rec.state.pos.x, rec.state.pos.z);
        rec.walk_path = VecDeque::from(layout.find_path(cur_xz, goal_xz, radius));
    }
}

fn build_return_path(
    rec: &mut WorkerRecord,
    slot: &CubicleSlot,
    layout: &OfficeLayout,
    radius: f32,
) {
    let chair_xz = Vec2::new(slot.chair_pos.x, slot.chair_pos.z);
    if rec.leaving_desk {
        // Still stepping out of own cubicle; reverse directly back into chair.
        rec.leaving_desk = false;
        rec.entering_desk = true;
        rec.pending_chair_seat = None;
        rec.walk_path.clear();
        rec.walk_path.push_back(chair_xz);
        return;
    }

    let cur_xz = Vec2::new(rec.state.pos.x, rec.state.pos.z);
    let entrance_xz = Vec2::new(slot.entrance_center.x, slot.entrance_center.z);

    if (cur_xz - entrance_xz).length() <= 0.22 {
        rec.entering_desk = true;
        rec.pending_chair_seat = None;
        rec.walk_path.clear();
        rec.walk_path.push_back(chair_xz);
    } else {
        rec.entering_desk = false;
        rec.walk_path = VecDeque::from(layout.find_path(cur_xz, entrance_xz, radius));
        rec.pending_chair_seat = Some(chair_xz);
    }
}

fn advance_worker_walk(
    rec: &mut WorkerRecord,
    dt: f32,
    speed: f32,
    layout: &OfficeLayout,
    radius: f32,
) {
    let cur = Vec2::new(rec.state.pos.x, rec.state.pos.z);

    while let Some(&wp) = rec.walk_path.front() {
        let threshold = if rec.walk_path.len() > 1 { 0.14 } else { 0.08 };
        if (wp - cur).length() <= threshold {
            rec.walk_path.pop_front();
            if rec.leaving_desk {
                rec.leaving_desk = false;
            }
        } else {
            break;
        }
    }

    let Some(&wp) = rec.walk_path.front() else {
        rec.state.is_moving = false;
        rec.state.walk_cycle *= (1.0 - dt * 6.0).max(0.0);
        return;
    };

    let delta = wp - cur;
    let dist = delta.length();
    if dist < 1e-5 {
        rec.walk_path.pop_front();
        if rec.leaving_desk {
            rec.leaving_desk = false;
        }
        return;
    }

    let dir = delta / dist;
    let step = (speed * dt).min(dist);
    let next = cur + dir * step;

    // Skip collision against own chair only while stepping out of or back into own chair.
    let resolved = if rec.leaving_desk || rec.entering_desk {
        next
    } else {
        layout.clamp_and_collide(next, radius)
    };

    let moved = (resolved - cur).length();
    rec.state.pos.x = resolved.x;
    rec.state.pos.z = resolved.y;

    // Snap waypoint cleanly if we reached it on this step.
    if (wp - resolved).length() <= 0.08 {
        rec.walk_path.pop_front();
        if rec.leaving_desk {
            rec.leaving_desk = false;
        }
    } else if !rec.leaving_desk && !rec.entering_desk && moved < 0.0005 && dt > 0.001 {
        // Guard against any corner stall: pop intermediate waypoint or settle if near goal.
        rec.walk_path.pop_front();
    }

    let target_yaw = dir.x.atan2(dir.y);
    rotate_toward(&mut rec.state.yaw, target_yaw, dt);

    rec.state.is_moving = moved > 0.0004;
    if rec.state.is_moving {
        rec.state.walk_cycle += dt * (speed * 3.1);
    } else {
        rec.state.walk_cycle *= (1.0 - dt * 6.0).max(0.0);
    }
}

fn rotate_toward(yaw: &mut f32, target_yaw: f32, dt: f32) {
    let diff = wrap_angle(target_yaw - *yaw);
    *yaw = wrap_angle(*yaw + diff * (dt * 10.0).min(1.0));
}

fn lounge_sip_duration(config: &BreakSimConfig, id: &str, seed: u32, cycle: u32) -> f32 {
    let u = deterministic_unit(id, seed, cycle.wrapping_add(43));
    (config.lounge_sip_min_secs + u * config.lounge_sip_stagger_secs).max(0.2)
}

fn event_seed(rec: &WorkerRecord) -> usize {
    (rec.appearance_seed as usize)
        .wrapping_mul(31)
        .wrapping_add(rec.cycle_count as usize)
}

fn fnv1a_hash(id: &str, seed: u32, salt: u32) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in id.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    for b in seed.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    for b in salt.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Deterministic `0.0..1.0` float derived from `(agent_id, appearance_seed, salt)`.
fn deterministic_unit(id: &str, seed: u32, salt: u32) -> f32 {
    let h = fnv1a_hash(id, seed, salt);
    ((h >> 40) as f32) / ((1u32 << 24) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::HerdrAdapter;
    use crate::mock::MockHerdrAdapter;
    use crate::office::{ColliderAabb, HostPodSpec};

    fn make_mock_world() -> (OfficeLayout, Vec<AgentSession>) {
        let mock = MockHerdrAdapter::new("worker-sim-test");
        let hosts = mock.hosts();
        let layout = OfficeLayout::build_for_host_infos(&hosts);
        let mut sessions = mock.poll_sessions();
        layout.assign_cubicle_slots(&mut sessions);
        (layout, sessions)
    }

    #[test]
    fn break_room_spots_are_walkable_spaced_and_clear_of_chair_meshes() {
        // Test both default layout AND expanded layout (which adds the break room south wall).
        let layouts = [
            ("default", OfficeLayout::build()),
            (
                "expanded",
                OfficeLayout::build_for_hosts(&[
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
                        agent_count: 4,
                    },
                    HostPodSpec {
                        host_name: "matrix".into(),
                        is_local: false,
                        connected: true,
                        agent_count: 4,
                    },
                    HostPodSpec {
                        host_name: "gpu-rig".into(),
                        is_local: false,
                        connected: true,
                        agent_count: 6,
                    },
                ]),
            ),
        ];

        // Visual footprint of break table + extended chair meshes from mesh.rs.
        let table_and_chairs_visual = ColliderAabb::new(-8.95, -6.65, 4.65, 6.05);
        // Visual footprint of inward ajar break room door leaf.
        let ajar_door_visual = ColliderAabb::new(-6.60, -5.90, 2.30, 3.00);
        let radius = BreakSimConfig::default().worker_radius;

        for (label, layout) in &layouts {
            assert!(
                layout.break_room_spots.len() >= 9,
                "[{label}] expected coffee + queue + lounge spots"
            );
            assert_eq!(
                layout.break_room_spots[0].kind,
                BreakRoomSpotKind::CoffeeMaker
            );

            for (i, spot) in layout.break_room_spots.iter().enumerate() {
                let p = Vec2::new(spot.stand_pos.x, spot.stand_pos.z);
                assert!(
                    layout.break_room_bounds.contains_point(p),
                    "[{label}] spot #{i} {p:?} outside break_room_bounds"
                );
                assert!(
                    layout.is_point_walkable(p, radius),
                    "[{label}] spot #{i} {p:?} is not walkable with radius {radius}"
                );
                assert!(
                    !table_and_chairs_visual.contains_point(p),
                    "[{label}] spot #{i} {p:?} overlaps break table/chair meshes"
                );
                assert!(
                    !ajar_door_visual.contains_point(p),
                    "[{label}] spot #{i} {p:?} overlaps ajar door leaf"
                );

                // Reachable via A* from office corridor spawn.
                let path = layout.find_path(
                    Vec2::new(layout.spawn_pos.x, layout.spawn_pos.z),
                    p,
                    radius,
                );
                assert!(!path.is_empty(), "[{label}] spot #{i} unreachable from spawn");
                assert!(
                    (*path.last().unwrap() - p).length() < 0.08,
                    "[{label}] spot #{i} path ended at {:?}, expected {p:?}",
                    path.last()
                );

                // Every pair of break room spots is cleanly separated (>= 0.85m).
                for (j, other) in layout.break_room_spots.iter().enumerate().skip(i + 1) {
                    let q = Vec2::new(other.stand_pos.x, other.stand_pos.z);
                    let dist = (p - q).length();
                    assert!(
                        dist >= 0.85,
                        "[{label}] spots #{i} {p:?} and #{j} {q:?} too close ({dist:.2}m < 0.85m)"
                    );
                }
            }
        }
    }

    #[test]
    fn idle_worker_completes_full_coffee_cycle_and_returns_with_desk_mug() {
        let (layout, sessions) = make_mock_world();
        let mut sim = WorkerBreakSim::new();

        // Pick one idle agent (`mock-t3`, QA_CLERK).
        let idle_id = "mock-t3";
        let working_id = "mock-t2";
        assert_eq!(
            sessions.iter().find(|s| s.id == idle_id).unwrap().state,
            AgentState::Idle
        );

        let mut saw_walking_to_br = false;
        let mut saw_brewing = false;
        let mut saw_drinking = false;
        let mut saw_walking_back_with_coffee = false;
        let mut saw_desk_coffee_after_return = false;
        let mut all_events = Vec::new();

        // Simulate 90 seconds at 30 Hz.
        for _ in 0..2700 {
            let evs = sim.update(1.0 / 30.0, &layout, &sessions);
            all_events.extend(evs);

            // Working agent must never leave their desk.
            let work_st = sim.get(working_id).unwrap();
            assert_eq!(work_st.phase, WorkerBreakPhase::AtDesk);

            let st = sim.get(idle_id).unwrap();
            match st.phase {
                WorkerBreakPhase::WalkingToBreakRoom => saw_walking_to_br = true,
                WorkerBreakPhase::BrewingCoffee => {
                    saw_brewing = true;
                    assert!(sim.is_coffee_brewing());
                    assert!(
                        layout
                            .break_room_bounds
                            .contains_point(Vec2::new(st.pos.x, st.pos.z))
                    );
                }
                WorkerBreakPhase::DrinkingCoffee => {
                    saw_drinking = true;
                    assert!(st.holding_coffee);
                }
                WorkerBreakPhase::WalkingToDesk => {
                    if st.holding_coffee {
                        saw_walking_back_with_coffee = true;
                    }
                }
                WorkerBreakPhase::AtDesk => {
                    if saw_walking_back_with_coffee && st.has_desk_coffee {
                        saw_desk_coffee_after_return = true;
                        break;
                    }
                }
                WorkerBreakPhase::WaitingForCoffee => {}
            }
        }

        assert!(saw_walking_to_br, "expected idle worker to walk to break room");
        assert!(saw_brewing, "expected idle worker to brew coffee");
        assert!(saw_drinking, "expected idle worker to sip coffee in break room");
        assert!(
            saw_walking_back_with_coffee,
            "expected idle worker to walk back holding coffee"
        );
        assert!(
            saw_desk_coffee_after_return,
            "expected returned worker to have steaming mug on desk"
        );

        let kinds: Vec<WorkerSimEventKind> = all_events
            .iter()
            .filter(|e| e.agent_id == idle_id)
            .map(|e| e.kind)
            .collect();
        assert!(kinds.contains(&WorkerSimEventKind::HeadingForCoffee));
        assert!(kinds.contains(&WorkerSimEventKind::StartedBrewing));
        assert!(kinds.contains(&WorkerSimEventKind::GotCoffee));
        assert!(kinds.contains(&WorkerSimEventKind::ReturnedToDesk));
    }

    #[test]
    fn idle_workers_depart_at_staggered_times_and_never_share_break_room_spots() {
        let (layout, mut sessions) = make_mock_world();
        // Make all 7 agents idle simultaneously.
        for s in &mut sessions {
            s.state = AgentState::Idle;
        }

        let mut sim = WorkerBreakSim::new();
        let mut first_departure_time: HashMap<String, f32> = HashMap::new();
        let mut saw_queue = false;
        let mut t = 0.0f32;

        for _ in 0..1800 {
            let dt = 1.0 / 30.0;
            t += dt;
            let evs = sim.update(dt, &layout, &sessions);
            for e in evs {
                if e.kind == WorkerSimEventKind::HeadingForCoffee {
                    first_departure_time.entry(e.agent_id).or_insert(t);
                }
            }

            // Assert no two workers ever reserve the same break room spot!
            let mut used_spots = HashSet::new();
            for rec in sim.records.values() {
                if let Some(spot) = rec.reserved_spot {
                    assert!(
                        used_spots.insert(spot),
                        "duplicate break room spot #{spot} reserved at t={t:.2}s"
                    );
                }
                if rec.state.phase == WorkerBreakPhase::WaitingForCoffee {
                    saw_queue = true;
                }
            }

            // Stationary workers inside the break room must never stack on top of each other.
            let stationary: Vec<Vec2> = sim
                .states()
                .values()
                .filter(|s| s.phase.is_in_break_room() && !s.is_moving)
                .map(|s| Vec2::new(s.pos.x, s.pos.z))
                .collect();
            for (i, &p) in stationary.iter().enumerate() {
                for &q in stationary.iter().skip(i + 1) {
                    assert!(
                        (p - q).length() >= 0.80,
                        "stationary workers stacked at {p:?} and {q:?} (t={t:.2}s)"
                    );
                }
            }

            assert!(
                sim.active_break_room_count() <= sim.config().max_concurrent_visitors,
                "exceeded max_concurrent_visitors"
            );
        }

        // Verify staggered departure times (not all leaving on the same frame).
        assert!(
            first_departure_time.len() >= 4,
            "expected multiple idle workers to depart, got {}",
            first_departure_time.len()
        );
        let min_t = first_departure_time
            .values()
            .copied()
            .fold(f32::INFINITY, f32::min);
        let max_t = first_departure_time
            .values()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_t - min_t >= 3.0,
            "expected staggered departure spread >= 3.0s, got {:.2}s..{:.2}s",
            min_t,
            max_t
        );
        let _ = saw_queue; // queue may or may not engage depending on exact stagger
    }

    #[test]
    fn multiple_simultaneous_forced_breaks_queue_and_promote_cleanly() {
        let (layout, mut sessions) = make_mock_world();
        for s in &mut sessions {
            s.state = AgentState::Idle;
        }
        let mut sim = WorkerBreakSim::new();
        let ids: Vec<String> = sessions.iter().take(3).map(|s| s.id.clone()).collect();

        for id in &ids {
            assert!(
                sim.force_start_coffee_break(id, &layout, &sessions),
                "expected force_start_coffee_break to succeed for {id}"
            );
        }

        // 4th simultaneous immediate break should be deferred while all 3 coffee/queue spots are held.
        assert!(
            !sim.force_start_coffee_break(&sessions[3].id, &layout, &sessions),
            "4th worker should wait until a coffee/queue spot opens"
        );

        let mut got_coffee: HashSet<String> = HashSet::new();
        let mut returned: HashSet<String> = HashSet::new();

        for _ in 0..2400 {
            let evs = sim.update(1.0 / 30.0, &layout, &sessions);
            for e in evs {
                if ids.contains(&e.agent_id) {
                    if e.kind == WorkerSimEventKind::GotCoffee {
                        got_coffee.insert(e.agent_id);
                    } else if e.kind == WorkerSimEventKind::ReturnedToDesk {
                        returned.insert(e.agent_id);
                    }
                }
            }
            if returned.len() == ids.len() {
                break;
            }
        }

        assert_eq!(got_coffee.len(), 3, "all 3 queued workers should get coffee");
        assert_eq!(returned.len(), 3, "all 3 queued workers should return to desk");
    }

    #[test]
    fn worker_interrupts_break_and_hurries_back_when_work_arrives() {
        let (layout, mut sessions) = make_mock_world();
        let idle_idx = sessions.iter().position(|s| s.id == "mock-t3").unwrap();
        let idle_id = sessions[idle_idx].id.clone();

        let mut sim = WorkerBreakSim::new();
        assert!(sim.force_start_coffee_break(&idle_id, &layout, &sessions));

        // Walk until worker reaches BrewingCoffee inside the break room.
        let mut reached_brewing = false;
        for _ in 0..900 {
            sim.update(1.0 / 30.0, &layout, &sessions);
            if sim.get(&idle_id).unwrap().phase == WorkerBreakPhase::BrewingCoffee {
                reached_brewing = true;
                break;
            }
        }
        assert!(reached_brewing, "worker should reach BrewingCoffee");

        // Assign new work! Worker must immediately release coffee maker and hurry back to desk.
        sessions[idle_idx].state = AgentState::Working;
        let evs = sim.update(1.0 / 30.0, &layout, &sessions);
        assert!(
            evs.iter()
                .any(|e| e.agent_id == idle_id && e.kind == WorkerSimEventKind::InterruptedToWork),
            "expected InterruptedToWork event"
        );
        assert!(
            !sim.is_coffee_brewing(),
            "coffee maker must be freed immediately upon interruption"
        );
        let mid_st = sim.get(&idle_id).unwrap();
        assert_eq!(mid_st.phase, WorkerBreakPhase::WalkingToDesk);
        assert!(mid_st.hurrying_back);
        assert!(
            !mid_st.holding_coffee,
            "interrupted mid-brew worker should not magically hold finished coffee"
        );

        // Simulate until returned to desk.
        let mut back_at_desk = false;
        let mut return_line: Option<&'static str> = None;
        for _ in 0..600 {
            let evs = sim.update(1.0 / 30.0, &layout, &sessions);
            if let Some(ev) = evs
                .iter()
                .find(|e| e.agent_id == idle_id && e.kind == WorkerSimEventKind::ReturnedToDesk)
            {
                return_line = Some(ev.line);
            }
            let st = sim.get(&idle_id).unwrap();
            if st.phase == WorkerBreakPhase::AtDesk {
                back_at_desk = true;
                let slot = layout.cubicle_for_slot(sessions[idle_idx].cubicle_slot);
                assert!((st.pos - slot.chair_pos).length() < 0.02);
                assert!(!st.hurrying_back);
                assert!(!st.has_desk_coffee);
                break;
            }
        }
        assert!(back_at_desk, "interrupted worker must return to their desk");
        let line = return_line.expect("expected ReturnedToDesk event");
        assert!(
            !line.contains("with beverage") && !line.contains("Coffee mug"),
            "empty-handed return should not claim to carry coffee: {line:?}"
        );
    }

    #[test]
    fn walking_worker_never_clips_walls_or_other_furniture_and_handles_layout_rebuild() {
        let (layout, sessions) = make_mock_world();
        let idle_id = "macbookpro/mock-t5"; // Remote pod worker (longer path across bullpen!)
        let mut sim = WorkerBreakSim::new();
        assert!(sim.force_start_coffee_break(idle_id, &layout, &sessions));

        let wall_boxes: Vec<ColliderAabb> = layout
            .walls
            .iter()
            .filter(|w| w.kind != crate::office::WallKind::OuterCutawayTrim)
            .map(crate::office::WallRect::as_aabb)
            .collect();

        for step in 0..1800 {
            sim.update(1.0 / 30.0, &layout, &sessions);
            let st = sim.get(idle_id).unwrap();
            let p = Vec2::new(st.pos.x, st.pos.z);

            // Must never penetrate any structural wall or cubicle divider.
            for wb in &wall_boxes {
                assert!(
                    !wb.intersects_circle(p, 0.25),
                    "worker clipped wall {wb:?} at {p:?} on step {step} (phase {:?})",
                    st.phase
                );
            }
            if st.phase == WorkerBreakPhase::AtDesk && step > 100 {
                break;
            }
        }

        // Test live layout rebuild while a worker is mid-walk.
        let mut sim2 = WorkerBreakSim::new();
        assert!(sim2.force_start_coffee_break(idle_id, &layout, &sessions));
        for _ in 0..90 {
            sim2.update(1.0 / 30.0, &layout, &sessions);
        }
        assert_eq!(
            sim2.get(idle_id).unwrap().phase,
            WorkerBreakPhase::WalkingToBreakRoom
        );

        let bigger_layout = OfficeLayout::build_for_hosts(&[
            HostPodSpec {
                host_name: "alkonost".into(),
                is_local: true,
                connected: true,
                agent_count: 4,
            },
            HostPodSpec {
                host_name: "macbookpro".into(),
                is_local: false,
                connected: true,
                agent_count: 3,
            },
            HostPodSpec {
                host_name: "matrix".into(),
                is_local: false,
                connected: true,
                agent_count: 2,
            },
        ]);
        let mut resized_sessions = sessions.clone();
        bigger_layout.assign_cubicle_slots(&mut resized_sessions);

        // Worker should smoothly finish break & return to their (possibly shifted) cubicle!
        let mut reached_brewing = false;
        let mut returned_home = false;
        for _ in 0..2400 {
            sim2.update(1.0 / 30.0, &bigger_layout, &resized_sessions);
            let st = sim2.get(idle_id).unwrap();
            if st.phase == WorkerBreakPhase::BrewingCoffee {
                reached_brewing = true;
            }
            if reached_brewing && st.phase == WorkerBreakPhase::AtDesk {
                let slot = bigger_layout.cubicle_for_slot(
                    resized_sessions
                        .iter()
                        .find(|s| s.id == idle_id)
                        .unwrap()
                        .cubicle_slot,
                );
                assert!((st.pos - slot.chair_pos).length() < 0.02);
                returned_home = true;
                break;
            }
        }
        assert!(reached_brewing);
        assert!(returned_home);
    }

    #[test]
    fn interruption_after_brewing_keeps_mug_and_session_removal_promotes_queue() {
        let (layout, mut sessions) = make_mock_world();
        for s in &mut sessions {
            s.state = AgentState::Idle;
        }
        let first_id = sessions[0].id.clone();
        let second_id = sessions[1].id.clone();

        let mut sim = WorkerBreakSim::new();
        assert!(sim.force_start_coffee_break(&first_id, &layout, &sessions));
        assert!(sim.force_start_coffee_break(&second_id, &layout, &sessions));

        // Advance until first worker finishes brewing and holds coffee in DrinkingCoffee.
        let mut reached_drinking = false;
        for _ in 0..1200 {
            sim.update(1.0 / 30.0, &layout, &sessions);
            let st = sim.get(&first_id).unwrap();
            if st.phase == WorkerBreakPhase::DrinkingCoffee {
                reached_drinking = true;
                assert!(st.holding_coffee);
                // Inspect stand pos while in break room must be walkable, near worker,
                // and have clear line of sight (never hopping across a partition wall).
                let stand = sim.worker_inspect_stand_pos(&sessions[0], &layout);
                assert!(layout.is_point_walkable(
                    Vec2::new(stand.x, stand.z),
                    sim.config().worker_radius
                ));
                assert!(layout.has_clear_line_of_sight(
                    Vec2::new(st.pos.x, st.pos.z),
                    Vec2::new(stand.x, stand.z),
                    0.16
                ));
                assert!((stand - st.pos).length() < 1.5);
                break;
            }
        }
        assert!(reached_drinking);

        // Interrupt first worker while sipping -> hurries back STILL holding coffee -> sets on desk!
        sessions[0].state = AgentState::Blocked;
        sim.update(1.0 / 30.0, &layout, &sessions);
        let hurried = sim.get(&first_id).unwrap();
        assert_eq!(hurried.phase, WorkerBreakPhase::WalkingToDesk);
        assert!(hurried.hurrying_back);
        assert!(hurried.holding_coffee);

        for _ in 0..900 {
            sim.update(1.0 / 30.0, &layout, &sessions);
            let st = sim.get(&first_id).unwrap();
            if st.phase == WorkerBreakPhase::AtDesk {
                assert!(st.has_desk_coffee, "interrupted sipping worker should keep mug on desk");
                assert!(!st.holding_coffee);
                break;
            }
        }
        assert_eq!(sim.get(&first_id).unwrap().phase, WorkerBreakPhase::AtDesk);

        // Now test removing a brewing worker mid-brew: next queued worker must promote & brew!
        let mut sim_q = WorkerBreakSim::new();
        let mut q_sessions = sessions.clone();
        q_sessions[0].state = AgentState::Idle;
        assert!(sim_q.force_start_coffee_break(&first_id, &layout, &q_sessions));
        assert!(sim_q.force_start_coffee_break(&second_id, &layout, &q_sessions));

        for _ in 0..900 {
            sim_q.update(1.0 / 30.0, &layout, &q_sessions);
            if sim_q.get(&first_id).unwrap().phase == WorkerBreakPhase::BrewingCoffee {
                break;
            }
        }
        assert_eq!(
            sim_q.get(&first_id).unwrap().phase,
            WorkerBreakPhase::BrewingCoffee
        );

        // Remove first_id from active sessions mid-brew!
        q_sessions.retain(|s| s.id != first_id);
        sim_q.update(1.0 / 30.0, &layout, &q_sessions);
        assert!(sim_q.get(&first_id).is_none());

        let mut second_brewed = false;
        for _ in 0..900 {
            sim_q.update(1.0 / 30.0, &layout, &q_sessions);
            if sim_q.get(&second_id).unwrap().phase == WorkerBreakPhase::BrewingCoffee {
                second_brewed = true;
                break;
            }
        }
        assert!(
            second_brewed,
            "second worker should promote to coffee maker after brewer disappears"
        );
    }
}
