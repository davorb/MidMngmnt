use crate::adapter::HerdrAdapter;
use crate::dialogue;
use crate::model::{
    AdapterStatus, AgentSession, AgentSource, AgentState, HostInfo, SendOutcome, TerminalSnapshot,
};
use crate::office::OfficeLayout;
use anyhow::{Result, anyhow};
use std::collections::BTreeMap;
use std::sync::Mutex;

const MOCK_LOCAL_HOST: &str = "alkonost";
const MOCK_REMOTE_HOSTS: [&str; 2] = ["macbookpro", "matrix"];

struct MockAgent {
    session: AgentSession,
    log_lines: Vec<String>,
    work_timer: f32,
    nudge_count: usize,
}

/// Deterministic, lively simulated workforce spanning 3 realistic machines
/// (`alkonost` local, `macbookpro` remote, `matrix` remote) so MidMngmnt runs
/// immediately even without an active `herdr-core` daemon attached.
pub struct MockHerdrAdapter {
    reason: String,
    inner: Mutex<MockInner>,
}

struct MockInner {
    agents: Vec<MockAgent>,
    next_id: usize,
    elapsed: f32,
}

impl MockInner {
    fn hosts(&self) -> Vec<HostInfo> {
        let mut counts: BTreeMap<&str, (bool, usize)> = BTreeMap::new();
        for a in &self.agents {
            let entry = counts
                .entry(a.session.host.as_str())
                .or_insert((a.session.is_local_host, 0));
            entry.0 |= a.session.is_local_host;
            entry.1 += 1;
        }

        let mut list = vec![HostInfo {
            name: MOCK_LOCAL_HOST.to_string(),
            is_local: true,
            connected: true,
            agent_count: counts.remove(MOCK_LOCAL_HOST).map(|v| v.1).unwrap_or(0),
        }];
        for remote in MOCK_REMOTE_HOSTS {
            list.push(HostInfo {
                name: remote.to_string(),
                is_local: false,
                connected: true,
                agent_count: counts.remove(remote).map(|v| v.1).unwrap_or(0),
            });
        }
        for (extra_host, (is_local, count)) in counts {
            list.push(HostInfo {
                name: extra_host.to_string(),
                is_local,
                connected: true,
                agent_count: count,
            });
        }
        list
    }

    fn sync_cubicle_slots(&mut self) {
        let hosts = self.hosts();
        let layout = OfficeLayout::build_for_host_infos(&hosts);
        let mut sessions: Vec<AgentSession> =
            self.agents.iter().map(|a| a.session.clone()).collect();
        layout.assign_cubicle_slots(&mut sessions);
        for (agent, updated) in self.agents.iter_mut().zip(sessions) {
            agent.session.cubicle_slot = updated.cubicle_slot;
        }
    }
}

impl MockHerdrAdapter {
    pub fn new(reason: impl Into<String>) -> Self {
        let agents = vec![
            // --- Local host: alkonost (3 agents: CLAUDE_CODE [blocked], REVIEWER [working], QA_CLERK [idle]) ---
            Self::make_agent(
                "mock-t1",
                MOCK_LOCAL_HOST,
                true,
                1,
                "CLAUDE_CODE",
                AgentState::Blocked,
                Some("blocked"),
                "Awaiting approval: run `cargo test --workspace` on staging db",
                Some("permission"),
                Some(64),
                "/home/davor/Work/payments-api",
                "claude",
                0,
                101,
                vec![
                    "$ claude --workspace /home/davor/Work/payments-api",
                    "● Analyzing src/ledger/reconcile.rs (412 lines)",
                    "● Patched race condition in batch_settlement()",
                    "● Ran `cargo check` -> 0 errors, 0 warnings",
                    "[!] PERMISSION REQUIRED: Execute `cargo test --test settlement_e2e`?",
                    "  [Y] Allow once   [A] Always allow   [N] Reject",
                    "  Status: BLOCKED (waiting for middle-management authorization)",
                ],
            ),
            Self::make_agent(
                "mock-t2",
                MOCK_LOCAL_HOST,
                true,
                2,
                "REVIEWER",
                AgentState::Working,
                Some("working"),
                "Auditing PR #418 memory safety & lock ordering",
                None,
                Some(81),
                "/home/davor/Work/herdr-core",
                "claude",
                1,
                404,
                vec![
                    "$ hc run reviewer \"Audit PR #418\"",
                    "[reviewer] Inspecting diff: 7 files changed (+284, -91)",
                    "[reviewer] Checking Mutex lock acquisition order in holder.rs...",
                    "[reviewer] Flagged potential dead-lock on shutdown path line 319",
                    "[reviewer] Drafting deadpan review comments...",
                ],
            ),
            Self::make_agent(
                "mock-t3",
                MOCK_LOCAL_HOST,
                true,
                3,
                "QA_CLERK",
                AgentState::Idle,
                Some("done"),
                "Nightly regression suite passed (128/128)",
                None,
                Some(100),
                "/home/davor/Work/qa-harness",
                "bash",
                2,
                606,
                vec![
                    "$ ./scripts/run-regressions.sh",
                    "Suite: protocol_v1 .......... PASS (44/44)",
                    "Suite: terminal_recovery .... PASS (32/32)",
                    "Suite: iso_office_layout .... PASS (52/52)",
                    "All 128 checks passed. Returning to idle compliance.",
                ],
            ),
            // --- Remote host: macbookpro (2 agents: CODEX [working], HELPER_01 [idle]) ---
            Self::make_agent(
                "macbookpro/mock-t4",
                "macbookpro",
                false,
                4,
                "CODEX",
                AgentState::Working,
                Some("working"),
                "Refactoring WebSocket backpressure queue (3/5 files)",
                None,
                Some(58),
                "/Users/davor/Work/realtime-sync",
                "codex",
                3,
                202,
                vec![
                    "$ codex --no-daemon \"Eliminate frame drops under burst load\"",
                    "[codex@macbookpro] Reading crates/sync/src/channel.rs...",
                    "[codex@macbookpro] Replacing unbounded mpsc with bounded ring buffer (cap=2048)",
                    "[codex@macbookpro] Running `cargo test -p sync-engine`...",
                    "running 14 tests",
                    "test channel::burst_recovery ... ok",
                    "test channel::backpressure_drop_oldest ... running",
                ],
            ),
            Self::make_agent(
                "macbookpro/mock-t5",
                "macbookpro",
                false,
                5,
                "HELPER_01",
                AgentState::Idle,
                Some("idle"),
                "Ready for assignment. Last task completed in 42s.",
                None,
                None,
                "/Users/davor/Work/MidMngmnt",
                "pi",
                4,
                303,
                vec![
                    "$ pi --role helper",
                    "[helper_01@macbookpro] Finished auditing Clippy warnings across 9 crates.",
                    "[helper_01@macbookpro] All checks green. Standing by for next directive.",
                    "> _",
                ],
            ),
            // --- Remote host: matrix (2 agents: BUILD_BOT [working], TRAINER [working]) ---
            Self::make_agent(
                "matrix/mock-t6",
                "matrix",
                false,
                6,
                "BUILD_BOT",
                AgentState::Working,
                Some("working"),
                "Compiling release artifacts & shader validation",
                None,
                Some(43),
                "/srv/builds/render-core",
                "cargo",
                5,
                505,
                vec![
                    "$ cargo build --release --all-targets",
                    "   Compiling wgpu-hal v30.0.1",
                    "   Compiling mid-core v1.0.0",
                    "   Compiling mid-voice v1.0.0",
                    "   Validating WGSL fluorescent_office.wgsl ... OK",
                ],
            ),
            Self::make_agent(
                "matrix/mock-t7",
                "matrix",
                false,
                7,
                "TRAINER",
                AgentState::Working,
                Some("working"),
                "Epoch 14/20 eval checkpointing on 4xGPU worker",
                None,
                Some(72),
                "/srv/ml/policy-eval",
                "python",
                6,
                707,
                vec![
                    "$ torchrun --nproc_per_node=4 train_policy.py --cfg prod.yaml",
                    "[trainer@matrix] Epoch 13/20 | loss=0.1482 | pass@1=89.4% | gpu=94%",
                    "[trainer@matrix] Epoch 14/20 | step 420/600 | loss=0.1319 | lr=2.4e-5",
                    "[trainer@matrix] Saving sharded checkpoint -> checkpoints/ep14.pt ...",
                ],
            ),
        ];

        let mut inner = MockInner {
            agents,
            next_id: 8,
            elapsed: 0.0,
        };
        inner.sync_cubicle_slots();

        Self {
            reason: reason.into(),
            inner: Mutex::new(inner),
        }
    }

    /// Construct a mock office that also includes a simulated Antigravity swarm pod
    /// (`swarm:antigravity`) for offline demos when no live Antigravity swarm is running.
    pub fn with_mock_swarm_workers(reason: impl Into<String>) -> Self {
        let adapter = Self::new(reason);
        {
            let mut guard = adapter.inner.lock().unwrap();
            let swarm_host = "swarm:antigravity";
            let swarm_title = "Antigravity Demo Swarm";

            let mock_swarm_specs = [
                (
                    "ag-swarm/demo0001/coordinator",
                    "COORDINATOR",
                    "coordinator",
                    AgentState::Idle,
                    "waiting",
                    "Coordinating simulated Antigravity swarm workers",
                    "gemini-4-neon-high",
                    "demo-conv-coord",
                    801u32,
                    vec![
                        "\x1b[1;38;2;186;140;255m┌─ ANTIGRAVITY SWARM // COORDINATOR ─────────────────────────────────────┐\x1b[0m",
                        "\x1b[38;2;170;190;210m│ Swarm: Antigravity Demo Swarm (demo0001)   Model: gemini-4-neon-high   │\x1b[0m",
                        "\x1b[38;2;170;190;210m│ State: [WAITING]   Role: coordinator   Mode: observe-only (mock demo)  │\x1b[0m",
                        "\x1b[1;38;2;186;140;255m└────────────────────────────────────────────────────────────────────────┘\x1b[0m",
                        "",
                        "\x1b[1;38;2;120;210;255m▸ RECENT BOARD POSTS\x1b[0m",
                        "  #1 [15:00:01] coordinator [brief]: Assigned @researcher and @verifier.",
                        "  #2 [15:02:14] researcher: Scanning workspace layout and protocol schema.",
                        "",
                        "\x1b[2mOBSERVE-ONLY // Steer Antigravity swarm workers via coordinator chat.\x1b[0m",
                    ],
                ),
                (
                    "ag-swarm/demo0001/researcher",
                    "RESEARCHER",
                    "worker",
                    AgentState::Working,
                    "working",
                    "Investigating distributed swarm telemetry & ANSI feeds",
                    "gemini-4-neon-high",
                    "demo-conv-researcher",
                    802u32,
                    vec![
                        "\x1b[1;38;2;186;140;255m┌─ ANTIGRAVITY SWARM // RESEARCHER ──────────────────────────────────────┐\x1b[0m",
                        "\x1b[38;2;170;190;210m│ Swarm: Antigravity Demo Swarm (demo0001)   Model: gemini-4-neon-high   │\x1b[0m",
                        "\x1b[38;2;120;240;160m│ State: [WORKING]   Role: worker   Mode: observe-only (mock demo)       │\x1b[0m",
                        "\x1b[1;38;2;186;140;255m└────────────────────────────────────────────────────────────────────────┘\x1b[0m",
                        "",
                        "\x1b[1;38;2;120;210;255m▸ ASSIGNED TASK (plan.json)\x1b[0m",
                        "  Investigating distributed swarm telemetry & ANSI feeds",
                        "",
                        "\x1b[1;38;2;120;210;255m▸ TRANSCRIPT ACTIVITY\x1b[0m",
                        "  step #4  tools: read_file, run_command  (parsing swarm metadata)",
                        "  step #5  tools: write_file              (building CompositeAdapter)",
                        "",
                        "\x1b[2mOBSERVE-ONLY // Steer Antigravity swarm workers via coordinator chat.\x1b[0m",
                    ],
                ),
                (
                    "ag-swarm/demo0001/verifier",
                    "VERIFIER",
                    "worker",
                    AgentState::Idle,
                    "waiting",
                    "Standing by to run verification suite on researcher handoff",
                    "gemini-4-neon-high",
                    "demo-conv-verifier",
                    803u32,
                    vec![
                        "\x1b[1;38;2;186;140;255m┌─ ANTIGRAVITY SWARM // VERIFIER ────────────────────────────────────────┐\x1b[0m",
                        "\x1b[38;2;170;190;210m│ Swarm: Antigravity Demo Swarm (demo0001)   Model: gemini-4-neon-high   │\x1b[0m",
                        "\x1b[38;2;170;190;210m│ State: [WAITING]   Role: worker   Mode: observe-only (mock demo)       │\x1b[0m",
                        "\x1b[1;38;2;186;140;255m└────────────────────────────────────────────────────────────────────────┘\x1b[0m",
                        "",
                        "\x1b[1;38;2;120;210;255m▸ ASSIGNED TASK (plan.json)\x1b[0m",
                        "  Standing by to run verification suite on researcher handoff",
                        "",
                        "\x1b[2mOBSERVE-ONLY // Steer Antigravity swarm workers via coordinator chat.\x1b[0m",
                    ],
                ),
            ];

            for (id, codename, role, state, raw_status, status_msg, model, conv_id, seed, lines) in
                mock_swarm_specs
            {
                let num = guard.next_id;
                guard.next_id += 1;
                let mut agent = Self::make_agent(
                    id,
                    swarm_host,
                    true,
                    num,
                    codename,
                    state,
                    Some(raw_status),
                    status_msg,
                    None,
                    None,
                    "ag-swarm/demo0001",
                    model,
                    usize::MAX,
                    seed,
                    lines,
                );
                agent.session.source = AgentSource::AntigravitySwarm {
                    swarm_title: swarm_title.to_string(),
                    conversation_id: conv_id.to_string(),
                    model: model.to_string(),
                };
                agent.session.title = format!("{codename} [{role}] // {swarm_title}");
                agent
                    .session
                    .labels
                    .insert("source".to_string(), "antigravity-swarm".to_string());
                agent
                    .session
                    .labels
                    .insert("role".to_string(), role.to_string());
                agent
                    .session
                    .labels
                    .insert("model".to_string(), model.to_string());
                guard.agents.push(agent);
            }
            guard.sync_cubicle_slots();
        }
        adapter
    }

    #[allow(clippy::too_many_arguments)]
    fn make_agent(
        id: &str,
        host: &str,
        is_local_host: bool,
        agent_number: usize,
        codename: &str,
        state: AgentState,
        raw_status: Option<&str>,
        status_msg: &str,
        blocked_kind: Option<&str>,
        progress: Option<u8>,
        cwd: &str,
        foreground_app: &str,
        cubicle_slot: usize,
        appearance_seed: u32,
        log_lines: Vec<&str>,
    ) -> MockAgent {
        let mut labels = BTreeMap::new();
        labels.insert("mode".to_string(), "mock".to_string());
        labels.insert("host".to_string(), host.to_string());
        labels.insert("dept".to_string(), "macrodata-coding".to_string());
        MockAgent {
            session: AgentSession {
                id: id.to_string(),
                host: host.to_string(),
                is_local_host,
                agent_number,
                codename: codename.to_string(),
                display_name: AgentSession::format_display_name(agent_number, codename),
                state,
                raw_status: raw_status.map(str::to_string),
                status_msg: status_msg.to_string(),
                blocked_kind: blocked_kind.map(str::to_string),
                progress,
                cwd: cwd.to_string(),
                foreground_app: foreground_app.to_string(),
                title: format!("{codename}@{host} // {cwd}"),
                turn: 1,
                cubicle_slot,
                labels,
                appearance_seed,
                source: AgentSource::Mock,
            },
            log_lines: log_lines.into_iter().map(str::to_string).collect(),
            work_timer: 0.0,
            nudge_count: 0,
        }
    }
}

impl HerdrAdapter for MockHerdrAdapter {
    fn mode_name(&self) -> &'static str {
        "mock"
    }

    fn status(&self) -> AdapterStatus {
        AdapterStatus::MockMode {
            reason: self.reason.clone(),
        }
    }

    fn poll_sessions(&self) -> Vec<AgentSession> {
        let guard = self.inner.lock().unwrap();
        guard.agents.iter().map(|a| a.session.clone()).collect()
    }

    fn hosts(&self) -> Vec<HostInfo> {
        let guard = self.inner.lock().unwrap();
        guard.hosts()
    }

    fn tick(&self, dt_secs: f32) {
        let mut guard = self.inner.lock().unwrap();
        guard.elapsed += dt_secs;
        let tick_num = (guard.elapsed * 0.5) as usize;
        for agent in &mut guard.agents {
            if agent.session.state == AgentState::Working {
                agent.work_timer += dt_secs;
                if agent.work_timer >= 4.5 {
                    agent.work_timer = 0.0;
                    if let Some(p) = agent.session.progress.as_mut() {
                        *p = (*p + 4).min(99);
                    }
                    let progress_str = agent
                        .session
                        .progress
                        .map(|p| format!("{p}%"))
                        .unwrap_or_else(|| "active".to_string());
                    agent.log_lines.push(format!(
                        "[{}@{}] Processing chunk #{} (progress: {})",
                        agent.session.codename.to_lowercase(),
                        agent.session.host,
                        tick_num + agent.session.turn as usize,
                        progress_str
                    ));
                    if agent.log_lines.len() > 80 {
                        agent.log_lines.remove(0);
                    }
                }
            }
        }
    }

    fn read_terminal(&self, terminal_id: &str, lines: usize) -> Result<TerminalSnapshot> {
        let guard = self.inner.lock().unwrap();
        let agent = guard
            .agents
            .iter()
            .find(|a| a.session.id == terminal_id)
            .ok_or_else(|| anyhow!("Terminal '{terminal_id}' not found in mock office"))?;
        let keep = lines.max(20);
        let start = agent.log_lines.len().saturating_sub(keep);
        Ok(TerminalSnapshot {
            terminal_id: terminal_id.to_string(),
            text: agent.log_lines[start..].join("\n"),
            complete: true,
            how: "mock-screen".to_string(),
        })
    }

    fn send_text(&self, terminal_id: &str, text: &str, force: bool) -> Result<SendOutcome> {
        let mut guard = self.inner.lock().unwrap();
        let agent = guard
            .agents
            .iter_mut()
            .find(|a| a.session.id == terminal_id)
            .ok_or_else(|| anyhow!("Terminal '{terminal_id}' not found"))?;

        if agent.session.state == AgentState::Blocked && !force {
            return Ok(SendOutcome {
                terminal_id: terminal_id.to_string(),
                accepted: false,
                turn: agent.session.turn,
                status: agent.session.raw_status.clone(),
                message: format!(
                    "{} is BLOCKED on a permission prompt. Use Force Send [F] or Inspect [E] to clear.",
                    agent.session.codename
                ),
            });
        }

        agent.nudge_count += 1;
        agent.session.turn += 1;
        agent.log_lines.push(format!("$ [MANAGER]: {text}"));

        // React realistically to manager input.
        if agent.session.state == AgentState::Blocked && force {
            agent.session.state = AgentState::Working;
            agent.session.raw_status = Some("working".to_string());
            agent.session.blocked_kind = None;
            agent.session.status_msg = "Managerial override received; resuming execution.".to_string();
            agent.log_lines.push(
                "[override] Managerial clearance accepted. Resuming test suite...".to_string(),
            );
        } else if agent.session.state == AgentState::Idle {
            agent.session.state = AgentState::Working;
            agent.session.raw_status = Some("working".to_string());
            agent.session.progress = Some(12);
            agent.session.status_msg = format!("Executing directive: {}", truncate(text, 48));
            agent.log_lines.push(format!(
                "[{}] {}",
                agent.session.codename.to_lowercase(),
                dialogue::format_task_ack(&agent.session.codename, text)
            ));
        } else {
            let reply = dialogue::pick_agent_reply(agent.session.state, agent.nudge_count);
            agent.log_lines.push(format!(
                "[{}] {}",
                agent.session.codename.to_lowercase(),
                reply
            ));
        }

        Ok(SendOutcome {
            terminal_id: terminal_id.to_string(),
            accepted: true,
            turn: agent.session.turn,
            status: agent.session.raw_status.clone(),
            message: format!("Delivered to {}", agent.session.display_name),
        })
    }

    fn interrupt(&self, terminal_id: &str) -> Result<String> {
        let mut guard = self.inner.lock().unwrap();
        let agent = guard
            .agents
            .iter_mut()
            .find(|a| a.session.id == terminal_id)
            .ok_or_else(|| anyhow!("Terminal '{terminal_id}' not found"))?;
        agent.session.state = AgentState::Idle;
        agent.session.raw_status = Some("idle".to_string());
        agent.session.status_msg = "Interrupted by management (ESC). Standing by.".to_string();
        agent.log_lines.push("^C [INTERRUPTED BY MIDDLE MANAGEMENT]".to_string());
        Ok(format!("Sent interrupt to {}", agent.session.display_name))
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
        let mut guard = self.inner.lock().unwrap();
        let num = guard.next_id;
        guard.next_id += 1;

        let target_host = host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or(MOCK_LOCAL_HOST);
        let is_local_host = target_host == MOCK_LOCAL_HOST;
        let id = if is_local_host {
            format!("mock-t{num}")
        } else {
            format!("{target_host}/mock-t{num}")
        };

        let trimmed_name = name.trim();
        let effective_name = if trimmed_name.is_empty() {
            format!("agent-{num:02}")
        } else {
            trimmed_name.to_string()
        };
        let codename = effective_name.to_ascii_uppercase().replace([' ', '-'], "_");

        let effective_cmd = {
            let trimmed = command.trim();
            if trimmed.is_empty() { "sh" } else { trimmed }
        };
        let effective_cwd = cwd
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("/home/davor/Work/MidMngmnt");

        let agent = Self::make_agent(
            &id,
            target_host,
            is_local_host,
            num,
            &codename,
            AgentState::Working,
            Some("working"),
            &format!("Booted `{effective_cmd}`"),
            None,
            Some(5),
            effective_cwd,
            effective_cmd.split_whitespace().next().unwrap_or("sh"),
            usize::MAX,
            (num as u32) * 97 + 13,
            vec!["[system] Desk assigned by Middle Management."],
        );
        guard.agents.push(agent);
        guard.sync_cubicle_slots();
        let session = guard
            .agents
            .iter()
            .find(|a| a.session.id == id)
            .map(|a| a.session.clone())
            .ok_or_else(|| anyhow!("Spawned mock agent missing"))?;
        Ok(session)
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}...", &s[..max.saturating_sub(3)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_adapter_models_three_hosts_and_seven_agents_in_matching_pods() {
        let mock = MockHerdrAdapter::new("test");
        let hosts = mock.hosts();
        assert_eq!(hosts.len(), 3);
        assert_eq!(
            hosts[0],
            HostInfo {
                name: "alkonost".into(),
                is_local: true,
                connected: true,
                agent_count: 3,
            }
        );
        assert_eq!(
            hosts[1],
            HostInfo {
                name: "macbookpro".into(),
                is_local: false,
                connected: true,
                agent_count: 2,
            }
        );
        assert_eq!(
            hosts[2],
            HostInfo {
                name: "matrix".into(),
                is_local: false,
                connected: true,
                agent_count: 2,
            }
        );

        let sessions = mock.poll_sessions();
        assert_eq!(sessions.len(), 7);
        let layout = OfficeLayout::build_for_host_infos(&hosts);
        for s in &sessions {
            let pod = layout
                .pod_for_cubicle(s.cubicle_slot)
                .expect("valid cubicle pod");
            assert_eq!(pod.host_name, s.host);
            assert_eq!(pod.is_local, s.is_local_host);
        }

        // Spawning a new agent lands on local alkonost and keeps everyone in their host pod.
        let spawned = mock
            .spawn_terminal("helper-02", "sh", None)
            .expect("spawn mock agent");
        assert_eq!(spawned.host, "alkonost");
        assert!(spawned.is_local_host);

        let updated_hosts = mock.hosts();
        assert_eq!(updated_hosts[0].agent_count, 4);
        let updated_layout = OfficeLayout::build_for_host_infos(&updated_hosts);
        for s in mock.poll_sessions() {
            let pod = updated_layout
                .pod_for_cubicle(s.cubicle_slot)
                .expect("valid cubicle pod after spawn");
            assert_eq!(pod.host_name, s.host);
        }
    }

    #[test]
    fn mock_adapter_with_mock_swarm_workers_adds_swarm_pod() {
        let mock = MockHerdrAdapter::with_mock_swarm_workers("test-swarm");
        let hosts = mock.hosts();
        assert_eq!(hosts.len(), 4);
        assert_eq!(hosts[3].name, "swarm:antigravity");
        assert!(hosts[3].is_local);
        assert_eq!(hosts[3].agent_count, 3);

        let sessions = mock.poll_sessions();
        assert_eq!(sessions.len(), 10);
        assert_eq!(sessions.iter().filter(|s| s.is_swarm()).count(), 3);

        let layout = OfficeLayout::build_for_host_infos(&hosts);
        for s in &sessions {
            let pod = layout
                .pod_for_cubicle(s.cubicle_slot)
                .expect("valid pod for mock + swarm agent");
            assert_eq!(pod.host_name, s.host);
        }
    }

    #[test]
    fn mock_adapter_spawn_terminal_on_targets_local_remote_and_zero_agent_hosts() {
        let mock = MockHerdrAdapter::new("test-spawn-on");

        // Local spawn with explicit local host and empty name -> auto default name.
        let local_spawned = mock
            .spawn_terminal_on("  ", "sh", None, Some("alkonost"))
            .expect("spawn on local host");
        assert_eq!(local_spawned.host, "alkonost");
        assert!(local_spawned.is_local_host);
        assert!(local_spawned.id.starts_with("mock-t"));
        assert!(local_spawned.codename.starts_with("AGENT_"));

        // Remote spawn on existing remote host (`macbookpro`).
        let remote_spawned = mock
            .spawn_terminal_on("codex-2", "codex", Some("/Users/davor/app"), Some("macbookpro"))
            .expect("spawn on macbookpro");
        assert_eq!(remote_spawned.host, "macbookpro");
        assert!(!remote_spawned.is_local_host);
        assert!(remote_spawned.id.starts_with("macbookpro/mock-t"));
        assert_eq!(remote_spawned.codename, "CODEX_2");
        assert_eq!(remote_spawned.cwd, "/Users/davor/app");

        // Remove all agents from `macbookpro` to simulate a 0-agent host, then spawn onto it.
        {
            let mut guard = mock.inner.lock().unwrap();
            guard.agents.retain(|a| a.session.host != "macbookpro");
            guard.sync_cubicle_slots();
        }
        let hosts_before = mock.hosts();
        let mbp_before = hosts_before
            .iter()
            .find(|h| h.name == "macbookpro")
            .expect("macbookpro host must still exist with 0 agents");
        assert_eq!(mbp_before.agent_count, 0);

        let zero_host_spawned = mock
            .spawn_terminal_on("fresh-worker", "", None, Some("macbookpro"))
            .expect("spawn on 0-agent macbookpro");
        assert_eq!(zero_host_spawned.host, "macbookpro");
        assert!(!zero_host_spawned.is_local_host);
        assert_eq!(zero_host_spawned.codename, "FRESH_WORKER");

        let hosts_after = mock.hosts();
        let layout_after = OfficeLayout::build_for_host_infos(&hosts_after);
        let pod = layout_after
            .pod_for_cubicle(zero_host_spawned.cubicle_slot)
            .expect("spawned agent cubicle must belong to a pod");
        assert_eq!(pod.host_name, "macbookpro");
    }
}
