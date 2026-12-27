use crate::adapter::HerdrAdapter;
use crate::ag_swarm::{
    AntigravitySwarmMonitor, is_swarm_agent_id, is_swarm_host_name, mock_swarm_read_only_interrupt,
    mock_swarm_read_only_send, read_mock_swarm_feed, sample_mock_swarm_pod,
};
use crate::model::{AdapterStatus, AgentSession, HostInfo, SendOutcome, TerminalSnapshot};
use crate::office::OfficeLayout;
use anyhow::{Result, anyhow};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// Composite adapter combining a primary `HerdrAdapter` (`LiveHerdrAdapter` or `MockHerdrAdapter`)
/// with an optional read-only `AntigravitySwarmMonitor`.
///
/// Discovered Antigravity swarms automatically appear as dedicated Swarm Cubicle Pods alongside
/// `herdr-core` machines, with non-colliding agent numbers and automatic routing by session ID.
pub struct CompositeAdapter {
    primary: Box<dyn HerdrAdapter>,
    swarm: Option<AntigravitySwarmMonitor>,
    swarm_enabled: AtomicBool,
    mock_swarm_fallback: AtomicBool,
}

impl CompositeAdapter {
    /// Wrap a primary adapter and an optional `AntigravitySwarmMonitor`.
    pub fn new(primary: Box<dyn HerdrAdapter>, swarm: Option<AntigravitySwarmMonitor>) -> Self {
        let enabled = swarm.is_some();
        Self {
            primary,
            swarm,
            swarm_enabled: AtomicBool::new(enabled),
            mock_swarm_fallback: AtomicBool::new(false),
        }
    }

    /// Wrap a primary adapter with the default local `AntigravitySwarmMonitor`.
    pub fn with_default_swarm(primary: Box<dyn HerdrAdapter>) -> Self {
        Self::new(primary, Some(AntigravitySwarmMonitor::with_defaults()))
    }

    /// When enabled, if swarm discovery is active but no real Antigravity swarm is found on disk,
    /// expose a simulated `swarm:antigravity-demo` pod (useful for `--mock` demos).
    /// Real on-disk Antigravity swarms always take precedence when present.
    pub fn with_mock_swarm_fallback(self, enabled: bool) -> Self {
        self.mock_swarm_fallback.store(enabled, Ordering::Relaxed);
        self
    }

    /// Enable or disable Antigravity swarm pod discovery at runtime.
    pub fn set_swarm_enabled(&self, enabled: bool) {
        self.swarm_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Whether Antigravity swarm pod discovery is currently enabled.
    pub fn swarm_enabled(&self) -> bool {
        self.swarm_enabled.load(Ordering::Relaxed)
            && (self.swarm.is_some() || self.mock_swarm_fallback.load(Ordering::Relaxed))
    }

    /// Current count of active Antigravity swarm workers exposed by this adapter.
    pub fn swarm_agent_count(&self) -> usize {
        if !self.swarm_enabled() {
            return 0;
        }
        let (_, swarm_sessions) = self.poll_swarm_layer();
        swarm_sessions.len()
    }

    /// Borrow the underlying primary `HerdrAdapter`.
    pub fn primary(&self) -> &dyn HerdrAdapter {
        self.primary.as_ref()
    }

    /// Borrow the optional `AntigravitySwarmMonitor`.
    pub fn swarm_monitor(&self) -> Option<&AntigravitySwarmMonitor> {
        self.swarm.as_ref()
    }

    fn poll_swarm_layer(&self) -> (Vec<HostInfo>, Vec<AgentSession>) {
        if !self.swarm_enabled() {
            return (Vec::new(), Vec::new());
        }
        if let Some(monitor) = &self.swarm {
            let (hosts, sessions) = monitor.poll();
            if !sessions.is_empty() {
                return (hosts, sessions);
            }
        }
        if self.mock_swarm_fallback.load(Ordering::Relaxed) {
            let (host, sessions) = sample_mock_swarm_pod();
            return (vec![host], sessions);
        }
        (Vec::new(), Vec::new())
    }

    fn merge_hosts(&self, primary_hosts: Vec<HostInfo>, swarm_hosts: Vec<HostInfo>) -> Vec<HostInfo> {
        let mut merged = primary_hosts;
        let mut seen: HashSet<String> = merged.iter().map(|h| h.name.clone()).collect();
        for host in swarm_hosts {
            if seen.insert(host.name.clone()) {
                merged.push(host);
            } else if let Some(existing) = merged.iter_mut().find(|h| h.name == host.name) {
                existing.agent_count += host.agent_count;
            }
        }
        merged
    }
}

impl HerdrAdapter for CompositeAdapter {
    fn mode_name(&self) -> &'static str {
        self.primary.mode_name()
    }

    fn status(&self) -> AdapterStatus {
        self.primary.status()
    }

    fn poll_sessions(&self) -> Vec<AgentSession> {
        let primary_hosts = self.primary.hosts();
        let mut sessions = self.primary.poll_sessions();
        let (swarm_hosts, swarm_sessions) = self.poll_swarm_layer();

        if swarm_sessions.is_empty() {
            return sessions;
        }

        let mut next_number = sessions.iter().map(|s| s.agent_number).max().unwrap_or(0);
        for mut worker in swarm_sessions {
            next_number += 1;
            worker.agent_number = next_number;
            worker.display_name = AgentSession::format_display_name(next_number, &worker.codename);
            sessions.push(worker);
        }

        let merged_hosts = self.merge_hosts(primary_hosts, swarm_hosts);
        let layout = OfficeLayout::build_for_host_infos(&merged_hosts);
        layout.assign_cubicle_slots(&mut sessions);
        sessions.sort_by_key(|s| s.cubicle_slot);
        sessions
    }

    fn hosts(&self) -> Vec<HostInfo> {
        let primary_hosts = self.primary.hosts();
        let (swarm_hosts, _) = self.poll_swarm_layer();
        self.merge_hosts(primary_hosts, swarm_hosts)
    }

    fn tick(&self, dt_secs: f32) {
        self.primary.tick(dt_secs);
    }

    fn read_terminal(&self, terminal_id: &str, lines: usize) -> Result<TerminalSnapshot> {
        if is_swarm_agent_id(terminal_id) {
            if let Some(monitor) = &self.swarm
                && let Ok(snap) = monitor.read_worker_feed(terminal_id, lines)
            {
                return Ok(snap);
            }
            if self.mock_swarm_fallback.load(Ordering::Relaxed) {
                return read_mock_swarm_feed(terminal_id, lines);
            }
            return Err(anyhow!(
                "Antigravity swarm worker '{terminal_id}' is no longer active"
            ));
        }
        self.primary.read_terminal(terminal_id, lines)
    }

    fn send_text(&self, terminal_id: &str, text: &str, force: bool) -> Result<SendOutcome> {
        if is_swarm_agent_id(terminal_id) {
            if let Some(monitor) = &self.swarm
                && let Ok(outcome) = monitor.send_to_worker(terminal_id, text, force)
            {
                return Ok(outcome);
            }
            if self.mock_swarm_fallback.load(Ordering::Relaxed) {
                return Ok(mock_swarm_read_only_send(terminal_id));
            }
            return Err(anyhow!(
                "Antigravity swarm worker '{terminal_id}' is no longer active"
            ));
        }
        self.primary.send_text(terminal_id, text, force)
    }

    fn interrupt(&self, terminal_id: &str) -> Result<String> {
        if is_swarm_agent_id(terminal_id) {
            if let Some(monitor) = &self.swarm
                && let Ok(msg) = monitor.interrupt_worker(terminal_id)
            {
                return Ok(msg);
            }
            if self.mock_swarm_fallback.load(Ordering::Relaxed) {
                return Ok(mock_swarm_read_only_interrupt());
            }
            return Err(anyhow!(
                "Antigravity swarm worker '{terminal_id}' is no longer active"
            ));
        }
        self.primary.interrupt(terminal_id)
    }

    fn spawn_terminal(
        &self,
        name: &str,
        command: &str,
        cwd: Option<&str>,
    ) -> Result<AgentSession> {
        self.spawn_terminal_on(name, command, cwd, None)
    }

    fn spawn_terminal_on(
        &self,
        name: &str,
        command: &str,
        cwd: Option<&str>,
        host: Option<&str>,
    ) -> Result<AgentSession> {
        if let Some(h) = host.map(str::trim).filter(|h| !h.is_empty())
            && is_swarm_host_name(h)
        {
            return Err(anyhow!(
                "Antigravity swarm pod '{h}' is observe-only; spawn new agents on a herdr-core host instead."
            ));
        }
        self.primary.spawn_terminal_on(name, command, cwd, host)
    }

    fn swarm_enabled(&self) -> bool {
        CompositeAdapter::swarm_enabled(self)
    }

    fn set_swarm_enabled(&self, enabled: bool) {
        CompositeAdapter::set_swarm_enabled(self, enabled);
    }

    fn swarm_agent_count(&self) -> usize {
        CompositeAdapter::swarm_agent_count(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ag_swarm::AntigravitySwarmConfig;
    use crate::mock::MockHerdrAdapter;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static COMPOSITE_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = COMPOSITE_TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mid-core-composite-{tag}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn composite_merges_mock_hosts_and_swarm_pod_with_open_cubicles_and_routing() {
        let tmp = TempDir::new("merge");
        let swarm_id = "abcd1234-96d5-41d0-af3f-43856a868e76";
        let swarm_dir = tmp
            .path
            .join(swarm_id)
            .join(".system_generated")
            .join("swarm");
        fs::create_dir_all(&swarm_dir).expect("create swarm dir");

        fs::write(
            swarm_dir.join("swarm.json"),
            format!(
                r#"{{"version":1,"backend":"local","swarm_id":"{swarm_id}","created_at":"2026-12-27T15:00:00Z"}}"#
            ),
        )
        .expect("write swarm.json");
        fs::write(
            swarm_dir.join("members.json"),
            r#"{
  "title": "Swarm Pod Test",
  "members": {
    "builder": {
      "conversation_id": "conv-builder",
      "role": "worker",
      "desired_state": "RUNNING",
      "phase": "RUNNING",
      "wake_mode": "working",
      "last_read_seq": 4,
      "killed": false,
      "model": "gemini-4-neon-high"
    },
    "reviewer": {
      "conversation_id": "conv-reviewer",
      "role": "worker",
      "desired_state": "RUNNING",
      "phase": "RUNNING",
      "wake_mode": "mentions",
      "last_read_seq": 4,
      "killed": false,
      "model": "gemini-4-neon-high"
    },
    "retired": {
      "conversation_id": "conv-retired",
      "role": "worker",
      "desired_state": "KILLED",
      "phase": "KILLED",
      "killed": true,
      "model": "gemini-4-neon-high"
    }
  }
}"#,
        )
        .expect("write members.json");
        fs::write(
            swarm_dir.join("plan.json"),
            r#"{"tasks":{"builder":"Implement CompositeAdapter","reviewer":"Audit integration"}}"#,
        )
        .expect("write plan.json");

        let monitor = AntigravitySwarmMonitor::new(AntigravitySwarmConfig::for_brain_dirs(vec![
            tmp.path.clone(),
        ]));
        let composite = CompositeAdapter::new(Box::new(MockHerdrAdapter::new("test")), Some(monitor));

        assert!(composite.swarm_enabled());
        assert_eq!(composite.swarm_agent_count(), 2);

        let hosts = composite.hosts();
        assert_eq!(hosts.len(), 4);
        assert_eq!(hosts[0].name, "alkonost");
        assert_eq!(hosts[1].name, "macbookpro");
        assert_eq!(hosts[2].name, "matrix");
        assert_eq!(hosts[3].name, "swarm:swarm-pod-test");
        assert!(hosts[3].is_local);
        assert_eq!(hosts[3].agent_count, 2);

        let sessions = composite.poll_sessions();
        assert_eq!(sessions.len(), 9); // 7 mock + 2 active swarm workers

        // Agent numbers must be unique and non-colliding.
        let unique_nums: HashSet<usize> = sessions.iter().map(|s| s.agent_number).collect();
        assert_eq!(unique_nums.len(), sessions.len());

        // OfficeLayout builds open-entrance cubicles for every host pod including the swarm pod.
        let layout = OfficeLayout::build_for_host_infos(&hosts);
        assert_eq!(layout.host_pods.len(), 4);
        for slot in &layout.cubicles {
            assert!(
                slot.entrance_width >= 1.1,
                "cubicle {} entrance width {} < 1.1m",
                slot.slot_index,
                slot.entrance_width
            );
        }
        for s in &sessions {
            let pod = layout
                .pod_for_cubicle(s.cubicle_slot)
                .expect("every session must sit in a valid pod");
            assert_eq!(pod.host_name, s.host);
        }

        // Routing: swarm worker IDs hit ANSI swarm feed; mock IDs hit MockHerdrAdapter.
        let swarm_snap = composite
            .read_terminal("ag-swarm/abcd1234/builder", 50)
            .expect("swarm worker feed");
        assert_eq!(swarm_snap.how, "ag-swarm-feed");
        assert!(swarm_snap.text.contains("BUILDER"));
        assert!(swarm_snap.text.contains("Implement CompositeAdapter"));

        let mock_snap = composite
            .read_terminal("mock-t1", 50)
            .expect("mock terminal snapshot");
        assert_eq!(mock_snap.how, "mock-screen");
        assert!(mock_snap.text.contains("PERMISSION REQUIRED"));

        // Send routing: swarm is read-only; primary mock accepts force send.
        let swarm_send = composite
            .send_text("ag-swarm/abcd1234/builder", "ping", true)
            .expect("read-only swarm send");
        assert!(!swarm_send.accepted);

        let mock_send = composite
            .send_text("mock-t1", "proceed", true)
            .expect("mock force send");
        assert!(mock_send.accepted);

        // Toggling swarm discovery off cleanly removes the swarm pod without touching primary hosts.
        composite.set_swarm_enabled(false);
        assert!(!composite.swarm_enabled());
        assert_eq!(composite.swarm_agent_count(), 0);
        assert_eq!(composite.hosts().len(), 3);
        assert_eq!(composite.poll_sessions().len(), 7);
    }

    #[test]
    fn composite_mock_swarm_fallback_activates_only_when_no_real_swarm_exists() {
        let empty = TempDir::new("empty");
        let monitor = AntigravitySwarmMonitor::new(AntigravitySwarmConfig::for_brain_dirs(vec![
            empty.path.clone(),
        ]));
        let composite = CompositeAdapter::new(Box::new(MockHerdrAdapter::new("demo")), Some(monitor))
            .with_mock_swarm_fallback(true);

        assert_eq!(composite.swarm_agent_count(), 3);
        let hosts = composite.hosts();
        assert_eq!(hosts.len(), 4);
        assert_eq!(hosts[3].name, "swarm:antigravity-demo");

        let feed = composite
            .read_terminal("ag-swarm/demo0001/researcher", 40)
            .expect("fallback mock swarm feed");
        assert_eq!(feed.how, "ag-swarm-mock-feed");
        assert!(feed.text.contains("RESEARCHER"));
    }

    #[test]
    fn composite_spawn_terminal_on_rejects_swarm_host_and_forwards_non_swarm() {
        let empty = TempDir::new("spawn-on");
        let monitor = AntigravitySwarmMonitor::new(AntigravitySwarmConfig::for_brain_dirs(vec![
            empty.path.clone(),
        ]));
        let composite = CompositeAdapter::new(Box::new(MockHerdrAdapter::new("demo")), Some(monitor))
            .with_mock_swarm_fallback(true);

        // Swarm hosts are observe-only and must be rejected.
        let swarm_err = composite
            .spawn_terminal_on("worker-1", "sh", None, Some("swarm:antigravity-demo"))
            .expect_err("spawning onto swarm pod should fail");
        assert!(
            swarm_err.to_string().contains("observe-only"),
            "unexpected error: {swarm_err}"
        );
        let ag_err = composite
            .spawn_terminal_on("worker-1", "sh", None, Some("ag-swarm"))
            .expect_err("spawning onto ag-swarm should fail");
        assert!(ag_err.to_string().contains("observe-only"));

        // Non-swarm remote host forwards cleanly to primary adapter.
        let spawned = composite
            .spawn_terminal_on("remote-agent", "bash", None, Some("matrix"))
            .expect("spawn on matrix host");
        assert_eq!(spawned.host, "matrix");
        assert!(!spawned.is_local_host);
        assert_eq!(spawned.codename, "REMOTE_AGENT");
    }
}
