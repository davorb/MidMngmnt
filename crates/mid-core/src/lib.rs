pub mod adapter;
pub mod ag_swarm;
pub mod composite;
pub mod dialogue;
pub mod live;
pub mod mock;
pub mod model;
pub mod office;
pub mod workers;

pub use adapter::HerdrAdapter;
pub use ag_swarm::{
    AntigravitySwarmConfig, AntigravitySwarmMonitor, ENV_AG_BRAIN_DIR, ENV_AG_INCLUDE_STALE,
    SWARM_ID_PREFIX, default_brain_dirs, format_swarm_host_name, is_swarm_agent_id,
    is_swarm_host_name,
};
pub use composite::CompositeAdapter;
pub use live::{LiveHerdrAdapter, LiveHerdrConfig};
pub use mock::MockHerdrAdapter;
pub use model::{
    AdapterStatus, AgentCounts, AgentSession, AgentSource, AgentState, HostInfo, SendOutcome,
    TerminalSnapshot, derive_hosts_from_sessions, parse_host_from_address,
};
pub use dialogue::{
    OFFICE_CHATTER, OfficeChatterDeck, WALL_SLOGANS, assign_host_wall_slogans, chatter_bubble_ttl,
    pick_office_chatter,
};
pub use office::{
    BreakRoomSpot, BreakRoomSpotKind, CfoCorridor, CfoOffice, ColliderAabb, CubicleSlot,
    FilingCabinet, FloorZone, FloorZoneKind, HostCorridor, HostPod, HostPodSpec, LightFixture,
    OfficeLayout, PlayerState, RoomBanner, WallKanbanBoard, WallKind, WallRect,
};
pub use workers::{
    BreakSimConfig, WorkerBreakPhase, WorkerBreakSim, WorkerMotionState, WorkerSimEvent,
    WorkerSimEventKind,
};
