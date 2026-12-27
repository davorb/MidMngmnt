use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Normalized operational state of an AI coding agent in the office.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentState {
    Working,
    Blocked,
    Idle,
}

impl AgentState {
    pub fn badge_text(self) -> &'static str {
        match self {
            AgentState::Working => "[WORKING...]",
            AgentState::Blocked => "[BLOCKED]",
            AgentState::Idle => "[IDLE]",
        }
    }

    pub fn label_short(self) -> &'static str {
        match self {
            AgentState::Working => "WORKING",
            AgentState::Blocked => "BLOCKED",
            AgentState::Idle => "IDLE",
        }
    }

    /// Map a raw `herdr-core` OSC 7501 status word to a 3-state visual office state.
    pub fn from_herdr_status(status_word: Option<&str>, is_live: bool) -> Self {
        if !is_live {
            return AgentState::Idle;
        }
        match status_word.map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("working") => AgentState::Working,
            Some("blocked") | Some("error") => AgentState::Blocked,
            Some("idle") | Some("done") | None => AgentState::Idle,
            Some(_) => AgentState::Working,
        }
    }
}

/// Live counts displayed in the top-left MidMngmnt HUD.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentCounts {
    pub working: usize,
    pub blocked: usize,
    pub idle: usize,
}

impl AgentCounts {
    pub fn from_sessions(sessions: &[AgentSession]) -> Self {
        let mut counts = Self::default();
        for s in sessions {
            match s.state {
                AgentState::Working => counts.working += 1,
                AgentState::Blocked => counts.blocked += 1,
                AgentState::Idle => counts.idle += 1,
            }
        }
        counts
    }
}

/// Summary of a connected (or local) `herdr-core` machine hosting AI agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub name: String,
    pub is_local: bool,
    pub connected: bool,
    pub agent_count: usize,
}

/// Derive a deterministic list of hosts (local host first, then remotes alphabetically)
/// from a slice of active `AgentSession`s.
pub fn derive_hosts_from_sessions(sessions: &[AgentSession]) -> Vec<HostInfo> {
    let mut map: BTreeMap<String, (bool, usize)> = BTreeMap::new();
    for s in sessions {
        let entry = map
            .entry(s.host.clone())
            .or_insert((s.is_local_host, 0));
        entry.0 |= s.is_local_host;
        entry.1 += 1;
    }
    let mut hosts: Vec<HostInfo> = map
        .into_iter()
        .map(|(name, (is_local, agent_count))| HostInfo {
            name,
            is_local,
            connected: true,
            agent_count,
        })
        .collect();
    hosts.sort_by(|a, b| (!a.is_local).cmp(&!b.is_local).then_with(|| a.name.cmp(&b.name)));
    hosts
}

/// Parse `(host_name, is_local_host)` from a `herdr-core` terminal address.
///
/// Remote terminal addresses carry a `<machine>/` prefix (e.g. `macbookpro/t3` or `matrix/t7`).
/// Local terminal addresses (e.g. `t1`) belong to `local_host`.
pub fn parse_host_from_address(address: &str, local_host: &str) -> (String, bool) {
    if let Some((prefix, _)) = address.split_once('/') {
        let trimmed = prefix.trim();
        if !trimmed.is_empty() {
            return (trimmed.to_string(), false);
        }
    }
    (local_host.to_string(), true)
}

/// Origin backend providing this `AgentSession`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AgentSource {
    /// Persistent terminal managed by `herdr-core`.
    #[default]
    HerdrCore,
    /// Subagent / worker discovered from a local Antigravity swarm.
    AntigravitySwarm {
        swarm_title: String,
        conversation_id: String,
        model: String,
    },
    /// Simulated worker from `MockHerdrAdapter`.
    Mock,
}

/// A live `herdr-core` terminal, Antigravity swarm worker, or mock agent mapped to an office cubicle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    /// Stable address (e.g. `t1`, `macbookpro/t3`, `ag-swarm/<short>/<worker>`, or `mock-t1`).
    pub id: String,
    /// Machine / host name owning this terminal (e.g. `alkonost`, `macbookpro`, `swarm:<title>`).
    pub host: String,
    /// True if this terminal runs on the local host rather than a remote machine.
    pub is_local_host: bool,
    /// 1-based visual badge number (`AGENT_01`, `AGENT_02`, ...).
    pub agent_number: usize,
    /// Uppercase short code name (e.g. `CLAUDE_CODE`, `CODEX`, `HOST_LAYOUT`).
    pub codename: String,
    /// Full cubicle nameplate (`AGENT_01: CLAUDE_CODE`).
    pub display_name: String,
    /// Visual operational state driving CRT color, animation, and label badge.
    pub state: AgentState,
    /// Raw status word from the backend (e.g. `working`, `blocked`, `done`, `waiting`).
    pub raw_status: Option<String>,
    /// Optional status detail message from OSC 7501 (`status.msg`) or swarm `plan.json`.
    pub status_msg: String,
    /// Optional blocked kind (`permission`, `question`, `auth`, `stalled`, `quota`).
    pub blocked_kind: Option<String>,
    /// Optional 0..=100 progress reported by the agent.
    pub progress: Option<u8>,
    /// Working directory or swarm conversation path.
    pub cwd: String,
    /// Foreground executable or model name (e.g. `claude`, `codex`, `gemini-4-neon-high`).
    pub foreground_app: String,
    /// Terminal or worker title.
    pub title: String,
    /// Turn / sequence counter from the backend.
    pub turn: u64,
    /// Assigned physical cubicle slot index in the office.
    pub cubicle_slot: usize,
    /// Free-form backend labels.
    pub labels: BTreeMap<String, String>,
    /// Visual customization seed (suit palette & hair style).
    pub appearance_seed: u32,
    /// Backend source that produced this session.
    #[serde(default)]
    pub source: AgentSource,
}

impl AgentSession {
    /// Format a clean corporate agent nameplate like `AGENT_01: CLAUDE_CODE`.
    pub fn format_display_name(agent_number: usize, codename: &str) -> String {
        format!("AGENT_{:02}: {}", agent_number, codename)
    }

    /// Returns `true` if this session was discovered from an Antigravity swarm.
    pub fn is_swarm(&self) -> bool {
        matches!(self.source, AgentSource::AntigravitySwarm { .. })
    }

    /// Returns `(swarm_title, conversation_id, model)` if this is an Antigravity swarm worker.
    pub fn swarm_info(&self) -> Option<(&str, &str, &str)> {
        match &self.source {
            AgentSource::AntigravitySwarm {
                swarm_title,
                conversation_id,
                model,
            } => Some((
                swarm_title.as_str(),
                conversation_id.as_str(),
                model.as_str(),
            )),
            _ => None,
        }
    }
}

/// Snapshot of a terminal's visible screen + scrollback history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalSnapshot {
    pub terminal_id: String,
    pub text: String,
    pub complete: bool,
    pub how: String,
}

/// Result of sending a nudge or task directive to a terminal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendOutcome {
    pub terminal_id: String,
    pub accepted: bool,
    pub turn: u64,
    pub status: Option<String>,
    pub message: String,
}

/// Connection health of the active `herdr-core` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterStatus {
    ConnectedLive {
        core_name: String,
        core_version: String,
        live_count: usize,
    },
    MockMode {
        reason: String,
    },
    Disconnected {
        reason: String,
    },
}

impl AdapterStatus {
    pub fn hud_subtitle(&self) -> String {
        match self {
            AdapterStatus::ConnectedLive {
                core_name,
                core_version,
                ..
            } => format!("herdr-core // persistent terminals connected ({core_name} v{core_version})"),
            AdapterStatus::MockMode { .. } => {
                "herdr-core // simulated workforce active [mock]".to_string()
            }
            AdapterStatus::Disconnected { reason } => {
                format!("herdr-core // link offline ({reason})")
            }
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self, AdapterStatus::ConnectedLive { .. })
    }
}
