use crate::model::{
    AdapterStatus, AgentSession, HostInfo, SendOutcome, TerminalSnapshot,
    derive_hosts_from_sessions,
};
use anyhow::Result;

/// Abstraction over `herdr-core` (real live daemon vs deterministic mock office).
pub trait HerdrAdapter: Send + Sync {
    /// Human-readable adapter label (`live` or `mock`).
    fn mode_name(&self) -> &'static str;

    /// Current connection / health status for the HUD header.
    fn status(&self) -> AdapterStatus;

    /// Return the current snapshot of all active agents mapped to cubicles.
    fn poll_sessions(&self) -> Vec<AgentSession>;

    /// Return all known machines/hosts (local host first, then remote hosts).
    /// Default implementation derives host summaries from `poll_sessions()`.
    fn hosts(&self) -> Vec<HostInfo> {
        derive_hosts_from_sessions(&self.poll_sessions())
    }

    /// Advance any mock simulation timers (no-op for live adapter).
    fn tick(&self, _dt_secs: f32) {}

    /// Read live terminal screen + scrollback lines for `[E] INSPECT`.
    fn read_terminal(&self, terminal_id: &str, lines: usize) -> Result<TerminalSnapshot>;

    /// Send a prompt, nudge (`[H] HURRY UP`), or assigned task to the terminal.
    /// Setting `force = true` delivers even when `herdr-core` marks the terminal `blocked`.
    fn send_text(&self, terminal_id: &str, text: &str, force: bool) -> Result<SendOutcome>;

    /// Send the stop/interrupt key (Esc or Ctrl+C via `terminal.interrupt`).
    fn interrupt(&self, terminal_id: &str) -> Result<String>;

    /// Spawn a new persistent terminal in `herdr-core` (or mock office).
    fn spawn_terminal(
        &self,
        name: &str,
        command: &str,
        cwd: Option<&str>,
    ) -> Result<AgentSession>;

    /// Spawn a new persistent terminal on a specific host/machine (`None` = local host).
    fn spawn_terminal_on(
        &self,
        name: &str,
        command: &str,
        cwd: Option<&str>,
        host: Option<&str>,
    ) -> Result<AgentSession> {
        let _ = host;
        self.spawn_terminal(name, command, cwd)
    }

    /// Whether Antigravity swarm discovery is currently enabled on this adapter.
    fn swarm_enabled(&self) -> bool {
        false
    }

    /// Enable or disable Antigravity swarm discovery (no-op if unsupported).
    fn set_swarm_enabled(&self, _enabled: bool) {}

    /// Number of active Antigravity swarm workers currently exposed by this adapter.
    fn swarm_agent_count(&self) -> usize {
        0
    }
}
