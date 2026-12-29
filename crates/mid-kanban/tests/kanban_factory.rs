use mid_kanban::cli::run_from_args;
use mid_kanban::{
    ActorKind, BoardService, BoardSnapshot, CardStatus, ConfigurableHarness,
    DEFAULT_IDLE_BLOCK_GRACE, DirectProcessLauncher, DispatchCommand, FactoryConfig,
    FactoryDispatcher, GateDecision, HarnessAdapter, HarnessConfig, HerdrLauncherConfig,
    HerdrSessionLauncher, KanbanError, LaunchedSession, NewCardRequest, PromptDelivery,
    ResourceProfile, ResourceSnapshot, SessionLauncher, SessionState, StaticResourceProbe,
    WorktreeManager, classify_herdr_terminal_get, classify_herdr_terminal_get_for_card,
    evaluate_resource_gate, now_epoch_secs,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("mid-kanban-{prefix}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn init_temp_git_repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "factory-test@example.com"]);
    run(&["config", "user.name", "Factory Test"]);
    std::fs::write(repo.join("README.md"), "# Test Repo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial commit"]);
    repo
}

fn test_config(dir: &Path) -> FactoryConfig {
    FactoryConfig::for_dir(dir.join("state"), "test-host-01")
}

#[test]
fn sqlite_pragmas_and_per_host_db_path() {
    let tmp = TempDir::new("pragmas");
    let cfg = test_config(tmp.path());
    assert!(
        cfg.db_path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .eq("kanban-test-host-01.db")
    );

    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let pragmas = svc.pragmas().unwrap();
    assert_eq!(pragmas.journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(pragmas.busy_timeout_ms, 5000);
    assert!(pragmas.foreign_keys);
}

#[test]
fn atomic_double_claim_prevention_across_threads() {
    let tmp = TempDir::new("contention");
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 1;

    let setup_svc =
        BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy())).unwrap();
    let card = setup_svc
        .create_card(
            NewCardRequest::new("Race Card", "Only one worker may claim", "/tmp"),
            &ActorKind::human("davor"),
        )
        .unwrap();

    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for idx in 0..threads {
        let cfg_t = cfg.clone();
        let card_id = card.id.clone();
        let barrier_t = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            // Each thread opens its own SQLite connection to exercise real BEGIN IMMEDIATE locking.
            let svc = BoardService::with_probe(cfg_t, Arc::new(StaticResourceProbe::healthy()))
                .unwrap();
            barrier_t.wait();
            let owner = format!("worker-{idx}");
            svc.claim_card(&card_id, &owner, &ActorKind::agent(&owner))
        }));
    }

    let mut successes = 0;
    let mut winners = Vec::new();
    for h in handles {
        match h.join().unwrap() {
            Ok(claimed) => {
                successes += 1;
                winners.push(claimed.lease_owner.unwrap());
            }
            Err(
                KanbanError::WipLimitReached { .. } | KanbanError::InvalidTransition { .. },
            ) => {}
            Err(other) => panic!("unexpected error during concurrent claim: {other}"),
        }
    }

    assert_eq!(successes, 1, "exactly one worker must win the atomic claim");
    assert_eq!(winners.len(), 1);
    let final_card = setup_svc.get_card(&card.id).unwrap();
    assert_eq!(final_card.status, CardStatus::InProgress);
    assert_eq!(final_card.lease_owner.as_deref(), Some(winners[0].as_str()));
}

#[test]
fn hybrid_wip_and_resource_gating() {
    let tmp = TempDir::new("resources");
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 2;
    cfg.max_cpu_pct = 85.0;
    cfg.min_free_ram_gb = 4.0;
    cfg.min_free_vram_gb = 1.0;

    // 1. No VRAM telemetry + card has est_vram_gb = None => gracefully skips VRAM and allows!
    let cpu_ok_no_gpu = ResourceSnapshot {
        cpu_pct: 40.0,
        free_ram_gb: 8.0,
        total_ram_gb: 16.0,
        free_vram_gb: None,
        total_vram_gb: None,
    };
    let light_profile = ResourceProfile::default();
    assert_eq!(
        evaluate_resource_gate(0, &light_profile, &cpu_ok_no_gpu, &cfg),
        GateDecision::Allow
    );

    // 2. Card explicitly requiring VRAM fails closed when VRAM is unavailable.
    let gpu_profile = ResourceProfile {
        weight: 1,
        est_ram_gb: Some(2.0),
        est_vram_gb: Some(6.0),
    };
    assert!(matches!(
        evaluate_resource_gate(0, &gpu_profile, &cpu_ok_no_gpu, &cfg),
        GateDecision::Deny(ref msg) if msg.contains("VRAM")
    ));

    // 3. Card requiring VRAM succeeds when free VRAM >= min_free_vram_gb + est_vram_gb.
    let gpu_ok = ResourceSnapshot {
        free_vram_gb: Some(7.5),
        total_vram_gb: Some(24.0),
        ..cpu_ok_no_gpu.clone()
    };
    assert_eq!(
        evaluate_resource_gate(0, &gpu_profile, &gpu_ok, &cfg),
        GateDecision::Allow
    );

    // 4. Insufficient VRAM denies.
    let gpu_low = ResourceSnapshot {
        free_vram_gb: Some(6.5), // needs 1.0 + 6.0 = 7.0
        total_vram_gb: Some(24.0),
        ..cpu_ok_no_gpu.clone()
    };
    assert!(matches!(
        evaluate_resource_gate(0, &gpu_profile, &gpu_low, &cfg),
        GateDecision::Deny(ref msg) if msg.contains("Free VRAM")
    ));

    // 5. High CPU denies even for light cards.
    let hot_cpu = ResourceSnapshot {
        cpu_pct: 92.0,
        ..gpu_ok.clone()
    };
    assert!(matches!(
        evaluate_resource_gate(0, &light_profile, &hot_cpu, &cfg),
        GateDecision::Deny(ref msg) if msg.contains("CPU")
    ));

    // 6. Low RAM denies (floor 4.0 + est 6.0 = 10.0 > 8.0).
    let heavy_ram = ResourceProfile {
        weight: 1,
        est_ram_gb: Some(6.0),
        est_vram_gb: None,
    };
    assert!(matches!(
        evaluate_resource_gate(0, &heavy_ram, &cpu_ok_no_gpu, &cfg),
        GateDecision::Deny(ref msg) if msg.contains("Free RAM")
    ));

    // 7. End-to-end claim_next skips GPU-blocked card and enforces hard max_wip=1.
    cfg.max_wip = 1;
    let svc = BoardService::with_probe(
        cfg,
        Arc::new(StaticResourceProbe::new(cpu_ok_no_gpu)),
    )
    .unwrap();

    let mut gpu_req = NewCardRequest::new("Train LoRA", "Needs GPU", "/tmp");
    gpu_req.resource_profile = gpu_profile;
    let gpu_card = svc.create_card(gpu_req, &ActorKind::human("davor")).unwrap();

    let cpu_card = svc
        .create_card(
            NewCardRequest::new("Refactor CLI", "CPU only", "/tmp"),
            &ActorKind::human("davor"),
        )
        .unwrap();

    let claimed = svc.claim_next("worker-a", &ActorKind::agent("worker-a")).unwrap();
    assert_eq!(claimed.id, cpu_card.id, "must skip VRAM-blocked card and claim eligible CPU card");
    assert_eq!(svc.get_card(&gpu_card.id).unwrap().status, CardStatus::Todo);

    // Second claim must hit hard WIP cap.
    let err = svc
        .claim_next("worker-b", &ActorKind::agent("worker-b"))
        .unwrap_err();
    assert!(matches!(err, KanbanError::WipLimitReached { active: 1, max_wip: 1 }));
}

#[test]
fn lease_expiration_retries_and_human_attention_cap() {
    let tmp = TempDir::new("leases");
    let mut cfg = test_config(tmp.path());
    cfg.lease_secs = 60;
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    let mut req = NewCardRequest::new("Flaky Job", "May stall", "/tmp");
    req.max_retries = Some(2);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    // Attempt 1 -> expires at t=1060 -> retry_count becomes 1 (<= 2) -> requeued to TODO
    svc.claim_card_at(Some(&card.id), "w1", &ActorKind::agent("w1"), 1000)
        .unwrap();
    let swept1 = svc.sweep_expired_leases_at(1065).unwrap();
    assert_eq!(swept1.len(), 1);
    assert_eq!(swept1[0].retry_count, 1);
    assert!(!swept1[0].needs_human_attention);
    let c1 = svc.get_card(&card.id).unwrap();
    assert_eq!(c1.status, CardStatus::Todo);
    assert_eq!(c1.retry_count, 1);
    assert!(!c1.needs_human_attention);

    // Attempt 2 -> heartbeat extends lease -> not swept at 2065, swept at 2125 -> retry_count = 2 (<= 2)
    svc.claim_card_at(Some(&card.id), "w2", &ActorKind::agent("w2"), 2000)
        .unwrap();
    svc.heartbeat_at(&card.id, "w2", 2050).unwrap();
    assert!(svc.sweep_expired_leases_at(2065).unwrap().is_empty());
    let swept2 = svc.sweep_expired_leases_at(2115).unwrap();
    assert_eq!(swept2.len(), 1);
    assert_eq!(swept2[0].retry_count, 2);
    assert!(!swept2[0].needs_human_attention);

    // Attempt 3 -> expires -> retry_count = 3 (> max_retries=2) -> needs_human_attention = true!
    svc.claim_card_at(Some(&card.id), "w3", &ActorKind::agent("w3"), 3000)
        .unwrap();
    let swept3 = svc.sweep_expired_leases_at(3065).unwrap();
    assert_eq!(swept3.len(), 1);
    assert_eq!(swept3[0].retry_count, 3);
    assert!(swept3[0].needs_human_attention);

    let c3 = svc.get_card(&card.id).unwrap();
    assert_eq!(c3.status, CardStatus::Todo);
    assert!(c3.needs_human_attention);
    assert!(c3.lease_owner.is_none());

    // Subsequent claim_next MUST NOT pick up cards needing human attention (no infinite loop!).
    assert!(matches!(
        svc.claim_next("w4", &ActorKind::agent("w4")),
        Err(KanbanError::NothingToClaim)
    ));

    // Human clears attention -> resets retry_count and makes it claimable again.
    let cleared = svc
        .clear_attention_and_requeue(&card.id, &ActorKind::human("davor"), Some("Fixed env"))
        .unwrap();
    assert!(!cleared.needs_human_attention);
    assert_eq!(cleared.retry_count, 0);
    assert!(svc.claim_next("w4", &ActorKind::agent("w4")).is_ok());
}

#[test]
fn human_only_review_approval_and_rejection_guards() {
    let tmp = TempDir::new("human-gate");
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    let card = svc
        .create_card(
            NewCardRequest::new("Auth Fix", "Fix token check", "/tmp"),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card.id, "worker-1", &ActorKind::agent("worker-1"))
        .unwrap();
    svc.submit_review(
        &card.id,
        &ActorKind::agent("worker-1"),
        "Implemented fix + tests",
        Some("factory/card-diff"),
    )
    .unwrap();

    // Agent & System MUST NOT approve IN_REVIEW -> DONE.
    let err_agent = svc
        .approve(&card.id, &ActorKind::agent("worker-1"), Some("lgtm"))
        .unwrap_err();
    assert!(matches!(err_agent, KanbanError::HumanApprovalRequired { .. }));

    let err_sys = svc
        .approve(&card.id, &ActorKind::system("auto"), None)
        .unwrap_err();
    assert!(matches!(err_sys, KanbanError::HumanApprovalRequired { .. }));

    // Agent MUST NOT reject either.
    let err_reject = svc
        .reject(&card.id, &ActorKind::agent("worker-1"), "nope", None)
        .unwrap_err();
    assert!(matches!(err_reject, KanbanError::HumanApprovalRequired { .. }));

    // Empty review note is rejected.
    let err_empty = svc
        .reject(&card.id, &ActorKind::human("davor"), "   ", None)
        .unwrap_err();
    assert!(matches!(err_empty, KanbanError::Validation(_)));

    // Card is still IN_REVIEW.
    assert_eq!(svc.get_card(&card.id).unwrap().status, CardStatus::InReview);

    // Human can approve IN_REVIEW -> DONE.
    let done = svc
        .approve(&card.id, &ActorKind::human("davor"), Some("Ship it"))
        .unwrap();
    assert_eq!(done.status, CardStatus::Done);
}

#[derive(Default)]
struct MockLauncherState {
    sessions: BTreeMap<String, SessionState>,
    outputs: BTreeMap<String, String>,
    followups: Vec<(String, String)>,
    launched_cmds: Vec<DispatchCommand>,
    next_id: usize,
}

#[derive(Clone, Default)]
struct MockSessionLauncher {
    state: Arc<Mutex<MockLauncherState>>,
}

impl MockSessionLauncher {
    fn set_state(&self, sid: &str, st: SessionState) {
        self.state.lock().unwrap().sessions.insert(sid.to_string(), st);
    }

    fn set_output(&self, sid: &str, output: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .outputs
            .insert(sid.to_string(), output.into());
    }

    fn followups(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().followups.clone()
    }

    fn launched_cmds(&self) -> Vec<DispatchCommand> {
        self.state.lock().unwrap().launched_cmds.clone()
    }
}

impl SessionLauncher for MockSessionLauncher {
    fn launch(
        &self,
        _session_name: &str,
        _card_id: &str,
        cmd: &DispatchCommand,
        _log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError> {
        let mut st = self.state.lock().unwrap();
        st.next_id += 1;
        let sid = format!("mock-t{}", st.next_id);
        st.sessions.insert(sid.clone(), SessionState::Running);
        st.launched_cmds.push(cmd.clone());
        Ok(LaunchedSession {
            herdr_session_id: Some(sid),
            harness_session_id: None,
            log_path: None,
        })
    }

    fn session_state(&self, console_session_id: &str) -> Result<SessionState, KanbanError> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .sessions
            .get(console_session_id)
            .cloned()
            .unwrap_or(SessionState::NotFound))
    }

    fn send_followup(&self, console_session_id: &str, message: &str) -> Result<bool, KanbanError> {
        let mut st = self.state.lock().unwrap();
        if !st
            .sessions
            .get(console_session_id)
            .is_some_and(SessionState::is_live)
        {
            return Ok(false);
        }
        st.followups
            .push((console_session_id.to_string(), message.to_string()));
        Ok(true)
    }

    fn terminate(&self, console_session_id: &str) -> Result<(), KanbanError> {
        self.state.lock().unwrap().sessions.insert(
            console_session_id.to_string(),
            SessionState::Exited { code: Some(137) },
        );
        Ok(())
    }

    fn read_output(
        &self,
        console_session_id: &str,
        _lines: usize,
    ) -> Result<Option<String>, KanbanError> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .outputs
            .get(console_session_id)
            .cloned())
    }
}

#[test]
fn context_preserving_reject_resume_and_history_fallback() {
    let tmp = TempDir::new("reject-resume");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("Build Parser", "Parse config files", repo.to_string_lossy());
    req.harness = Some("agy".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    // Dispatch card -> creates worktree & live console session mock-t1.
    let first = dispatcher.dispatch_card(&card.id, "worker-1").unwrap();
    let sid1 = first.session.herdr_session_id.clone().unwrap();
    assert_eq!(sid1, "mock-t1");
    let first_cmd = launcher.launched_cmds()[0].clone();
    let expected_wt = std::fs::canonicalize(&first.workdir).unwrap_or_else(|_| first.workdir.clone());
    let first_settings_idx = first_cmd
        .args
        .iter()
        .position(|a| a == "--settings")
        .expect("agy dispatch must pass --settings to auto-trust workspace");
    let first_settings: serde_json::Value =
        serde_json::from_str(&first_cmd.args[first_settings_idx + 1]).unwrap();
    assert!(
        first_settings["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(expected_wt.to_string_lossy().as_ref())),
        "dispatched agy command must auto-trust prepared worktree: {first_settings}"
    );

    // Link a harness conversation ID too.
    svc.set_session_ids(
        &card.id,
        None,
        Some(Some("conv-abc-123".into())),
        &ActorKind::system("harness"),
    )
    .unwrap();

    // Submit for review.
    svc.submit_review(&card.id, &ActorKind::agent("worker-1"), "Initial PR", None)
        .unwrap();

    // Case 1: Existing console session is STILL ALIVE -> reuses live session via follow-up!
    let res1 = dispatcher
        .reject_and_resume(
            &card.id,
            &ActorKind::human("davor"),
            "Add edge-case test for empty file",
            "worker-1",
        )
        .unwrap();
    assert!(res1.resumed);
    assert_eq!(res1.resume_strategy.as_deref(), Some("live_console_followup"));
    assert_eq!(launcher.followups().len(), 1);
    assert!(launcher.followups()[0].1.contains("Add edge-case test for empty file"));

    // Submit again, then mark console session dead -> should resume via `agy --resume conv-abc-123`!
    svc.submit_review(&card.id, &ActorKind::agent("worker-1"), "Added test", None)
        .unwrap();
    launcher.set_state(&sid1, SessionState::Exited { code: Some(0) });

    let res2 = dispatcher
        .reject_and_resume(
            &card.id,
            &ActorKind::human("davor"),
            "Rename function to parse_strict",
            "worker-1",
        )
        .unwrap();
    assert!(res2.resumed);
    assert_eq!(res2.resume_strategy.as_deref(), Some("harness_resume"));
    let cmds = launcher.launched_cmds();
    let resume_cmd = cmds.last().unwrap();
    assert_eq!(resume_cmd.program, "agy");
    assert!(resume_cmd.args.windows(2).any(|w| w == ["--resume", "conv-abc-123"]));
    let resume_settings_idx = resume_cmd
        .args
        .iter()
        .position(|a| a == "--settings")
        .expect("resumed agy command must also pass --settings to auto-trust workspace");
    let resume_settings: serde_json::Value =
        serde_json::from_str(&resume_cmd.args[resume_settings_idx + 1]).unwrap();
    assert!(
        resume_settings["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(expected_wt.to_string_lossy().as_ref())),
        "resumed agy command must auto-trust prepared worktree: {resume_settings}"
    );

    // Case 3: Submit again, kill session AND clear harness_session_id -> must fall back to fresh dispatch with full card_events history & log `resume_fallback`!
    let sid2 = res2.session.herdr_session_id.clone().unwrap();
    launcher.set_state(&sid2, SessionState::Exited { code: Some(1) });
    svc.set_session_ids(&card.id, None, Some(None), &ActorKind::system("harness"))
        .unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("worker-1"), "Renamed", None)
        .unwrap();

    let res3 = dispatcher
        .reject_and_resume(
            &card.id,
            &ActorKind::human("davor"),
            "Also handle UTF-8 BOM",
            "worker-1",
        )
        .unwrap();
    assert!(!res3.resumed);
    assert_eq!(res3.resume_strategy.as_deref(), Some("fresh_with_history"));

    let prompt_contents = std::fs::read_to_string(&res3.prompt_file).unwrap();
    assert!(prompt_contents.contains("Also handle UTF-8 BOM"));
    assert!(prompt_contents.contains("Add edge-case test for empty file"));
    assert!(prompt_contents.contains("Rename function to parse_strict"));
    assert!(prompt_contents.contains("## Card Event History"));

    let events = svc.list_card_events(&card.id).unwrap();
    assert!(events.iter().any(|e| e.event_type == "resume_fallback"));
}

#[test]
fn real_git_worktree_creation_reuse_no_worktree_and_explicit_cleanup() {
    let tmp = TempDir::new("worktree");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    assert!(!cfg.auto_cleanup_worktree_on_done);

    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    // 1. Card with use_worktree = true (default)
    let card = svc
        .create_card(
            NewCardRequest::new("Feature A", "Isolated branch", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    assert!(card.use_worktree);

    let wt1 = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w1"))
        .unwrap();
    assert!(wt1.exists());
    assert!(wt1.join(".git").exists());
    assert_ne!(wt1, repo);

    let updated = svc.get_card(&card.id).unwrap();
    assert_eq!(
        updated.branch_name.as_deref(),
        Some(WorktreeManager::branch_name_for(&card.id).as_str())
    );

    // Idempotent reuse on retry
    let wt2 = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w2"))
        .unwrap();
    assert_eq!(wt1, wt2);

    // Transition to DONE -> worktree remains intact because auto_cleanup_worktree_on_done = false
    svc.claim_card(&card.id, "w2", &ActorKind::agent("w2")).unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("w2"), "Ready", None)
        .unwrap();
    svc.approve(&card.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert!(wt1.exists(), "worktree should not be deleted automatically by default");

    // Explicit cleanup removes worktree cleanly
    let removed = svc
        .cleanup_worktree(&card.id, &ActorKind::human("davor"))
        .unwrap();
    assert!(removed);
    assert!(!wt1.exists());
    assert!(svc.get_card(&card.id).unwrap().worktree_path.is_none());

    // 2. Card with use_worktree = false executes directly in repo_path
    let mut direct_req =
        NewCardRequest::new("Hotfix", "Run directly in repo", repo.to_string_lossy());
    direct_req.use_worktree = Some(false);
    let direct_card = svc
        .create_card(direct_req, &ActorKind::human("davor"))
        .unwrap();
    let direct_dir = svc
        .prepare_workdir(&direct_card.id, &ActorKind::agent("w3"))
        .unwrap();
    assert_eq!(direct_dir, repo);
    assert!(svc.get_card(&direct_card.id).unwrap().worktree_path.is_none());
}

#[test]
fn direct_launcher_monitor_heartbeats_and_records_crash() {
    let tmp = TempDir::new("monitor");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.harnesses.insert(
        "crash-test".to_string(),
        HarnessConfig {
            name: "crash-test".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "sleep 0.15; exit 7".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(DirectProcessLauncher::new());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher);

    let mut req = NewCardRequest::new("Crashing Task", "Will exit 7", repo.to_string_lossy());
    req.harness = Some("crash-test".into());
    req.use_worktree = Some(false);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    let out = dispatcher.dispatch_card(&card.id, "worker-crash").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    let handle = dispatcher.spawn_monitor(
        card.id.clone(),
        "worker-crash".into(),
        sid,
        Some(Duration::from_millis(40)),
    );
    handle.wait().unwrap();

    let after = svc.get_card(&card.id).unwrap();
    assert_eq!(after.status, CardStatus::Todo);
    assert_eq!(after.retry_count, 1);

    let events = svc.list_card_events(&card.id).unwrap();
    // Routine host-side liveness checks must not spam `card_events` with `heartbeat` rows.
    assert!(
        !events.iter().any(|e| e.event_type == "heartbeat"),
        "expected no heartbeat event spam in card_events"
    );
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "execution_failed" && e.payload_json.contains("exit code 7"))
    );
}

#[test]
fn harness_presets_and_herdr_structured_params() {
    let cfg = FactoryConfig::default();
    let agy_cfg = cfg.harness_config("agy").expect("agy preset must exist");
    let agy = ConfigurableHarness::new(agy_cfg.clone());

    let card = mid_kanban::Card {
        id: "card-123456".into(),
        host_id: "alkonost".into(),
        title: "Test".into(),
        spec: "Do work".into(),
        repo_path: "/tmp/repo".into(),
        base_branch: "main".into(),
        status: CardStatus::InProgress,
        harness: "agy".into(),
        use_worktree: true,
        worktree_path: Some("/tmp/wt".into()),
        branch_name: Some("factory/card-123456".into()),
        resource_profile: ResourceProfile::default(),
        herdr_session_id: None,
        harness_session_id: None,
        lease_owner: Some("w1".into()),
        lease_expires_at: None,
        heartbeat_at: None,
        retry_count: 0,
        max_retries: 2,
        needs_human_attention: false,
        is_blocked: false,
        blocked_reason: None,
        blocked_kind: None,
        blocked_at: None,
        guardrails: mid_kanban::GuardrailOverrides::default(),
        telemetry: mid_kanban::CardTelemetry::default(),
        guardrail_kind: None,
        guardrail_reason: None,
        sort_order: 0,
        review_stage: mid_kanban::ReviewStage::None,
        reviewer_session_id: None,
        pre_review_rounds: 0,
        pre_review_summary: None,
        pending_review_summary: None,
        pending_review_diff_ref: None,
        verification_commands: None,
        pending_approval_actor: None,
        pending_approval_note: None,
        pending_approval_at: None,
        conflict_resolution_rounds: 0,
        is_epic: false,
        parent_epic_id: None,
        depends_on: Vec::new(),
        scope_hints: Vec::new(),
        branch_off_dep: false,
        planned_at: None,
        created_at: 0,
        updated_at: 0,
    };

    let start_cmd = agy
        .build_start_command(&card, Path::new("/tmp/wt"), Path::new("/tmp/p.md"), "PROMPT")
        .unwrap();
    assert_eq!(start_cmd.program, "agy");
    assert_eq!(
        start_cmd.args,
        vec![
            "--mode",
            "auto",
            "--dangerously-skip-permissions",
            "--settings",
            r#"{"trustedWorkspaces":["/tmp/wt"]}"#,
            "-i",
            "PROMPT"
        ]
    );

    let agy_resume = agy
        .build_resume_command(
            &card,
            Path::new("/tmp/wt"),
            "conv-1",
            Path::new("/tmp/p.md"),
            "PROMPT",
        )
        .unwrap()
        .expect("agy supports resume");
    assert_eq!(
        agy_resume.args,
        vec![
            "--mode",
            "auto",
            "--dangerously-skip-permissions",
            "--settings",
            r#"{"trustedWorkspaces":["/tmp/wt"]}"#,
            "--resume",
            "conv-1",
            "-i",
            "PROMPT"
        ]
    );

    let claude_cfg = cfg.harness_config("claude").expect("claude preset must exist");
    let claude = ConfigurableHarness::new(claude_cfg.clone());
    let claude_start = claude
        .build_start_command(&card, Path::new("/tmp/wt"), Path::new("/tmp/p.md"), "PROMPT")
        .unwrap();
    assert_eq!(claude_start.program, "claude");
    assert_eq!(
        claude_start.args,
        vec!["--permission-mode", "auto", "PROMPT"]
    );
    let claude_resume = claude
        .build_resume_command(
            &card,
            Path::new("/tmp/wt"),
            "sess-1",
            Path::new("/tmp/p.md"),
            "PROMPT",
        )
        .unwrap()
        .expect("claude supports resume");
    assert_eq!(
        claude_resume.args,
        vec!["--permission-mode", "auto", "--resume", "sess-1", "PROMPT"]
    );

    let codex_cfg = cfg.harness_config("codex").expect("codex preset must exist");
    let codex = ConfigurableHarness::new(codex_cfg.clone());
    let codex_start = codex
        .build_start_command(&card, Path::new("/tmp/wt"), Path::new("/tmp/p.md"), "PROMPT")
        .unwrap();
    assert_eq!(codex_start.program, "codex");
    assert_eq!(codex_start.args, vec!["exec", "--approve-for-me"]);
    assert_eq!(codex_start.stdin_file, Some(PathBuf::from("/tmp/p.md")));

    let params = HerdrSessionLauncher::build_terminal_run_params("factory-123456", &card.id, &start_cmd);
    assert_eq!(params["name"], "factory-123456");
    assert_eq!(params["cwd"], "/tmp/wt");
    assert_eq!(params["no_parent"], true);
    assert_eq!(params["outlive_parent"], true);
    assert_eq!(
        params["argv"],
        serde_json::json!([
            "agy",
            "--mode",
            "auto",
            "--dangerously-skip-permissions",
            "--settings",
            r#"{"trustedWorkspaces":["/tmp/wt"]}"#,
            "-i",
            "PROMPT"
        ])
    );
    assert_eq!(params["labels"]["mid_card_id"], "card-123456");

    // Verify JSON escaping for paths with spaces/quotes and canonicalization for symlinks.
    let special_dir = Path::new(r#"/tmp/wt "quoted" \dir"#);
    let special_cmd = agy
        .build_start_command(
            &card,
            special_dir,
            Path::new("/tmp/p.md"),
            "Prompt mentioning {agy_trust_settings}",
        )
        .unwrap();
    let settings_idx = special_cmd
        .args
        .iter()
        .position(|a| a == "--settings")
        .expect("agy args must include --settings");
    let parsed: serde_json::Value = serde_json::from_str(&special_cmd.args[settings_idx + 1])
        .expect("--settings value must be valid JSON");
    assert_eq!(
        parsed,
        serde_json::json!({ "trustedWorkspaces": [r#"/tmp/wt "quoted" \dir"#] })
    );
    assert_eq!(
        special_cmd.args.last().map(String::as_str),
        Some("Prompt mentioning {agy_trust_settings}")
    );

    #[cfg(unix)]
    {
        let tmp = TempDir::new("agy-trust-symlink");
        let real_wt = tmp.path().join("real wt");
        let link_wt = tmp.path().join("link-wt");
        std::fs::create_dir_all(&real_wt).unwrap();
        std::os::unix::fs::symlink(&real_wt, &link_wt).unwrap();

        let canonical_real = std::fs::canonicalize(&real_wt).unwrap();
        let sym_cmd = agy
            .build_start_command(&card, &link_wt, Path::new("/tmp/p.md"), "PROMPT")
            .unwrap();
        let sym_idx = sym_cmd
            .args
            .iter()
            .position(|a| a == "--settings")
            .expect("agy args must include --settings");
        let sym_parsed: serde_json::Value = serde_json::from_str(&sym_cmd.args[sym_idx + 1])
            .expect("symlink --settings must be valid JSON");
        let list = sym_parsed["trustedWorkspaces"]
            .as_array()
            .expect("trustedWorkspaces array");
        assert!(
            list.iter()
                .any(|v| v.as_str() == Some(canonical_real.to_string_lossy().as_ref())),
            "canonical workspace path must be trusted: {list:?}"
        );
        assert!(
            list.iter()
                .any(|v| v.as_str() == Some(link_wt.to_string_lossy().as_ref())),
            "raw symlink path must also be trusted: {list:?}"
        );
    }
}

#[test]
fn cli_end_to_end_board_commands_and_status_json() {
    let tmp = TempDir::new("cli");
    let state_dir = tmp.path().join("state");
    let repo = init_temp_git_repo(tmp.path());
    let state_s = state_dir.to_string_lossy().to_string();
    let repo_s = repo.to_string_lossy().to_string();

    // 1. Create
    let created_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "create",
        "--title",
        "CLI Task",
        "--spec",
        "Verify CLI flow",
        "--repo",
        &repo_s,
        "--json",
    ])
    .unwrap();
    let created: mid_kanban::Card = serde_json::from_str(&created_json).unwrap();
    assert_eq!(created.status, CardStatus::Todo);

    // 2. Claim
    run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "claim",
        &created.id,
        "--owner",
        "agent-cli",
    ])
    .unwrap();

    // 3. Heartbeat
    run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "heartbeat",
        &created.id,
        "--owner",
        "agent-cli",
    ])
    .unwrap();

    // 4. Review
    run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "review",
        &created.id,
        "--actor",
        "agent:agent-cli",
        "--summary",
        "Completed CLI verification",
    ])
    .unwrap();

    // 5. Agent approval attempt fails
    let agent_approve = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "approve",
        &created.id,
        "--actor",
        "agent:agent-cli",
    ]);
    assert!(agent_approve.is_err());

    // 6. Human approval succeeds
    run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "approve",
        &created.id,
        "--actor",
        "human:davor",
        "--note",
        "Verified",
    ])
    .unwrap();

    // 7. status --json parses cleanly as BoardSnapshot
    let status_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "status",
        "--json",
    ])
    .unwrap();
    let snap: BoardSnapshot = serde_json::from_str(&status_json).unwrap();
    assert_eq!(snap.host_id, "cli-box");
    assert_eq!(snap.summary.done, 1);
    assert_eq!(snap.cards.len(), 1);
    assert_eq!(snap.cards[0].status, CardStatus::Done);

    // 8. events --json returns full audit trail
    let events_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "cli-box",
        "board",
        "events",
        &created.id,
        "--json",
    ])
    .unwrap();
    let events: Vec<mid_kanban::CardEvent> = serde_json::from_str(&events_json).unwrap();
    assert!(events.len() >= 5);
}

#[test]
fn monitor_records_failure_on_exit_zero_without_transition_and_stops_cleanly_on_review() {
    let tmp = TempDir::new("monitor-exit0");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.harnesses.insert(
        "silent-exit0".to_string(),
        HarnessConfig {
            name: "silent-exit0".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "exit 0".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );
    cfg.harnesses.insert(
        "clean-worker".to_string(),
        HarnessConfig {
            name: "clean-worker".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "sleep 0.25".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(DirectProcessLauncher::new());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher);

    // 1. Exits 0 without transitioning card -> recorded as failure!
    let mut req1 = NewCardRequest::new("Silent Exit", "Exits 0 prematurely", repo.to_string_lossy());
    req1.harness = Some("silent-exit0".into());
    req1.use_worktree = Some(false);
    let c1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
    let out1 = dispatcher.dispatch_card(&c1.id, "w-silent").unwrap();
    let h1 = dispatcher.spawn_monitor(
        c1.id.clone(),
        "w-silent".into(),
        out1.session.herdr_session_id.unwrap(),
        Some(Duration::from_millis(25)),
    );
    h1.wait().unwrap();
    let after1 = svc.get_card(&c1.id).unwrap();
    assert_eq!(after1.status, CardStatus::Todo);
    assert_eq!(after1.retry_count, 1);

    // 2. Worker submits review while running -> monitor exits cleanly without failure!
    let mut req2 = NewCardRequest::new("Good Worker", "Submits review", repo.to_string_lossy());
    req2.harness = Some("clean-worker".into());
    req2.use_worktree = Some(false);
    let c2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let out2 = dispatcher.dispatch_card(&c2.id, "w-good").unwrap();
    let h2 = dispatcher.spawn_monitor(
        c2.id.clone(),
        "w-good".into(),
        out2.session.herdr_session_id.unwrap(),
        Some(Duration::from_millis(25)),
    );
    svc.submit_review(&c2.id, &ActorKind::agent("w-good"), "Done cleanly", None)
        .unwrap();
    h2.wait().unwrap();
    let after2 = svc.get_card(&c2.id).unwrap();
    assert_eq!(after2.status, CardStatus::InReview);
    assert_eq!(after2.retry_count, 0);
}

#[test]
fn auto_cleanup_worktree_on_done_respects_config_flag() {
    let tmp = TempDir::new("auto-cleanup");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.auto_cleanup_worktree_on_done = true;

    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let card = svc
        .create_card(
            NewCardRequest::new("Auto Clean", "Cleanup on DONE", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    let wt = svc.prepare_workdir(&card.id, &ActorKind::agent("w1")).unwrap();
    assert!(wt.exists());

    svc.claim_card(&card.id, "w1", &ActorKind::agent("w1")).unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("w1"), "Ready", None)
        .unwrap();
    let done = svc.approve(&card.id, &ActorKind::human("davor"), None).unwrap();
    assert_eq!(done.status, CardStatus::Done);
    assert!(done.worktree_path.is_none());
    assert!(!wt.exists());
}

#[test]
fn live_herdr_session_launcher_roundtrip_isolated() {
    let probe_cfg = HerdrLauncherConfig::default();
    let Ok(bin) = probe_cfg.resolve_binary() else {
        return; // Skip gracefully when herdr-core is not installed.
    };

    // Keep XDG_RUNTIME_DIR short to stay well under Linux's 108-byte Unix socket sun_path limit.
    let base = std::env::temp_dir().join(format!("mk-hc-{}", std::process::id()));
    for sub in ["s", "c", "d", "r"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let session_name = format!("mk-{}", std::process::id());
    let env_overrides = vec![
        ("XDG_STATE_HOME".into(), base.join("s").display().to_string()),
        ("XDG_CONFIG_HOME".into(), base.join("c").display().to_string()),
        ("XDG_DATA_HOME".into(), base.join("d").display().to_string()),
        ("XDG_RUNTIME_DIR".into(), base.join("r").display().to_string()),
        ("HC_SESSION".into(), session_name.clone()),
    ];

    let launcher = HerdrSessionLauncher::new(HerdrLauncherConfig {
        binary_path: Some(bin.clone()),
        session: Some(session_name),
        env_overrides: env_overrides.clone(),
        target_machine: None,
    });

    let cmd = DispatchCommand {
        program: "sh".into(),
        args: vec!["-c".into(), "echo factory-live; cat".into()],
        cwd: base.clone(),
        env: BTreeMap::new(),
        stdin_file: None,
    };

    let launched = launcher
        .launch("factory-live-test", "card-live", &cmd, &base.join("l.log"))
        .expect("launch structured herdr-core session");
    let sid = launched.herdr_session_id.expect("herdr address returned");
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);
    assert!(launcher.send_followup(&sid, "review-note-hello").unwrap());
    launcher.terminate(&sid).unwrap();

    // Stop only our isolated test herdr-core server.
    let mut stop_cmd = Command::new(&bin);
    stop_cmd.args(["server", "stop"]);
    for (k, v) in &env_overrides {
        stop_cmd.env(k, v);
    }
    let _ = stop_cmd.output();
    let _ = std::fs::remove_dir_all(&base);
}

struct FailingSessionLauncher;

impl SessionLauncher for FailingSessionLauncher {
    fn launch(
        &self,
        _session_name: &str,
        _card_id: &str,
        _cmd: &DispatchCommand,
        _log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError> {
        Err(KanbanError::Harness("simulated spawn failure".into()))
    }

    fn session_state(&self, _console_session_id: &str) -> Result<SessionState, KanbanError> {
        Ok(SessionState::NotFound)
    }

    fn send_followup(&self, _console_session_id: &str, _message: &str) -> Result<bool, KanbanError> {
        Ok(false)
    }

    fn terminate(&self, _console_session_id: &str) -> Result<(), KanbanError> {
        Ok(())
    }
}

#[test]
fn reject_and_resume_records_failure_and_frees_wip_on_launch_error() {
    let tmp = TempDir::new("reject-launch-fail");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 1;

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), Arc::new(FailingSessionLauncher));

    let card = svc
        .create_card(
            NewCardRequest::new("Broken Harness Card", "Should not strand WIP", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card.id, "w1", &ActorKind::agent("w1")).unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("w1"), "First pass", None)
        .unwrap();

    // Launch fails during reject_and_resume -> must return Err AND release IN_PROGRESS WIP slot!
    let err = dispatcher
        .reject_and_resume(
            &card.id,
            &ActorKind::human("davor"),
            "Needs extra validation",
            "w2",
        )
        .unwrap_err();
    assert!(matches!(err, KanbanError::Harness(_)));

    let after = svc.get_card(&card.id).unwrap();
    assert_eq!(after.status, CardStatus::Todo, "card must not be stranded in IN_PROGRESS");
    assert!(after.lease_owner.is_none());
    assert_eq!(after.retry_count, 1);

    let events = svc.list_card_events(&card.id).unwrap();
    assert!(events.iter().any(|e| e.event_type == "rejected"));
    assert!(events.iter().any(|e| e.event_type == "execution_failed"));

    // Confirm WIP slot is freed so another card can be claimed immediately.
    let card2 = svc
        .create_card(
            NewCardRequest::new("Next Card", "Can claim immediately", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    assert!(svc.claim_card(&card2.id, "w3", &ActorKind::agent("w3")).is_ok());
}

#[test]
fn approve_closes_active_session_and_records_audit_event() {
    let tmp = TempDir::new("approve-close-mock");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("Close On Done", "Verify session closure", repo.to_string_lossy());
    req.harness = Some("mock".into());
    req.use_worktree = Some(false);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    let dispatched = dispatcher.dispatch_card(&card.id, "worker-1").unwrap();
    let sid = dispatched.session.herdr_session_id.clone().unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    // Moving IN_PROGRESS -> IN_REVIEW must keep the session open for potential reject_and_resume.
    svc.submit_review(&card.id, &ActorKind::agent("worker-1"), "Ready for review", None)
        .unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    // Rejected non-human approval must NOT close the session.
    let err = dispatcher
        .approve(&card.id, &ActorKind::agent("worker-1"), None)
        .unwrap_err();
    assert!(matches!(err, KanbanError::HumanApprovalRequired { .. }));
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    // Human approval moves card to DONE and closes the session.
    let outcome = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), Some("Ship it"))
        .unwrap();
    assert_eq!(outcome.card.status, CardStatus::Done);
    assert_eq!(outcome.closed_session_id.as_deref(), Some(sid.as_str()));
    assert!(outcome.session_close_error.is_none());
    assert!(outcome.card.herdr_session_id.is_none());
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. }
    ));

    let events = svc.list_card_events(&card.id).unwrap();
    assert!(events.iter().any(|e| e.event_type == "approved"));
    assert!(events.iter().any(|e| {
        e.event_type == "session_closed"
            && e.payload_json.contains(&sid)
            && e.payload_json.contains("approved_done")
    }));
}

#[test]
fn approve_closes_real_direct_child_process() {
    let tmp = TempDir::new("approve-close-direct");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.harnesses.insert(
        "long-lived".to_string(),
        HarnessConfig {
            name: "long-lived".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(DirectProcessLauncher::new());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("Direct Sleep", "Kill on DONE", repo.to_string_lossy());
    req.harness = Some("long-lived".into());
    req.use_worktree = Some(false);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    let out = dispatcher.dispatch_card(&card.id, "w-direct").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    svc.submit_review(&card.id, &ActorKind::agent("w-direct"), "Done", None)
        .unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    let outcome = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(outcome.card.status, CardStatus::Done);
    assert_eq!(outcome.closed_session_id.as_deref(), Some(sid.as_str()));
    assert!(outcome.session_close_error.is_none());
    assert!(outcome.card.herdr_session_id.is_none());
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. }
    ));
}

struct TerminateErrorLauncher;

impl SessionLauncher for TerminateErrorLauncher {
    fn launch(
        &self,
        _session_name: &str,
        _card_id: &str,
        _cmd: &DispatchCommand,
        _log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError> {
        Ok(LaunchedSession {
            herdr_session_id: Some("t-offline".into()),
            harness_session_id: None,
            log_path: None,
        })
    }

    fn session_state(&self, _console_session_id: &str) -> Result<SessionState, KanbanError> {
        Ok(SessionState::Running)
    }

    fn send_followup(&self, _console_session_id: &str, _message: &str) -> Result<bool, KanbanError> {
        Ok(false)
    }

    fn terminate(&self, _console_session_id: &str) -> Result<(), KanbanError> {
        Err(KanbanError::Harness("herdr-core daemon offline".into()))
    }
}

#[test]
fn approve_persists_done_and_records_warning_when_session_close_fails() {
    let tmp = TempDir::new("approve-close-err");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), Arc::new(TerminateErrorLauncher));

    let mut req = NewCardRequest::new("Offline Close", "Still marks DONE", repo.to_string_lossy());
    req.harness = Some("mock".into());
    req.use_worktree = Some(false);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    let _ = dispatcher.dispatch_card(&card.id, "w-off").unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("w-off"), "Done", None)
        .unwrap();

    let outcome = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(outcome.card.status, CardStatus::Done);
    assert!(outcome.closed_session_id.is_none());
    assert!(
        outcome
            .session_close_error
            .as_deref()
            .is_some_and(|e| e.contains("daemon offline"))
    );

    let events = svc.list_card_events(&card.id).unwrap();
    assert!(events.iter().any(|e| e.event_type == "approved"));
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "session_close_failed" && e.payload_json.contains("daemon offline"))
    );
}

#[test]
fn sweep_reconciles_lingering_sessions_on_done_cards() {
    let tmp = TempDir::new("reconcile-done");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("External Approve", "Approved via service", repo.to_string_lossy());
    req.harness = Some("mock".into());
    req.use_worktree = Some(false);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    let out = dispatcher.dispatch_card(&card.id, "w-ext").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("w-ext"), "Ready", None)
        .unwrap();
    // Simulate approval bypassing dispatcher.approve
    svc.approve(&card.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    let _ = dispatcher.sweep_and_reconcile().unwrap();
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. }
    ));
    assert!(svc.get_card(&card.id).unwrap().herdr_session_id.is_none());
    let events = svc.list_card_events(&card.id).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "session_closed" && e.payload_json.contains("reconciled_done"))
    );
}

#[test]
fn live_herdr_approve_closes_and_removes_terminal_and_protects_unlabeled_on_reconcile() {
    let probe_cfg = HerdrLauncherConfig::default();
    let Ok(bin) = probe_cfg.resolve_binary() else {
        return; // Skip gracefully when herdr-core is not installed.
    };

    let tmp = TempDir::new("live-approve");
    let repo = init_temp_git_repo(tmp.path());
    let base = std::env::temp_dir().join(format!("mk-hcd-{}", std::process::id()));
    for sub in ["s", "c", "d", "r"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let session_name = format!("mkd-{}", std::process::id());
    let env_overrides = vec![
        ("XDG_STATE_HOME".into(), base.join("s").display().to_string()),
        ("XDG_CONFIG_HOME".into(), base.join("c").display().to_string()),
        ("XDG_DATA_HOME".into(), base.join("d").display().to_string()),
        ("XDG_RUNTIME_DIR".into(), base.join("r").display().to_string()),
        ("HC_SESSION".into(), session_name.clone()),
    ];

    let launcher = Arc::new(HerdrSessionLauncher::new(HerdrLauncherConfig {
        binary_path: Some(bin.clone()),
        session: Some(session_name),
        env_overrides: env_overrides.clone(),
        target_machine: None,
    }));

    let mut cfg = test_config(tmp.path());
    cfg.harnesses.insert(
        "live-sleep".to_string(),
        HarnessConfig {
            name: "live-sleep".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // 1. Dispatch a factory card -> approve -> terminal is killed AND removed from herdr-core.
    let mut req = NewCardRequest::new("Live Close Card", "Close on DONE", repo.to_string_lossy());
    req.harness = Some("live-sleep".into());
    req.use_worktree = Some(false);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "w-live").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    svc.submit_review(&card.id, &ActorKind::agent("w-live"), "Ready", None)
        .unwrap();
    let approved = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), Some("LGTM"))
        .unwrap();
    assert_eq!(approved.card.status, CardStatus::Done);
    assert_eq!(approved.closed_session_id.as_deref(), Some(sid.as_str()));
    assert!(approved.card.herdr_session_id.is_none());
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::NotFound);

    // 2. Reconcile protection: if a DONE card points to a terminal owned by a DIFFERENT card,
    //    reconcile_done_sessions must NOT terminate that other card's live terminal.
    let mut req2 = NewCardRequest::new("Other Live Card", "Must survive", repo.to_string_lossy());
    req2.harness = Some("live-sleep".into());
    req2.use_worktree = Some(false);
    let card2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let out2 = dispatcher.dispatch_card(&card2.id, "w-other").unwrap();
    let sid2 = out2.session.herdr_session_id.clone().unwrap();

    // Point already-DONE `card` at `sid2` (owned by `card2`).
    svc.set_session_ids(&card.id, Some(Some(sid2.clone())), None, &ActorKind::system("test"))
        .unwrap();
    let closed = dispatcher.reconcile_done_sessions().unwrap();
    assert!(closed.is_empty());
    assert_eq!(
        launcher.session_state(&sid2).unwrap(),
        SessionState::Running,
        "reconcile must never kill a terminal labeled for a different card"
    );
    assert!(
        svc.get_card(&card.id).unwrap().herdr_session_id.is_none(),
        "stale pointer on DONE card should be cleared"
    );

    // Clean up test terminal & isolated herdr-core server.
    launcher.terminate(&sid2).unwrap();
    let mut stop_cmd = Command::new(&bin);
    stop_cmd.args(["server", "stop"]);
    for (k, v) in &env_overrides {
        stop_cmd.env(k, v);
    }
    let _ = stop_cmd.output();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn approve_merges_worktree_branch_into_main_before_closing_session_and_keeps_open_on_conflict() {
    let tmp = TempDir::new("approve-merge-close");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // 1. Committed worktree changes merge into main and close the live session on approve.
    let mut req1 = NewCardRequest::new("Ship Feature", "Merge then close", repo.to_string_lossy());
    req1.harness = Some("mock".into());
    req1.use_worktree = Some(true);
    let card1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
    let out1 = dispatcher.dispatch_card(&card1.id, "w-merge").unwrap();
    let sid1 = out1.session.herdr_session_id.clone().unwrap();
    assert_eq!(launcher.session_state(&sid1).unwrap(), SessionState::Running);

    std::fs::write(out1.workdir.join("committed.txt"), "committed work\n").unwrap();
    run_git_ok(&out1.workdir, &["add", "committed.txt"]);
    run_git_ok(&out1.workdir, &["commit", "-m", "Add committed.txt"]);

    svc.submit_review(&card1.id, &ActorKind::agent("w-merge"), "Ready", None)
        .unwrap();
    assert!(!repo.join("committed.txt").exists());

    let approved1 = dispatcher
        .approve(&card1.id, &ActorKind::human("davor"), Some("Ship it"))
        .unwrap();
    assert_eq!(approved1.card.status, CardStatus::Done);
    assert_eq!(approved1.closed_session_id.as_deref(), Some(sid1.as_str()));
    assert!(approved1.card.herdr_session_id.is_none());
    assert!(matches!(
        launcher.session_state(&sid1).unwrap(),
        SessionState::Exited { .. }
    ));
    let merge1 = approved1.merge.expect("merge result returned");
    assert_eq!(merge1.base_branch, "main");
    assert!(!merge1.already_merged);
    assert!(merge1.fast_forward);
    assert_eq!(
        std::fs::read_to_string(repo.join("committed.txt")).unwrap(),
        "committed work\n"
    );

    let events1 = svc.list_card_events(&card1.id).unwrap();
    assert!(events1.iter().any(|e| e.event_type == "branch_merged"));
    assert!(events1.iter().any(|e| e.event_type == "session_closed"));

    // 2. Merge conflict after main advances keeps the live session open, sends conflict-resolution
    //    instructions via follow-up, queues pending human approval, and aborts the merge cleanly on main!
    let mut req2 = NewCardRequest::new("Conflict Card", "Edits README", repo.to_string_lossy());
    req2.harness = Some("mock".into());
    let card2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let out2 = dispatcher.dispatch_card(&card2.id, "w-conf").unwrap();
    let sid2 = out2.session.herdr_session_id.clone().unwrap();

    std::fs::write(out2.workdir.join("README.md"), "# Agent Version\n").unwrap();
    run_git_ok(&out2.workdir, &["add", "README.md"]);
    run_git_ok(&out2.workdir, &["commit", "-m", "Agent edits README"]);

    svc.submit_review(&card2.id, &ActorKind::agent("w-conf"), "Updated README", None)
        .unwrap();

    // Another ticket merges into main while card2 is already IN_REVIEW.
    std::fs::write(repo.join("README.md"), "# Main Version\n").unwrap();
    run_git_ok(&repo, &["add", "README.md"]);
    run_git_ok(&repo, &["commit", "-m", "Main edits README"]);

    let approved2 = dispatcher
        .approve(&card2.id, &ActorKind::human("davor"), Some("Ship after merge"))
        .unwrap();
    assert!(approved2.is_resolving_conflicts());
    assert!(approved2.merge.is_none());
    assert!(approved2.closed_session_id.is_none());
    assert!(approved2.conflict_files.iter().any(|f| f.contains("README.md")));
    assert_eq!(approved2.card.status, CardStatus::InProgress);
    assert_eq!(approved2.card.review_stage, mid_kanban::ReviewStage::ResolvingConflicts);
    assert_eq!(approved2.card.pending_approval_actor.as_deref(), Some("human:davor"));
    assert_eq!(approved2.card.pending_approval_note.as_deref(), Some("Ship after merge"));
    assert_eq!(launcher.session_state(&sid2).unwrap(), SessionState::Running);
    let evs2 = svc.list_card_events(&card2.id).unwrap();
    assert!(evs2.iter().any(|e| e.event_type == "merge_failed"));
    assert!(evs2.iter().any(|e| e.event_type == "conflict_resolution_requested"));
}

#[test]
fn approve_merges_into_main_even_when_repo_is_checked_out_on_another_branch() {
    let tmp = TempDir::new("approve-other-branch");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    run_git_ok(&repo, &["checkout", "-b", "wip-other"]);

    let mut req = NewCardRequest::new(
        "Other Branch Merge",
        "FF main without checkout",
        repo.to_string_lossy(),
    );
    req.harness = Some("mock".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "w-ob").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    std::fs::write(out.workdir.join("new_feature.rs"), "// hello\n").unwrap();
    run_git_ok(&out.workdir, &["add", "new_feature.rs"]);
    run_git_ok(&out.workdir, &["commit", "-m", "Add new_feature.rs"]);
    svc.submit_review(&card.id, &ActorKind::agent("w-ob"), "Done", None)
        .unwrap();

    let approved = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(approved.card.status, CardStatus::Done);
    assert!(
        approved
            .merge
            .as_ref()
            .is_some_and(|m| !m.already_merged && m.fast_forward)
    );
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. }
    ));

    assert_eq!(
        run_git_ok(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "wip-other"
    );
    assert_eq!(run_git_ok(&repo, &["show", "main:new_feature.rs"]), "// hello");
}

fn run_git_ok(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} in {} failed: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn approve_merges_card_branch_into_base_branch_and_guards_dirty_and_conflicts() {
    let tmp = TempDir::new("approve-merge");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    // 1. Fast-forward merge into main on approve -> DONE.
    let c1 = svc
        .create_card(
            NewCardRequest::new("Feature FF", "Add feature_a.txt", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&c1.id, "w1", &ActorKind::agent("w1")).unwrap();
    let wt1 = svc.prepare_workdir(&c1.id, &ActorKind::agent("w1")).unwrap();

    // Uncommitted change in worktree is bounced at submit_review by the clean-worktree gate.
    std::fs::write(wt1.join("feature_a.txt"), "hello from card 1\n").unwrap();
    let review_dirty_err = svc
        .submit_review(&c1.id, &ActorKind::agent("w1"), "Added feature_a", None)
        .unwrap_err();
    assert!(matches!(review_dirty_err, KanbanError::VerificationFailed { .. }));
    assert_eq!(svc.get_card(&c1.id).unwrap().status, CardStatus::InProgress);

    // Commit in worktree, submit for review cleanly, then dirty worktree post-review to verify
    // approve's own dirty-worktree guard too.
    run_git_ok(&wt1, &["add", "feature_a.txt"]);
    run_git_ok(&wt1, &["commit", "-m", "Add feature_a.txt"]);
    svc.submit_review(&c1.id, &ActorKind::agent("w1"), "Added feature_a", None)
        .unwrap();
    std::fs::write(wt1.join("untracked_after_review.txt"), "dirty\n").unwrap();
    let dirty_err = svc
        .approve(&c1.id, &ActorKind::human("davor"), None)
        .unwrap_err();
    assert!(matches!(dirty_err, KanbanError::Worktree(_)));
    assert_eq!(svc.get_card(&c1.id).unwrap().status, CardStatus::InReview);
    assert!(!repo.join("feature_a.txt").exists());

    // Remove the post-review stray file, then approve -> fast-forwards main and marks DONE.
    std::fs::remove_file(wt1.join("untracked_after_review.txt")).unwrap();
    let done1 = svc
        .approve(&c1.id, &ActorKind::human("davor"), Some("LGTM"))
        .unwrap();
    assert_eq!(done1.status, CardStatus::Done);
    assert_eq!(
        std::fs::read_to_string(repo.join("feature_a.txt")).unwrap(),
        "hello from card 1\n"
    );
    let evs1 = svc.list_card_events(&c1.id).unwrap();
    assert!(evs1.iter().any(|e| e.event_type == "branch_merged"));

    // 2. Non-FF merge when main has advanced with a non-conflicting commit.
    let c2 = svc
        .create_card(
            NewCardRequest::new("Feature Non-FF", "Add feature_b.txt", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&c2.id, "w2", &ActorKind::agent("w2")).unwrap();
    let wt2 = svc.prepare_workdir(&c2.id, &ActorKind::agent("w2")).unwrap();

    std::fs::write(wt2.join("feature_b.txt"), "hello from card 2\n").unwrap();
    run_git_ok(&wt2, &["add", "feature_b.txt"]);
    run_git_ok(&wt2, &["commit", "-m", "Add feature_b.txt"]);

    // Advance main independently with another file.
    std::fs::write(repo.join("main_change.txt"), "from main\n").unwrap();
    run_git_ok(&repo, &["add", "main_change.txt"]);
    run_git_ok(&repo, &["commit", "-m", "Independent main commit"]);

    svc.submit_review(&c2.id, &ActorKind::agent("w2"), "Added feature_b", None)
        .unwrap();
    let done2 = svc
        .approve(&c2.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(done2.status, CardStatus::Done);
    assert_eq!(
        std::fs::read_to_string(repo.join("feature_b.txt")).unwrap(),
        "hello from card 2\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("main_change.txt")).unwrap(),
        "from main\n"
    );

    // 3. Merge conflict on BoardService::approve keeps card in IN_REVIEW and aborts merge cleanly on main.
    let c3 = svc
        .create_card(
            NewCardRequest::new("Conflicting Card", "Edit README.md", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&c3.id, "w3", &ActorKind::agent("w3")).unwrap();
    let wt3 = svc.prepare_workdir(&c3.id, &ActorKind::agent("w3")).unwrap();

    std::fs::write(wt3.join("README.md"), "# Branch version\n").unwrap();
    run_git_ok(&wt3, &["add", "README.md"]);
    run_git_ok(&wt3, &["commit", "-m", "Branch README edit"]);

    svc.submit_review(&c3.id, &ActorKind::agent("w3"), "Updated README", None)
        .unwrap();

    // Advance main with a conflicting edit after c3 entered IN_REVIEW.
    std::fs::write(repo.join("README.md"), "# Main version\n").unwrap();
    run_git_ok(&repo, &["add", "README.md"]);
    run_git_ok(&repo, &["commit", "-m", "Main README edit"]);

    let conflict_err = svc
        .approve(&c3.id, &ActorKind::human("davor"), None)
        .unwrap_err();
    match conflict_err {
        KanbanError::MergeConflict {
            branch_name,
            base_branch,
            files,
            ..
        } => {
            assert_eq!(branch_name, format!("factory/{}", c3.id));
            assert_eq!(base_branch, "main");
            assert!(
                files.iter().any(|f| f.contains("README.md")),
                "expected README.md in conflict files, got {files:?}"
            );
        }
        other => panic!("expected KanbanError::MergeConflict, got {other:?}"),
    }
    assert_eq!(svc.get_card(&c3.id).unwrap().status, CardStatus::InReview);
    assert!(
        run_git_ok(&repo, &["status", "--porcelain"]).is_empty(),
        "repo must remain clean after aborted merge conflict"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "# Main version\n"
    );
}

#[test]
fn blocked_state_lifecycle_idempotency_cli_and_schema_v1_upgrade() {
    let tmp = TempDir::new("blocked-lifecycle");
    let state_dir = tmp.path().join("state");
    let repo = init_temp_git_repo(tmp.path());
    let state_s = state_dir.to_string_lossy().to_string();
    let repo_s = repo.to_string_lossy().to_string();

    // 1. Verify v1 -> v2 schema migration preserves existing rows cleanly.
    let cfg = FactoryConfig::for_dir(state_dir.clone(), "mig-box");
    std::fs::create_dir_all(cfg.db_path().parent().unwrap()).unwrap();
    {
        let conn = rusqlite::Connection::open(cfg.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
             CREATE TABLE cards (
                id TEXT PRIMARY KEY, host_id TEXT NOT NULL, title TEXT NOT NULL,
                spec TEXT NOT NULL, repo_path TEXT NOT NULL, base_branch TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('TODO', 'IN_PROGRESS', 'IN_REVIEW', 'DONE')),
                harness TEXT NOT NULL DEFAULT 'agy', use_worktree INTEGER NOT NULL DEFAULT 1,
                worktree_path TEXT, branch_name TEXT, weight INTEGER NOT NULL DEFAULT 1,
                est_ram_gb REAL, est_vram_gb REAL, herdr_session_id TEXT,
                harness_session_id TEXT, lease_owner TEXT, lease_expires_at INTEGER,
                heartbeat_at INTEGER, retry_count INTEGER NOT NULL DEFAULT 0,
                max_retries INTEGER NOT NULL DEFAULT 2,
                needs_human_attention INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE TABLE card_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                card_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                actor TEXT NOT NULL, event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL, created_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, 1000);
             INSERT INTO cards (
                id, host_id, title, spec, repo_path, base_branch, status, created_at, updated_at
             ) VALUES (
                'card-legacy01', 'mig-box', 'Legacy Card', 'Existing spec', '/tmp', 'main', 'IN_PROGRESS', 1000, 1000
             );",
        )
        .unwrap();
    }
    let mig_svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let legacy = mig_svc.get_card("card-legacy01").unwrap();
    assert!(!legacy.is_blocked);
    assert!(legacy.blocked_reason.is_none());
    assert!(legacy.blocked_kind.is_none());
    assert!(legacy.blocked_at.is_none());

    // 2. Only IN_PROGRESS cards may be blocked; TODO cards are rejected.
    let svc = BoardService::with_probe(
        FactoryConfig::for_dir(state_dir.clone(), "blk-box"),
        Arc::new(StaticResourceProbe::healthy()),
    )
    .unwrap();
    let card = svc
        .create_card(
            NewCardRequest::new("Blocked Flow", "Needs input", &repo_s),
            &ActorKind::human("davor"),
        )
        .unwrap();
    assert!(matches!(
        svc.block_card(&card.id, &ActorKind::agent("w1"), "Waiting", Some("question")),
        Err(KanbanError::InvalidTransition { .. })
    ));

    // Claim -> block (idempotent!) -> summary reflects blocked -> unblock -> re-block -> review clears blocked.
    svc.claim_card(&card.id, "w1", &ActorKind::agent("w1")).unwrap();
    let b1 = svc
        .block_card_at(
            &card.id,
            &ActorKind::system("dispatcher"),
            "Approve Bash: cargo test",
            Some("permission"),
            2000,
        )
        .unwrap();
    assert!(b1.is_blocked);
    assert_eq!(b1.status, CardStatus::InProgress, "blocked stays in IN_PROGRESS column");
    assert_eq!(b1.blocked_reason.as_deref(), Some("Approve Bash: cargo test"));
    assert_eq!(b1.blocked_kind.as_deref(), Some("permission"));
    assert_eq!(b1.blocked_at, Some(2000));
    assert_eq!(svc.summary().unwrap().blocked, 1);

    // Repeating same block reason/kind is a no-op (no duplicate card_blocked events).
    let _ = svc
        .block_card_at(
            &card.id,
            &ActorKind::system("dispatcher"),
            "Approve Bash: cargo test",
            Some("permission"),
            2005,
        )
        .unwrap();
    let blocked_ev_count = svc
        .list_card_events(&card.id)
        .unwrap()
        .iter()
        .filter(|e| e.event_type == "card_blocked")
        .count();
    assert_eq!(blocked_ev_count, 1, "idempotent block must not spam card_events");

    // Unblock clears fields and summary count.
    let u1 = svc
        .unblock_card(&card.id, &ActorKind::system("dispatcher"), Some("User approved"))
        .unwrap();
    assert!(!u1.is_blocked);
    assert!(u1.blocked_reason.is_none());
    assert!(u1.blocked_kind.is_none());
    assert!(u1.blocked_at.is_none());
    assert_eq!(svc.summary().unwrap().blocked, 0);

    // CLI block / list / status / unblock round-trip.
    let cli_blk = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "blk-box",
        "board",
        "block",
        &card.id,
        "--actor",
        "agent:w1",
        "--reason",
        "Need API key from user",
        "--kind",
        "question",
    ])
    .unwrap();
    assert!(cli_blk.contains("[BLOCKED]"));

    let cli_list = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "blk-box",
        "board",
        "list",
    ])
    .unwrap();
    assert!(cli_list.contains("[BLOCKED: Need API key from user]"));

    let cli_status = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "blk-box",
        "board",
        "status",
    ])
    .unwrap();
    assert!(cli_status.contains("BLOCKED=1"));

    // Submitting for review automatically clears blocked state.
    let rev = svc
        .submit_review(&card.id, &ActorKind::agent("w1"), "Finished after input", None)
        .unwrap();
    assert_eq!(rev.status, CardStatus::InReview);
    assert!(!rev.is_blocked);
    assert!(rev.blocked_reason.is_none());
    assert_eq!(svc.summary().unwrap().blocked, 0);
}

#[test]
fn herdr_terminal_classification_and_monitor_auto_block_unblock() {
    // 1. Unit-check herdr-core terminal.get classification across live/blocked/idle/exited states.
    let perm_blocked = serde_json::json!({
        "state": "live",
        "turn": 2,
        "status": {
            "app": "antigravity",
            "state": "blocked",
            "kind": "permission",
            "msg": "Approve Bash: git status"
        }
    });
    assert_eq!(
        classify_herdr_terminal_get(&perm_blocked),
        SessionState::Blocked {
            kind: Some("permission".to_string()),
            reason: Some("Approve Bash: git status".to_string()),
        }
    );

    let post_turn_idle = serde_json::json!({
        "state": "live",
        "turn": 1,
        "status": {
            "app": "antigravity",
            "state": "idle"
        }
    });
    assert!(matches!(
        classify_herdr_terminal_get(&post_turn_idle),
        SessionState::Idle { turn: 1, .. }
    ));

    let startup_idle = serde_json::json!({
        "state": "live",
        "turn": 0,
        "status": {
            "app": "antigravity",
            "state": "idle"
        }
    });
    assert_eq!(classify_herdr_terminal_get(&startup_idle), SessionState::Running);

    let working = serde_json::json!({
        "state": "live",
        "turn": 3,
        "status": {
            "app": "antigravity",
            "state": "working"
        }
    });
    assert_eq!(classify_herdr_terminal_get(&working), SessionState::Running);

    // 2. End-to-end dispatcher monitor automatically marks card blocked, keeps heartbeating,
    //    and auto-unblocks once session resumes Running (for both Blocked and Idle->grace).
    let tmp = TempDir::new("monitor-auto-block");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("Auto Block Card", "Monitor watches session", repo.to_string_lossy());
    req.use_worktree = Some(false);
    req.harness = Some("agy".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "worker-mon").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    let handle = dispatcher.spawn_monitor_with_grace(
        card.id.clone(),
        "worker-mon".into(),
        sid.clone(),
        Some(Duration::from_millis(25)),
        Duration::from_millis(60),
    );

    // Transition session -> Blocked (permission prompt)
    launcher.set_state(
        &sid,
        SessionState::Blocked {
            kind: Some("permission".into()),
            reason: Some("Approve Bash: cargo test".into()),
        },
    );
    let mut observed_blocked = false;
    for _ in 0..40 {
        let c = svc.get_card(&card.id).unwrap();
        if c.is_blocked && c.blocked_kind.as_deref() == Some("permission") {
            observed_blocked = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(observed_blocked, "monitor must auto-mark card blocked on SessionState::Blocked");

    // Transition session back -> Running -> monitor must auto-unblock!
    launcher.set_state(&sid, SessionState::Running);
    let mut observed_unblocked = false;
    for _ in 0..40 {
        if !svc.get_card(&card.id).unwrap().is_blocked {
            observed_unblocked = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(observed_unblocked, "monitor must auto-unblock card when session resumes Running");

    // Transition session -> post-turn Idle -> after 60ms grace, monitor marks blocked as waiting_input!
    launcher.set_state(
        &sid,
        SessionState::Idle {
            turn: 2,
            reason: Some("Waiting for user input (agent idle after turn 2)".into()),
        },
    );
    let mut observed_idle_block = false;
    for _ in 0..40 {
        let c = svc.get_card(&card.id).unwrap();
        if c.is_blocked && c.blocked_kind.as_deref() == Some("waiting_input") {
            observed_idle_block = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        observed_idle_block,
        "monitor must auto-mark card blocked after post-turn Idle grace"
    );

    // Ensure session stayed live without spamming `card_events` with `heartbeat` rows, and
    // verify the one-shot status check-in fired on post-turn Idle before blocking.
    let after_blocked = svc.get_card(&card.id).unwrap();
    assert!(after_blocked.heartbeat_at.is_some());
    assert!(
        after_blocked
            .lease_expires_at
            .is_some_and(|exp| exp > now_epoch_secs())
    );
    let events = svc.list_card_events(&card.id).unwrap();
    assert!(
        !events.iter().any(|e| e.event_type == "heartbeat"),
        "expected zero heartbeat event spam in card_events"
    );
    assert!(events.iter().any(|e| e.event_type == "status_check_sent"));
    assert!(events.iter().any(|e| e.event_type == "card_blocked"));
    assert!(events.iter().any(|e| e.event_type == "card_unblocked"));
    assert_eq!(
        launcher.followups().len(),
        1,
        "post-turn Idle must send at most one status check-in"
    );

    handle.stop();
}

#[test]
fn herdr_space_resolution_matches_repo_terminal_folder_name_and_fallbacks() {
    use mid_kanban::{
        DEFAULT_HERDR_SPACE_ID, HERDR_SPACE_LABEL, MID_HERDR_ENROLLED_LABEL,
        resolve_herdr_space_id_from_snapshot,
    };

    let doc = serde_json::json!({
        "spaces": [
            {
                "id": "sp11111111111111111111111111111111",
                "name": "",
                "folder": "/home/davor",
                "tabs": [
                    {
                        "id": "tb1",
                        "name": "",
                        "root": {
                            "type": "row",
                            "children": [
                                { "type": "block", "content": { "terminal": "t2t" } }
                            ]
                        }
                    }
                ]
            },
            {
                "id": "sp22222222222222222222222222222222",
                "name": "OtherProject",
                "folder": "/home/davor/Work/OtherProject",
                "tabs": []
            }
        ]
    });

    let terminals = vec![serde_json::json!({
        "address": "t2t",
        "state": "live",
        "cwd": "/home/davor/Work/MidMngmnt",
        "labels": {
            "herdr.space": "sp11111111111111111111111111111111",
            "where": "MidMngmnt / 1"
        }
    })];

    // 1. Exact match via live terminal cwd even when space.folder is /home/davor.
    assert_eq!(
        resolve_herdr_space_id_from_snapshot(
            Some(&doc),
            &terminals,
            None,
            &[
                "/home/davor/Work/MidMngmnt",
                "/home/davor/.local/state/mid-factory/worktrees/card-abc"
            ],
            None,
        ),
        "sp11111111111111111111111111111111"
    );

    // 2. Exact match on second space's folder beats home-dir ancestor on first space.
    assert_eq!(
        resolve_herdr_space_id_from_snapshot(
            Some(&doc),
            &terminals,
            None,
            &["/home/davor/Work/OtherProject/crates/foo"],
            None,
        ),
        "sp22222222222222222222222222222222"
    );

    // 3. Name match when path differs but basename matches named space.
    assert_eq!(
        resolve_herdr_space_id_from_snapshot(
            Some(&doc),
            &terminals,
            None,
            &["/tmp/checkout/otherproject"],
            None,
        ),
        "sp22222222222222222222222222222222"
    );

    // 4. Hosting terminal's space wins when no path matches.
    let doc_two = serde_json::json!({
        "spaces": [
            { "id": "sp_first", "name": "", "folder": "/srv/a", "tabs": [] },
            { "id": "sp_host", "name": "", "folder": "/srv/b", "tabs": [] }
        ]
    });
    let host_terms = vec![serde_json::json!({
        "address": "t9",
        "state": "live",
        "cwd": "/srv/b",
        "labels": { "herdr.space": "sp_host" }
    })];
    assert_eq!(
        resolve_herdr_space_id_from_snapshot(Some(&doc_two), &host_terms, None, &[], Some("t9")),
        "sp_host"
    );

    // 5. Empty doc + no labeled terminals falls back to deterministic space ID.
    let empty_doc = serde_json::json!({ "spaces": [] });
    assert_eq!(
        resolve_herdr_space_id_from_snapshot(Some(&empty_doc), &[], None, &["/tmp/x"], None),
        DEFAULT_HERDR_SPACE_ID
    );

    // 6. Structured run params attach herdr.space (stripping remote prefix), enrolled marker, and keep.
    let cmd = DispatchCommand {
        program: "agy".into(),
        args: vec!["--mode".into(), "auto".into()],
        cwd: PathBuf::from("/tmp/wt"),
        env: BTreeMap::new(),
        stdin_file: None,
    };
    let params = HerdrSessionLauncher::build_terminal_run_params_with_space(
        "factory-abc",
        "card-abc",
        &cmd,
        Some("macbookpro/sp999"),
    );
    assert_eq!(params["labels"][HERDR_SPACE_LABEL], "sp999");
    assert_eq!(params["labels"][MID_HERDR_ENROLLED_LABEL], "true");
    assert_eq!(params["labels"]["mid_factory"], "true");
    assert_eq!(params["labels"]["mid_card_id"], "card-abc");
    assert_eq!(params["keep"], true);
}

#[test]
fn live_herdr_session_launcher_enrolls_new_and_running_cards_in_herdr_app() {
    use mid_kanban::{HERDR_SPACE_LABEL, MID_HERDR_ENROLLED_LABEL};
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let probe_cfg = HerdrLauncherConfig::default();
    let Ok(bin) = probe_cfg.resolve_binary() else {
        return; // Skip gracefully when herdr-core is not installed.
    };

    let base = std::env::temp_dir().join(format!("mk-vis-{}", std::process::id()));
    for sub in ["s", "c", "d", "r"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let session_name = format!("mkv-{}", std::process::id());
    let env_overrides = vec![
        ("XDG_STATE_HOME".into(), base.join("s").display().to_string()),
        ("XDG_CONFIG_HOME".into(), base.join("c").display().to_string()),
        ("XDG_DATA_HOME".into(), base.join("d").display().to_string()),
        ("XDG_RUNTIME_DIR".into(), base.join("r").display().to_string()),
        ("HC_SESSION".into(), session_name.clone()),
    ];

    let repo_dir = base.join("MidMngmnt");
    let wt_dir = base.join("wt-card-vis");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&wt_dir).unwrap();

    // Helper to execute a single JSON-RPC call against our isolated herdr-core session.
    let rpc_call = |method: &str, params: serde_json::Value| -> serde_json::Value {
        let mut cmd = Command::new(&bin);
        cmd.arg("connect")
            .arg("--session")
            .arg(&session_name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &env_overrides {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());

        let hello = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": { "generation": 1 }
        });
        writeln!(stdin, "{hello}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();

        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": method,
            "params": params
        });
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let resp: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        resp["result"].clone()
    };

    // Seed a `herdr-app` document with two spaces so space matching is exercised end-to-end.
    let target_space = "spaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let other_space = "spbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let _ = rpc_call(
        "doc.set",
        serde_json::json!({
            "name": "herdr-app",
            "version": 0,
            "value": {
                "spaces": [
                    {
                        "id": other_space,
                        "name": "Other",
                        "folder": "/tmp/unrelated-other",
                        "tabs": []
                    },
                    {
                        "id": target_space,
                        "name": "MidMngmnt",
                        "folder": repo_dir.to_string_lossy(),
                        "tabs": []
                    }
                ]
            }
        }),
    );

    let launcher = HerdrSessionLauncher::new(HerdrLauncherConfig {
        binary_path: Some(bin.clone()),
        session: Some(session_name.clone()),
        env_overrides: env_overrides.clone(),
        target_machine: None,
    });

    // 1. Newly launched factory card automatically gets matching `herdr.space`, `mid_herdr_enrolled`, and `keep: true`.
    let mut env_map = BTreeMap::new();
    env_map.insert("MID_REPO_PATH".into(), repo_dir.to_string_lossy().to_string());
    let cmd = DispatchCommand {
        program: "sh".into(),
        args: vec!["-c".into(), "cat".into()],
        cwd: wt_dir.clone(),
        env: env_map,
        stdin_file: None,
    };
    let launched = launcher
        .launch("factory-vis-new", "card-vis-new", &cmd, &base.join("l.log"))
        .expect("launch factory session");
    let sid_new = launched.herdr_session_id.expect("address returned");

    let got_new = rpc_call("terminal.get", serde_json::json!({ "terminal": sid_new }));
    assert_eq!(got_new["labels"][HERDR_SPACE_LABEL], target_space);
    assert_eq!(got_new["labels"][MID_HERDR_ENROLLED_LABEL], "true");
    assert_eq!(got_new["keep"], true);

    // 2. Pre-existing running factory terminal lacking `herdr.space` gets enrolled via `ensure_visible_in_herdr_app`.
    let legacy = rpc_call(
        "terminal.run",
        serde_json::json!({
            "name": "factory-legacy",
            "argv": ["sh", "-c", "cat"],
            "cwd": wt_dir.to_string_lossy(),
            "labels": {
                "mid_factory": "true",
                "mid_card_id": "card-legacy"
            },
            "no_parent": true,
            "outlive_parent": true,
            "no_notify": true,
            "wait": false
        }),
    );
    let sid_legacy = legacy["address"].as_str().unwrap().to_string();
    let before = rpc_call("terminal.get", serde_json::json!({ "terminal": sid_legacy }));
    assert!(before["labels"].get(HERDR_SPACE_LABEL).is_none());

    assert!(
        launcher
            .ensure_visible_in_herdr_app(&sid_legacy, &[repo_dir.as_path(), wt_dir.as_path()])
            .unwrap()
    );
    let after = rpc_call("terminal.get", serde_json::json!({ "terminal": sid_legacy }));
    assert_eq!(after["labels"][HERDR_SPACE_LABEL], target_space);
    assert_eq!(after["labels"][MID_HERDR_ENROLLED_LABEL], "true");
    assert_eq!(after["keep"], true);

    // 3. If the user parks the terminal in herdr-app (clears `herdr.space`), we must NOT forcefully re-enroll it.
    let _ = rpc_call(
        "terminal.label",
        serde_json::json!({
            "terminal": sid_legacy,
            "labels": { "herdr.space": "" }
        }),
    );
    assert!(
        !launcher
            .ensure_visible_in_herdr_app(&sid_legacy, &[repo_dir.as_path()])
            .unwrap()
    );
    let after_park = rpc_call("terminal.get", serde_json::json!({ "terminal": sid_legacy }));
    assert!(after_park["labels"].get(HERDR_SPACE_LABEL).is_none());

    let _ = launcher.terminate(&sid_new);
    let _ = launcher.terminate(&sid_legacy);

    // Cleanly stop only our isolated test herdr-core session.
    let mut stop_cmd = Command::new(&bin);
    stop_cmd.args(["server", "stop"]);
    for (k, v) in &env_overrides {
        stop_cmd.env(k, v);
    }
    let _ = stop_cmd.output();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn auto_dispatch_setting_persists_across_reopens_and_cli_commands() {
    let tmp = TempDir::new("auto-dispatch-setting");
    let cfg = test_config(tmp.path());

    // Defaults to false on a fresh board.
    let svc = BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy()))
        .unwrap();
    assert!(!svc.auto_dispatch().unwrap());
    assert!(!svc.snapshot(10).unwrap().auto_dispatch);

    // Enabling persists across reopening a new SQLite connection.
    assert!(svc.set_auto_dispatch(true).unwrap());
    assert!(svc.auto_dispatch().unwrap());
    assert!(svc.snapshot(10).unwrap().auto_dispatch);
    drop(svc);

    let reopened = BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy()))
        .unwrap();
    assert!(reopened.auto_dispatch().unwrap());
    assert!(reopened.snapshot(10).unwrap().auto_dispatch);
    drop(reopened);

    // CLI inspection, toggling, and status integration.
    let state_str = cfg.state_dir.to_string_lossy().to_string();
    let status_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "status",
    ])
    .unwrap();
    assert!(status_out.contains("AUTO-DISPATCH=ON"));

    let status_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "status",
        "--json",
    ])
    .unwrap();
    let parsed_snap: BoardSnapshot = serde_json::from_str(&status_json).unwrap();
    assert!(parsed_snap.auto_dispatch);

    let off_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-dispatch",
        "off",
        "--json",
    ])
    .unwrap();
    let off_val: serde_json::Value = serde_json::from_str(&off_out).unwrap();
    assert_eq!(off_val["auto_dispatch"], serde_json::json!(false));

    let query_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-dispatch",
    ])
    .unwrap();
    assert_eq!(query_out, "Auto-dispatch: OFF");

    // Invalid state value is cleanly rejected.
    let invalid = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-dispatch",
        "maybe",
    ]);
    assert!(invalid.is_err());
}

#[test]
fn wip_limit_setting_persists_and_never_overrides_resource_gates() {
    let tmp = TempDir::new("wip-limit-setting");
    let cfg = test_config(tmp.path());
    let human = ActorKind::human("davor");
    let agent = ActorKind::agent("worker-1");

    // 1. Fresh board defaults to cfg.max_wip (2) and rejects invalid limit 0.
    let svc = BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy()))
        .unwrap();
    assert_eq!(svc.max_wip().unwrap(), 2);
    assert_eq!(svc.snapshot(10).unwrap().max_wip, 2);
    assert!(matches!(
        svc.set_max_wip(0),
        Err(KanbanError::Validation(_))
    ));

    // 2. Raising WIP limit to 3 persists across reopens and allows claiming 3 cards when healthy.
    assert_eq!(svc.set_max_wip(3).unwrap(), 3);
    assert_eq!(svc.max_wip().unwrap(), 3);
    assert_eq!(svc.snapshot(10).unwrap().max_wip, 3);
    drop(svc);

    let reopened =
        BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy())).unwrap();
    assert_eq!(reopened.max_wip().unwrap(), 3);
    assert_eq!(reopened.snapshot(10).unwrap().max_wip, 3);

    for i in 1..=4 {
        reopened
            .create_card(
                NewCardRequest::new(format!("Card {i}"), "spec", "/tmp/repo"),
                &human,
            )
            .unwrap();
    }
    assert!(reopened.claim_next("worker-1", &agent).is_ok());
    assert!(reopened.claim_next("worker-1", &agent).is_ok());
    assert!(reopened.claim_next("worker-1", &agent).is_ok());
    let cap_err = reopened.claim_next("worker-1", &agent).unwrap_err();
    assert!(matches!(
        cap_err,
        KanbanError::WipLimitReached {
            active: 3,
            max_wip: 3
        }
    ));

    // 3. Raising user WIP limit to 10 MUST NEVER override host CPU, RAM, or VRAM resource gates!
    assert_eq!(reopened.set_max_wip(10).unwrap(), 10);
    drop(reopened);

    // 3a. High CPU load (> 85%) denies claim even though active (3) < max_wip (10).
    let hot_cpu = ResourceSnapshot {
        cpu_pct: 92.5,
        free_ram_gb: 32.0,
        total_ram_gb: 64.0,
        free_vram_gb: Some(16.0),
        total_vram_gb: Some(24.0),
    };
    let cpu_svc =
        BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::new(hot_cpu)))
            .unwrap();
    assert_eq!(cpu_svc.max_wip().unwrap(), 10);
    assert!(cpu_svc.snapshot(10).unwrap().resource_gate_denial().is_some());
    let cpu_err = cpu_svc.claim_next("worker-1", &agent).unwrap_err();
    assert!(
        matches!(cpu_err, KanbanError::ResourceGateDenied(ref msg) if msg.contains("CPU")),
        "expected CPU resource gate denial, got {cpu_err:?}"
    );
    drop(cpu_svc);

    // 3b. Low free RAM (< 4.0 GB floor) denies claim even though active (3) < max_wip (10).
    let low_ram = ResourceSnapshot {
        cpu_pct: 15.0,
        free_ram_gb: 2.5,
        total_ram_gb: 32.0,
        free_vram_gb: Some(16.0),
        total_vram_gb: Some(24.0),
    };
    let ram_svc =
        BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::new(low_ram)))
            .unwrap();
    assert!(ram_svc.snapshot(10).unwrap().resource_gate_denial().is_some());
    let ram_err = ram_svc.claim_next("worker-1", &agent).unwrap_err();
    assert!(
        matches!(ram_err, KanbanError::ResourceGateDenied(ref msg) if msg.contains("RAM")),
        "expected RAM resource gate denial, got {ram_err:?}"
    );
    drop(ram_svc);

    // 3c. Insufficient VRAM denies a GPU card even though active (3) < max_wip (10).
    let low_vram = ResourceSnapshot {
        cpu_pct: 15.0,
        free_ram_gb: 24.0,
        total_ram_gb: 32.0,
        free_vram_gb: Some(2.0),
        total_vram_gb: Some(8.0),
    };
    let vram_svc =
        BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::new(low_vram)))
            .unwrap();
    let mut gpu_req = NewCardRequest::new("GPU Card", "needs vram", "/tmp/repo");
    gpu_req.resource_profile.est_vram_gb = Some(4.0);
    let gpu_card = vram_svc.create_card(gpu_req, &human).unwrap();
    let vram_err = vram_svc
        .claim_card(&gpu_card.id, "worker-1", &agent)
        .unwrap_err();
    assert!(
        matches!(vram_err, KanbanError::ResourceGateDenied(ref msg) if msg.contains("VRAM")),
        "expected VRAM resource gate denial, got {vram_err:?}"
    );
    drop(vram_svc);

    // 4. CLI `board wip` inspection, updates, status integration, and `--max-wip` override.
    let state_str = cfg.state_dir.to_string_lossy().to_string();
    let query_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "wip",
    ])
    .unwrap();
    assert!(query_out.contains("WIP limit: 10"));

    let set_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "wip",
        "5",
        "--json",
    ])
    .unwrap();
    let set_val: serde_json::Value = serde_json::from_str(&set_json).unwrap();
    assert_eq!(set_val["max_wip"], serde_json::json!(5));

    let status_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "status",
    ])
    .unwrap();
    assert!(status_out.contains("WIP: 3/5"));

    // Per-invocation `--max-wip` override does not overwrite persisted setting.
    let override_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "--max-wip",
        "1",
        "board",
        "status",
        "--json",
    ])
    .unwrap();
    let override_snap: BoardSnapshot = serde_json::from_str(&override_json).unwrap();
    assert_eq!(override_snap.max_wip, 1);

    let after_override = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "status",
        "--json",
    ])
    .unwrap();
    let after_snap: BoardSnapshot = serde_json::from_str(&after_override).unwrap();
    assert_eq!(after_snap.max_wip, 5);

    // Invalid WIP limit 0 via CLI is cleanly rejected.
    let invalid = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "wip",
        "0",
    ]);
    assert!(invalid.is_err());
}

#[test]
fn stateless_reconcile_recovers_expired_lease_for_live_session_and_preserves_owner() {
    let tmp = TempDir::new("reconcile-recover");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 4;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // 1. Dispatch a card with CLI-style owner and NO monitor thread (simulating `dispatch` without `--wait`
    //    or a UI restart).
    let mut live_req = NewCardRequest::new("Live CLI Card", "Stays alive past 90s", repo.to_string_lossy());
    live_req.use_worktree = Some(false);
    live_req.harness = Some("mock".into());
    let live_card = svc.create_card(live_req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&live_card.id, "factory-worker").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    // 2. Also create a manually claimed card with NO session ID so we verify manual expired leases
    //    still sweep normally.
    let mut manual_req = NewCardRequest::new("Manual Claim Card", "No session attached", repo.to_string_lossy());
    manual_req.use_worktree = Some(false);
    let manual_card = svc.create_card(manual_req, &ActorKind::human("davor")).unwrap();
    let claimed_manual = svc
        .claim_card(&manual_card.id, "manual-worker", &ActorKind::agent("manual-worker"))
        .unwrap();

    // Simulate UI downtime of 5 minutes (far past the 90s lease window) on a fresh dispatcher instance!
    let future_now = out.card.lease_expires_at.unwrap().max(claimed_manual.lease_expires_at.unwrap()) + 300;
    let restarted_dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let (reconciled, swept) = restarted_dispatcher
        .sweep_and_reconcile_detailed_at(future_now, DEFAULT_IDLE_BLOCK_GRACE)
        .unwrap();

    // Live session must be recovered (NOT swept, NOT killed) with original lease_owner preserved!
    assert_eq!(reconciled.leases_recovered, vec![live_card.id.clone()]);
    assert!(reconciled.failed.is_empty());
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    let after_live = svc.get_card(&live_card.id).unwrap();
    assert_eq!(after_live.status, CardStatus::InProgress);
    assert_eq!(after_live.retry_count, 0);
    assert_eq!(after_live.lease_owner.as_deref(), Some("factory-worker"));
    assert_eq!(
        after_live.lease_expires_at,
        Some(future_now + svc.config().lease_secs as i64)
    );
    let live_events = svc.list_card_events(&live_card.id).unwrap();
    assert!(
        live_events.iter().any(|e| e.event_type == "lease_recovered"),
        "expected lease_recovered audit event after recovering expired lease"
    );

    // Manual claim without a session must still be swept and requeued.
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].card_id, manual_card.id);
    assert_eq!(svc.get_card(&manual_card.id).unwrap().status, CardStatus::Todo);
}

#[test]
fn stateless_reconcile_syncs_blocked_idle_running_and_records_exit_or_reassigned_label() {
    // 1. Verify card-ownership label check guards against terminal address reuse.
    let reused_term = serde_json::json!({
        "state": "live",
        "turn": 1,
        "labels": { "mid_card_id": "card-other" },
        "status": { "state": "working" }
    });
    assert_eq!(
        classify_herdr_terminal_get_for_card(&reused_term, "card-mine"),
        SessionState::NotFound
    );
    assert_eq!(
        classify_herdr_terminal_get_for_card(&reused_term, "card-other"),
        SessionState::Running
    );

    // 2. End-to-end stateless reconciliation lifecycle (heartbeat, block, unblock, idle grace, exit).
    let tmp = TempDir::new("reconcile-lifecycle");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("Stateless Lifecycle", "Watch without monitor thread", repo.to_string_lossy());
    req.use_worktree = Some(false);
    req.harness = Some("mock".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "worker-stateless").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    let t0 = now_epoch_secs();

    // Advance past heartbeat_secs -> regular heartbeat renewal (not lease_recovered).
    let rec_hb = dispatcher
        .reconcile_active_sessions_at(t0 + 40, Duration::from_millis(20))
        .unwrap();
    assert_eq!(rec_hb.heartbeated, vec![card.id.clone()]);
    assert!(rec_hb.leases_recovered.is_empty());

    // Session transitions to Blocked -> stateless reconcile marks card blocked.
    launcher.set_state(
        &sid,
        SessionState::Blocked {
            kind: Some("permission".into()),
            reason: Some("Approve cargo test".into()),
        },
    );
    let rec_blk = dispatcher
        .reconcile_active_sessions_at(t0 + 42, Duration::from_millis(20))
        .unwrap();
    assert_eq!(rec_blk.blocked, vec![card.id.clone()]);
    let blocked_card = svc.get_card(&card.id).unwrap();
    assert!(blocked_card.is_blocked);
    assert_eq!(blocked_card.blocked_kind.as_deref(), Some("permission"));

    // Session resumes Running -> stateless reconcile auto-unblocks card.
    launcher.set_state(&sid, SessionState::Running);
    let rec_unblk = dispatcher
        .reconcile_active_sessions_at(t0 + 44, Duration::from_millis(20))
        .unwrap();
    assert_eq!(rec_unblk.unblocked, vec![card.id.clone()]);
    assert!(!svc.get_card(&card.id).unwrap().is_blocked);

    // Session goes Idle -> first pass records idle_since; second pass past grace marks blocked.
    launcher.set_state(
        &sid,
        SessionState::Idle {
            turn: 2,
            reason: Some("Waiting for user choice".into()),
        },
    );
    let rec_idle1 = dispatcher
        .reconcile_active_sessions_at(t0 + 46, Duration::from_millis(25))
        .unwrap();
    assert!(rec_idle1.blocked.is_empty());
    thread::sleep(Duration::from_millis(35));
    let rec_idle2 = dispatcher
        .reconcile_active_sessions_at(t0 + 47, Duration::from_millis(25))
        .unwrap();
    assert_eq!(rec_idle2.blocked, vec![card.id.clone()]);
    assert_eq!(
        svc.get_card(&card.id).unwrap().blocked_kind.as_deref(),
        Some("waiting_input")
    );

    // Session crashes (exit code 1) while IN_PROGRESS -> stateless reconcile records failure & requeues.
    launcher.set_state(&sid, SessionState::Exited { code: Some(1) });
    let rec_fail = dispatcher
        .reconcile_active_sessions_at(t0 + 50, Duration::from_millis(25))
        .unwrap();
    assert_eq!(rec_fail.failed, vec![card.id.clone()]);
    let failed_card = svc.get_card(&card.id).unwrap();
    assert_eq!(failed_card.status, CardStatus::Todo);
    assert_eq!(failed_card.retry_count, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn direct_process_launcher_recovers_live_session_and_detects_exit_across_restart() {
    let tmp = TempDir::new("direct-restart");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.harnesses.insert(
        "sleep-direct".to_string(),
        HarnessConfig {
            name: "sleep-direct".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );

    // Process #1 launches a direct child and exits (dropping DirectProcessLauncher #1's in-memory map).
    let launcher1 = Arc::new(DirectProcessLauncher::new());
    let disp1 = FactoryDispatcher::new(Arc::clone(&svc), launcher1.clone());
    let mut req = NewCardRequest::new("Direct Restart Card", "Survive restart", repo.to_string_lossy());
    req.use_worktree = Some(false);
    req.harness = Some("sleep-direct".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = disp1.dispatch_card(&card.id, "cli-owner").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    assert!(sid.starts_with("direct:"));

    // Process #2 starts fresh with an EMPTY DirectProcessLauncher!
    let launcher2 = Arc::new(DirectProcessLauncher::new());
    let disp2 = FactoryDispatcher::new(Arc::clone(&svc), launcher2.clone());

    // Ownership verification: wrong card_id must NOT match this PID.
    assert_eq!(
        launcher2.session_state_for_card(&sid, "card-wrong").unwrap(),
        SessionState::NotFound
    );
    assert_eq!(
        launcher2.session_state_for_card(&sid, &card.id).unwrap(),
        SessionState::Running
    );

    // Simulate >90s downtime before Process #2 runs sweep_and_reconcile: live PID recovers lease!
    let future_now = out.card.lease_expires_at.unwrap() + 240;
    let (reconciled, swept) = disp2
        .sweep_and_reconcile_detailed_at(future_now, DEFAULT_IDLE_BLOCK_GRACE)
        .unwrap();
    assert_eq!(reconciled.leases_recovered, vec![card.id.clone()]);
    assert!(swept.is_empty());
    assert_eq!(svc.get_card(&card.id).unwrap().status, CardStatus::InProgress);

    // Terminate the child via Process #2 (verifying MID_CARD_ID guard).
    assert!(!launcher2.terminate_for_card(&sid, "card-wrong", true).unwrap());
    assert!(launcher2.terminate_for_card(&sid, &card.id, true).unwrap());

    // Wait briefly for OS termination (reaped via launcher1 or observed as zombie/gone via /proc).
    let mut exited = false;
    for _ in 0..40 {
        let _ = launcher1.session_state(&sid);
        if launcher2.session_state_for_card(&sid, &card.id).unwrap() == SessionState::NotFound {
            exited = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(exited, "terminated direct process should report NotFound on fresh launcher");

    // Next stateless reconcile detects the vanished process and requeues the card cleanly.
    let rec_after_exit = disp2.reconcile_active_sessions().unwrap();
    assert_eq!(rec_after_exit.failed, vec![card.id.clone()]);
    let final_card = svc.get_card(&card.id).unwrap();
    assert_eq!(final_card.status, CardStatus::Todo);
    assert_eq!(final_card.retry_count, 1);
}

#[test]
fn cli_board_watch_once_reports_reconcile_and_sweep_json() {
    let tmp = TempDir::new("cli-watch");
    let state_str = tmp.path().join("state").to_string_lossy().to_string();

    let out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "watch-host",
        "--direct",
        "board",
        "watch",
        "--once",
        "--json",
    ])
    .unwrap();
    let val: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(val["reconciled"]["heartbeated"].is_array());
    assert!(val["reconciled"]["leases_recovered"].is_array());
    assert!(val["reconciled"]["guardrail_tripped"].is_array());
    assert!(val["swept"].is_array());
}

#[test]
fn guardrails_active_runtime_stops_runaway_with_zero_auto_retry_while_idle_stays_safe() {
    let tmp = TempDir::new("guardrail-runtime-vs-idle");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_runtime_secs = Some(60);
    cfg.max_idle_secs = None; // Default: idle/blocked agents stay alive indefinitely!
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new(
        "Long Waiting Then Runaway",
        "Tests active vs idle guardrail separation",
        repo.to_string_lossy(),
    );
    req.use_worktree = Some(false);
    req.harness = Some("mock".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "worker-g1").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    let t0 = out.card.telemetry.last_state_at.unwrap();

    // 1. Run actively for 30s -> below 60s cap, stays IN_PROGRESS.
    let rec1 = dispatcher
        .reconcile_active_sessions_at(t0 + 30, Duration::from_millis(5))
        .unwrap();
    assert!(rec1.guardrail_tripped.is_empty());
    let c1 = svc.get_card(&card.id).unwrap();
    assert_eq!(c1.status, CardStatus::InProgress);
    assert_eq!(c1.telemetry.active_secs, 30);
    assert_eq!(c1.telemetry.run_active_secs, 30);

    // 2. Session goes Idle and sits idle for 600s (10x the active runtime cap!).
    //    Because max_idle_secs is None and idle time does NOT count toward max_runtime_secs,
    //    the idle agent MUST stay alive and NOT trip or auto-retry.
    launcher.set_state(
        &sid,
        SessionState::Idle {
            turn: 2,
            reason: Some("Waiting on user".into()),
        },
    );
    let rec_idle_enter = dispatcher
        .reconcile_active_sessions_at(t0 + 30, Duration::from_millis(5))
        .unwrap();
    assert!(rec_idle_enter.guardrail_tripped.is_empty());
    let rec_idle_long = dispatcher
        .reconcile_active_sessions_at(t0 + 630, Duration::from_millis(5))
        .unwrap();
    assert!(rec_idle_long.guardrail_tripped.is_empty());
    let c_idle = svc.get_card(&card.id).unwrap();
    assert_eq!(c_idle.status, CardStatus::InProgress);
    assert_eq!(c_idle.telemetry.active_secs, 30);
    assert_eq!(c_idle.telemetry.idle_secs, 600);
    assert_eq!(c_idle.telemetry.run_idle_secs, 600);
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Idle {
        turn: 2,
        reason: Some("Waiting on user".into()),
    });

    // 3. Session transitions to Blocked for 200s -> still never trips max_runtime_secs.
    launcher.set_state(
        &sid,
        SessionState::Blocked {
            kind: Some("permission".into()),
            reason: Some("Need approval".into()),
        },
    );
    let _ = dispatcher
        .reconcile_active_sessions_at(t0 + 630, Duration::from_millis(5))
        .unwrap();
    let rec_blk = dispatcher
        .reconcile_active_sessions_at(t0 + 830, Duration::from_millis(5))
        .unwrap();
    assert!(rec_blk.guardrail_tripped.is_empty());
    let c_blk = svc.get_card(&card.id).unwrap();
    assert_eq!(c_blk.telemetry.blocked_secs, 200);
    assert_eq!(c_blk.telemetry.run_idle_secs, 800);

    // 4. Session resumes Running -> run_idle_secs resets to 0; 30s later total active = 60s -> TRIPS!
    launcher.set_state(&sid, SessionState::Running);
    let _ = dispatcher
        .reconcile_active_sessions_at(t0 + 830, Duration::from_millis(5))
        .unwrap();
    assert_eq!(svc.get_card(&card.id).unwrap().telemetry.run_idle_secs, 0);

    let rec_trip = dispatcher
        .reconcile_active_sessions_at(t0 + 860, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec_trip.guardrail_tripped, vec![card.id.clone()]);
    assert!(rec_trip.heartbeated.is_empty());

    // Verify zero auto-retry, session terminated, human attention required, WIP freed!
    let tripped = svc.get_card(&card.id).unwrap();
    assert_eq!(tripped.status, CardStatus::Todo);
    assert!(tripped.needs_human_attention);
    assert_eq!(tripped.retry_count, 0, "guardrail trip must NEVER auto-retry");
    assert_eq!(tripped.lease_owner, None);
    assert_eq!(tripped.herdr_session_id, None);
    assert_eq!(tripped.guardrail_kind.as_deref(), Some("max_runtime"));
    assert!(tripped.guardrail_reason.is_some());
    assert_eq!(tripped.telemetry.active_secs, 60);
    assert_eq!(tripped.telemetry.idle_secs, 600);
    assert_eq!(tripped.telemetry.blocked_secs, 200);
    assert!(!launcher.session_state(&sid).unwrap().is_live());

    // Auto-claim must refuse the guardrail-paused card.
    assert!(matches!(
        svc.claim_next("worker-2", &ActorKind::agent("worker-2")),
        Err(KanbanError::NothingToClaim)
    ));

    // Verify typed audit event.
    let evs = svc.list_card_events(&card.id).unwrap();
    let g_ev = evs
        .iter()
        .find(|e| e.event_type == "guardrail_tripped")
        .expect("guardrail_tripped event must be recorded");
    let payload: serde_json::Value = serde_json::from_str(&g_ev.payload_json).unwrap();
    assert_eq!(payload["guardrail"], "max_runtime");
    assert_eq!(payload["auto_retry"], false);
    assert_eq!(payload["active_secs"], 60);
    assert_eq!(payload["idle_secs"], 600);
    assert_eq!(payload["blocked_secs"], 200);

    // Human clears attention & requeues: current-run counters reset, cumulative telemetry preserved!
    let requeued = svc
        .clear_attention_and_requeue(&card.id, &ActorKind::human("davor"), Some("Increased scope"))
        .unwrap();
    assert!(!requeued.needs_human_attention);
    assert_eq!(requeued.guardrail_kind, None);
    assert_eq!(requeued.telemetry.run_active_secs, 0);
    assert_eq!(requeued.telemetry.active_secs, 60);
    assert_eq!(requeued.telemetry.idle_secs, 600);
    assert_eq!(requeued.telemetry.blocked_secs, 200);
}

#[test]
fn guardrails_optional_max_idle_per_card_overrides_and_usage_budget_hooks() {
    let tmp = TempDir::new("guardrail-overrides-usage");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 4;
    cfg.max_runtime_secs = Some(60);
    cfg.max_idle_secs = None;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // Card A: explicit max_runtime_secs = Some(0) disables the board's 60s active runtime cap.
    let mut req_a = NewCardRequest::new("Unlimited Runtime Card", "Override to 0", repo.to_string_lossy());
    req_a.use_worktree = Some(false);
    req_a.harness = Some("mock".into());
    req_a.guardrails.max_runtime_secs = Some(0);
    let card_a = svc.create_card(req_a, &ActorKind::human("davor")).unwrap();
    let out_a = dispatcher.dispatch_card(&card_a.id, "w-a").unwrap();

    // Card B: per-card opt-in max_idle_secs = Some(120).
    let mut req_b = NewCardRequest::new("Idle Capped Card", "Opt-in idle cap", repo.to_string_lossy());
    req_b.use_worktree = Some(false);
    req_b.harness = Some("mock".into());
    req_b.guardrails.max_idle_secs = Some(120);
    let card_b = svc.create_card(req_b, &ActorKind::human("davor")).unwrap();
    let out_b = dispatcher.dispatch_card(&card_b.id, "w-b").unwrap();
    let sid_b = out_b.session.herdr_session_id.clone().unwrap();
    launcher.set_state(
        &sid_b,
        SessionState::Idle {
            turn: 1,
            reason: None,
        },
    );

    // Card C: per-card max_cost_usd = Some(1.50) using future-ready usage hook.
    let mut req_c = NewCardRequest::new("Budget Capped Card", "Cost cap hook", repo.to_string_lossy());
    req_c.use_worktree = Some(false);
    req_c.harness = Some("mock".into());
    req_c.guardrails.max_cost_usd = Some(1.50);
    let card_c = svc.create_card(req_c, &ActorKind::human("davor")).unwrap();
    let out_c = dispatcher.dispatch_card(&card_c.id, "w-c").unwrap();
    let sid_c = out_c.session.herdr_session_id.clone().unwrap();

    let t0 = out_a
        .card
        .telemetry
        .last_state_at
        .unwrap()
        .max(out_b.card.telemetry.last_state_at.unwrap())
        .max(out_c.card.telemetry.last_state_at.unwrap());

    // Record partial usage below cap ($0.75) then push over cap ($0.85 -> $1.60 total).
    svc.record_usage(&card_c.id, &ActorKind::agent("telemetry"), Some(5000), Some(1200), Some(0.75))
        .unwrap();
    svc.record_usage(&card_c.id, &ActorKind::agent("telemetry"), Some(4000), Some(1800), Some(0.85))
        .unwrap();

    // First reconcile at t0: Card C ($1.60 >= $1.50) trips `max_cost` IMMEDIATELY!
    let rec0 = dispatcher
        .reconcile_active_sessions_at(t0, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec0.guardrail_tripped, vec![card_c.id.clone()]);

    // Advance 150s:
    // - Card A (max_runtime_secs=0 override) must survive!
    // - Card B (Idle for 150s >= 120s) must trip `max_idle`!
    let rec = dispatcher
        .reconcile_active_sessions_at(t0 + 150, Duration::from_millis(5))
        .unwrap();

    assert!(!rec.guardrail_tripped.contains(&card_a.id));
    assert_eq!(rec.guardrail_tripped, vec![card_b.id.clone()]);

    let after_a = svc.get_card(&card_a.id).unwrap();
    assert_eq!(after_a.status, CardStatus::InProgress);
    assert_eq!(after_a.telemetry.active_secs, 150);

    let after_b = svc.get_card(&card_b.id).unwrap();
    assert_eq!(after_b.status, CardStatus::Todo);
    assert!(after_b.needs_human_attention);
    assert_eq!(after_b.retry_count, 0);
    assert_eq!(after_b.guardrail_kind.as_deref(), Some("max_idle"));
    assert!(!launcher.session_state(&sid_b).unwrap().is_live());

    let after_c = svc.get_card(&card_c.id).unwrap();
    assert_eq!(after_c.status, CardStatus::Todo);
    assert!(after_c.needs_human_attention);
    assert_eq!(after_c.retry_count, 0);
    assert_eq!(after_c.guardrail_kind.as_deref(), Some("max_cost"));
    assert_eq!(after_c.telemetry.total_tokens(), Some(12_000));
    assert!((after_c.telemetry.cost_usd.unwrap() - 1.60).abs() < 1e-6);
    assert!(!launcher.session_state(&sid_c).unwrap().is_live());
}

#[test]
fn monitor_loop_enforces_active_runtime_guardrail_and_terminates_direct_process() {
    let tmp = TempDir::new("monitor-guardrail-direct");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_runtime_secs = Some(2);
    cfg.harnesses.insert(
        "sleeper".into(),
        HarnessConfig {
            name: "sleeper".into(),
            executable: "sh".into(),
            args_template: vec!["-c".into(), "sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(DirectProcessLauncher::new());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new("Runaway Direct Job", "Sleeps forever", repo.to_string_lossy());
    req.use_worktree = Some(false);
    req.harness = Some("sleeper".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "w-mon").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    let handle = dispatcher.spawn_monitor(
        card.id.clone(),
        "w-mon".into(),
        sid.clone(),
        Some(Duration::from_millis(250)),
    );
    handle.wait().unwrap();

    let final_card = svc.get_card(&card.id).unwrap();
    assert_eq!(final_card.status, CardStatus::Todo);
    assert!(final_card.needs_human_attention);
    assert_eq!(final_card.retry_count, 0);
    assert_eq!(final_card.guardrail_kind.as_deref(), Some("max_runtime"));
    assert_eq!(final_card.herdr_session_id, None);
    assert!(final_card.telemetry.active_secs >= 2);
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. } | SessionState::NotFound
    ));
}

#[test]
fn submit_review_flushes_pending_active_duration_and_cli_guardrails_usage_roundtrip() {
    let tmp = TempDir::new("cli-guardrails-roundtrip");
    let repo = init_temp_git_repo(tmp.path());
    let state_str = tmp.path().join("state").to_string_lossy().to_string();

    // 1. Default board guardrails via CLI: runtime=3600s, idle=None.
    let g_default = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "g-host",
        "board",
        "guardrails",
        "--json",
    ])
    .unwrap();
    let g_val: serde_json::Value = serde_json::from_str(&g_default).unwrap();
    assert_eq!(g_val["max_runtime_secs"], 3600);
    assert!(g_val["max_idle_secs"].is_null());

    // 2. Update board guardrails via CLI and verify persistence in status output.
    let g_updated = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "g-host",
        "board",
        "guardrails",
        "--max-runtime-secs",
        "900",
        "--max-idle-secs",
        "0",
        "--json",
    ])
    .unwrap();
    let g_upd: serde_json::Value = serde_json::from_str(&g_updated).unwrap();
    assert_eq!(g_upd["max_runtime_secs"], 900);
    assert!(g_upd["max_idle_secs"].is_null());

    let status_txt = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "g-host",
        "board",
        "status",
    ])
    .unwrap();
    assert!(status_txt.contains("Guardrails: runtime=15m | idle=off"));

    // 3. Create card with per-card overrides via CLI + record usage via CLI.
    let created_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "g-host",
        "board",
        "create",
        "--title",
        "CLI Guardrail Card",
        "--spec",
        "Test CLI flags",
        "--repo",
        &repo.to_string_lossy(),
        "--max-runtime-secs",
        "1800",
        "--max-idle-secs",
        "300",
        "--json",
    ])
    .unwrap();
    let created: mid_kanban::Card = serde_json::from_str(&created_json).unwrap();
    assert_eq!(created.guardrails.max_runtime_secs, Some(1800));
    assert_eq!(created.guardrails.max_idle_secs, Some(300));

    let usage_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "g-host",
        "board",
        "usage",
        &created.id,
        "--input-tokens",
        "1000",
        "--output-tokens",
        "250",
        "--cost-usd",
        "0.05",
        "--json",
    ])
    .unwrap();
    let used: mid_kanban::Card = serde_json::from_str(&usage_json).unwrap();
    assert_eq!(used.telemetry.input_tokens, Some(1000));
    assert_eq!(used.telemetry.output_tokens, Some(250));
    assert!((used.telemetry.cost_usd.unwrap() - 0.05).abs() < 1e-6);

    // 4. Verify submit_review flushes pending active duration even without intermediate polls.
    let mut cfg = FactoryConfig::for_dir(tmp.path().join("state"), "g-host");
    cfg.max_wip = 4;
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let t0 = 1_798_500_000i64;
    let claimed = svc
        .claim_card_at(Some(&created.id), "w-flush", &ActorKind::agent("w-flush"), t0)
        .unwrap();
    assert_eq!(claimed.telemetry.last_state_at, Some(t0));
    let reviewed = svc
        .store()
        .submit_review(
            &created.id,
            &ActorKind::agent("w-flush"),
            "Completed quickly",
            None,
            t0 + 45,
        )
        .unwrap();
    assert_eq!(reviewed.status, CardStatus::InReview);
    assert_eq!(reviewed.telemetry.active_secs, 45);
    assert_eq!(reviewed.telemetry.last_state_at, None);
}

#[test]
fn reorder_card_changes_priority_order_and_claim_next_picks_top() {
    let tmp = TempDir::new("reorder-priority");
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 2;
    let svc =
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let human = ActorKind::human("davor");

    let c1 = svc
        .create_card(NewCardRequest::new("First", "spec 1", "/tmp"), &human)
        .unwrap();
    let c2 = svc
        .create_card(NewCardRequest::new("Second", "spec 2", "/tmp"), &human)
        .unwrap();
    let c3 = svc
        .create_card(NewCardRequest::new("Third", "spec 3", "/tmp"), &human)
        .unwrap();

    // Initial order is creation order (0, 1, 2).
    let initial: Vec<String> = svc
        .list_cards(Some(CardStatus::Todo))
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(initial, vec![c1.id.clone(), c2.id.clone(), c3.id.clone()]);

    // Drag c3 to top (index 0) -> [c3, c1, c2].
    let moved = svc.reorder_card(&c3.id, 0, &human).unwrap();
    assert_eq!(moved.sort_order, 0);
    let after_top: Vec<String> = svc
        .list_cards(Some(CardStatus::Todo))
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(after_top, vec![c3.id.clone(), c1.id.clone(), c2.id.clone()]);

    // Verify audit event was recorded.
    let evs = svc.list_card_events(&c3.id).unwrap();
    let reorder_ev = evs
        .iter()
        .find(|e| e.event_type == "card_reordered")
        .expect("card_reordered event must be logged");
    let payload: serde_json::Value = serde_json::from_str(&reorder_ev.payload_json).unwrap();
    assert_eq!(payload["status"], "TODO");
    assert_eq!(payload["from_index"], 2);
    assert_eq!(payload["to_index"], 0);

    // Reordering to same position is an idempotent no-op (does not add another event).
    let ev_count_before = evs.len();
    let noop = svc.reorder_card(&c3.id, 0, &human).unwrap();
    assert_eq!(noop.sort_order, 0);
    assert_eq!(svc.list_card_events(&c3.id).unwrap().len(), ev_count_before);

    // Drag c3 down to bottom (clamped out-of-bounds index 99 -> index 2) -> [c1, c2, c3].
    let moved_bot = svc.reorder_card(&c3.id, 99, &human).unwrap();
    assert_eq!(moved_bot.sort_order, 2);
    let after_bot: Vec<String> = svc
        .list_cards(Some(CardStatus::Todo))
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(after_bot, vec![c1.id.clone(), c2.id.clone(), c3.id.clone()]);

    // Move c2 to top (index 0) -> [c2, c1, c3], and verify claim_next picks c2 first!
    svc.reorder_card(&c2.id, 0, &human).unwrap();
    let claimed = svc
        .claim_next("worker-1", &ActorKind::agent("worker-1"))
        .unwrap();
    assert_eq!(
        claimed.id, c2.id,
        "claim_next must pick the highest-priority (top) TODO card"
    );

    // Next claim_next picks c1 (the next top TODO card).
    let claimed2 = svc
        .claim_next("worker-2", &ActorKind::agent("worker-2"))
        .unwrap();
    assert_eq!(claimed2.id, c1.id);

    // Reordering within IN_PROGRESS works independently without affecting TODO.
    let prog_before: Vec<String> = svc
        .list_cards(Some(CardStatus::InProgress))
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(prog_before, vec![c2.id.clone(), c1.id.clone()]);
    svc.reorder_card(&c1.id, 0, &human).unwrap();
    let prog_after: Vec<String> = svc
        .list_cards(Some(CardStatus::InProgress))
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(prog_after, vec![c1.id.clone(), c2.id.clone()]);
    assert_eq!(svc.list_cards(Some(CardStatus::Todo)).unwrap()[0].id, c3.id);
}

#[test]
fn verification_gate_bounces_dirty_worktree_and_failing_commands_with_stderr_before_review() {
    let tmp = TempDir::new("verify-gate");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    // Configure board verification commands: a passing check + a check asserting "PASS_TOKEN" in check.txt.
    let vcfg = mid_kanban::VerificationConfig {
        require_clean_worktree: true,
        commands: vec![
            mid_kanban::VerificationCommand::new("echo-ok", "echo build-ok"),
            mid_kanban::VerificationCommand::new(
                "unit-check",
                "grep -q PASS_TOKEN check.txt || (echo 'ERROR: PASS_TOKEN missing from check.txt' >&2; exit 1)",
            ),
        ],
        pre_review: mid_kanban::PreReviewConfig::default(),
    };
    let saved = svc.set_verification_config(&vcfg).unwrap();
    assert_eq!(saved.commands.len(), 2);

    let card = svc
        .create_card(
            NewCardRequest::new("Verified Feature", "Must pass gate", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card.id, "w-ver", &ActorKind::agent("w-ver"))
        .unwrap();
    let wt = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w-ver"))
        .unwrap();

    // 1. Dirty worktree bounces before running shell commands or entering IN_REVIEW.
    std::fs::write(wt.join("check.txt"), "BROKEN\n").unwrap();
    let dirty_err = svc
        .submit_review(&card.id, &ActorKind::agent("w-ver"), "Trying dirty", None)
        .unwrap_err();
    match dirty_err {
        KanbanError::VerificationFailed { ref report, .. } => {
            assert!(!report.passed);
            assert_eq!(report.steps.len(), 1);
            assert_eq!(report.steps[0].name, "clean-worktree");
            assert!(report.steps[0].stderr.contains("check.txt"));
        }
        other => panic!("expected VerificationFailed on dirty worktree, got {other}"),
    }
    assert_eq!(svc.get_card(&card.id).unwrap().status, CardStatus::InProgress);

    // 2. Commit failing code -> clean-worktree passes, echo-ok passes, unit-check fails with stderr!
    run_git_ok(&wt, &["add", "check.txt"]);
    run_git_ok(&wt, &["commit", "-m", "Add broken check.txt"]);
    let fail_err = svc
        .submit_review(&card.id, &ActorKind::agent("w-ver"), "Trying failing code", None)
        .unwrap_err();
    let err_display = fail_err.to_string();
    assert!(err_display.contains("PASS_TOKEN missing from check.txt"));
    match fail_err {
        KanbanError::VerificationFailed { ref report, .. } => {
            assert!(!report.passed);
            assert_eq!(report.steps.len(), 4);
            assert!(report.steps[0].passed); // clean-worktree
            assert_eq!(report.steps[1].name, "merge-readiness");
            assert!(report.steps[1].passed); // merge-readiness
            assert!(report.steps[2].passed); // echo-ok
            assert!(!report.steps[3].passed); // unit-check
            assert_eq!(report.steps[3].exit_code, Some(1));
            assert!(report.steps[3].stderr.contains("PASS_TOKEN missing"));
        }
        other => panic!("expected VerificationFailed on failing check, got {other}"),
    }
    assert_eq!(svc.get_card(&card.id).unwrap().status, CardStatus::InProgress);
    let evs_after_fail = svc.list_card_events(&card.id).unwrap();
    assert!(evs_after_fail.iter().any(|e| e.event_type == "verification_failed"));

    // 3. Fix check.txt, commit, re-submit -> passes gate and transitions to IN_REVIEW!
    std::fs::write(wt.join("check.txt"), "PASS_TOKEN\n").unwrap();
    run_git_ok(&wt, &["add", "check.txt"]);
    run_git_ok(&wt, &["commit", "-m", "Fix check.txt with PASS_TOKEN"]);
    let reviewed = svc
        .submit_review(&card.id, &ActorKind::agent("w-ver"), "All green now", None)
        .unwrap();
    assert_eq!(reviewed.status, CardStatus::InReview);
    assert_eq!(reviewed.review_stage, mid_kanban::ReviewStage::ReadyForHuman);
    let evs = svc.list_card_events(&card.id).unwrap();
    assert!(evs.iter().any(|e| e.event_type == "verification_passed"));
    assert!(evs.iter().any(|e| e.event_type == "submitted_for_review"));
}

#[test]
fn verification_config_layering_repo_file_per_card_override_and_timeout() {
    let tmp = TempDir::new("verify-layering");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    // 1. Repo-local `.mid-factory.json` overrides board commands.
    std::fs::write(
        repo.join(mid_kanban::REPO_FACTORY_CONFIG_FILE),
        r#"{"require_clean_worktree": true, "commands": [{"name": "repo-lint", "command": "test -f ok.flag || (echo 'repo-lint failed' >&2; exit 2)", "timeout_secs": 30}]}"#,
    )
    .unwrap();
    run_git_ok(&repo, &["add", mid_kanban::REPO_FACTORY_CONFIG_FILE]);
    run_git_ok(&repo, &["commit", "-m", "Add .mid-factory.json"]);

    let c1 = svc
        .create_card(
            NewCardRequest::new("Repo Config Card", "Uses .mid-factory.json", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&c1.id, "w1", &ActorKind::agent("w1")).unwrap();
    let wt1 = svc.prepare_workdir(&c1.id, &ActorKind::agent("w1")).unwrap();
    let err = svc
        .submit_review(&c1.id, &ActorKind::agent("w1"), "Submit without flag", None)
        .unwrap_err();
    assert!(err.to_string().contains("repo-lint failed"));

    std::fs::write(wt1.join("ok.flag"), "1\n").unwrap();
    run_git_ok(&wt1, &["add", "ok.flag"]);
    run_git_ok(&wt1, &["commit", "-m", "Add ok.flag"]);
    assert_eq!(
        svc.submit_review(&c1.id, &ActorKind::agent("w1"), "With flag", None)
            .unwrap()
            .status,
        CardStatus::InReview
    );

    // 2. Per-card verification command overrides `.mid-factory.json` and enforces timeouts.
    let mut req2 = NewCardRequest::new("Timeout Card", "Times out fast", repo.to_string_lossy());
    req2.verification_commands = Some(vec![
        mid_kanban::VerificationCommand::new("slow-cmd", "sleep 5").with_timeout(1),
    ]);
    let c2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    svc.claim_card(&c2.id, "w2", &ActorKind::agent("w2")).unwrap();
    let _wt2 = svc.prepare_workdir(&c2.id, &ActorKind::agent("w2")).unwrap();
    let timeout_err = svc
        .submit_review(&c2.id, &ActorKind::agent("w2"), "Slow check", None)
        .unwrap_err();
    match timeout_err {
        KanbanError::VerificationFailed { ref report, .. } => {
            let failed = report.failed_step().expect("failed timeout step");
            assert_eq!(failed.name, "slow-cmd");
            assert!(failed.timed_out);
            assert!(failed.stderr.contains("timed out"));
        }
        other => panic!("expected VerificationFailed timeout, got {other}"),
    }
    assert_eq!(svc.get_card(&c2.id).unwrap().status, CardStatus::InProgress);
}

#[test]
fn review_preview_captures_commits_diff_stats_merge_readiness_and_conflicts() {
    let tmp = TempDir::new("review-preview");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    let card = svc
        .create_card(
            NewCardRequest::new("Diff Preview Card", "Add two commits", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card.id, "w1", &ActorKind::agent("w1")).unwrap();
    let wt = svc.prepare_workdir(&card.id, &ActorKind::agent("w1")).unwrap();

    // Commit 1: add new file
    std::fs::write(wt.join("feature.rs"), "pub fn answer() -> u32 {\n    42\n}\n").unwrap();
    run_git_ok(&wt, &["add", "feature.rs"]);
    run_git_ok(&wt, &["commit", "-m", "Add feature.rs"]);
    let sha1 = run_git_ok(&wt, &["rev-parse", "HEAD"]);

    // Commit 2: modify README.md
    std::fs::write(wt.join("README.md"), "# Test Repo\n\nUpdated by agent.\n").unwrap();
    run_git_ok(&wt, &["add", "README.md"]);
    run_git_ok(&wt, &["commit", "-m", "Update README.md"]);

    svc.submit_review(&card.id, &ActorKind::agent("w1"), "Implemented answer()", Some("pr#7"))
        .unwrap();

    // Full branch preview -> FastForward, 2 commits, 2 files, unified diff hunks, submission summary + verification report.
    let preview = svc.review_preview(&card.id, None).unwrap();
    assert_eq!(preview.merge_readiness, mid_kanban::MergeReadiness::FastForward);
    assert_eq!(preview.ahead_count, 2);
    assert_eq!(preview.behind_count, 0);
    assert!(!preview.is_dirty);
    assert_eq!(preview.commits.len(), 2);
    assert_eq!(preview.commits[0].subject, "Update README.md");
    assert_eq!(preview.commits[1].subject, "Add feature.rs");
    assert_eq!(preview.files.len(), 2);
    assert!(preview.total_additions >= 5);
    assert!(preview.diff_files.iter().any(|d| d.path == "feature.rs"
        && d.lines.iter().any(|l| l.contains("+pub fn answer()"))));
    assert_eq!(preview.latest_submission_summary.as_deref(), Some("Implemented answer()"));
    assert_eq!(preview.latest_diff_ref.as_deref(), Some("pr#7"));
    assert!(preview.latest_verification.as_ref().is_some_and(|r| r.passed));

    // Single-commit preview filters to commit 1 only.
    let single = svc.review_preview(&card.id, Some(&sha1)).unwrap();
    assert_eq!(single.selected_commit.as_deref(), Some(sha1.as_str()));
    assert_eq!(single.files.len(), 1);
    assert_eq!(single.files[0].path, "feature.rs");

    // Advance main with non-conflicting file -> CleanMerge & behind_count == 1.
    std::fs::write(repo.join("other.txt"), "main work\n").unwrap();
    run_git_ok(&repo, &["add", "other.txt"]);
    run_git_ok(&repo, &["commit", "-m", "Non-conflicting main commit"]);
    let clean_preview = svc.review_preview(&card.id, None).unwrap();
    assert_eq!(clean_preview.behind_count, 1);
    assert_eq!(clean_preview.merge_readiness, mid_kanban::MergeReadiness::CleanMerge);

    // Advance main with conflicting README.md edit -> Conflict predicted non-destructively!
    std::fs::write(repo.join("README.md"), "# Conflicting Main Header\n").unwrap();
    run_git_ok(&repo, &["add", "README.md"]);
    run_git_ok(&repo, &["commit", "-m", "Conflicting main README"]);
    let conflict_preview = svc.review_preview(&card.id, None).unwrap();
    assert_eq!(conflict_preview.behind_count, 2);
    match &conflict_preview.merge_readiness {
        mid_kanban::MergeReadiness::Conflict { files, .. } => {
            assert!(
                files.iter().any(|f| f.contains("README.md")),
                "expected README.md in conflict list, got {files:?}"
            );
        }
        other => panic!("expected MergeReadiness::Conflict, got {other:?}"),
    }
    // Repo must remain completely clean after dry-run conflict prediction.
    assert!(run_git_ok(&repo, &["status", "--porcelain"]).is_empty());
}

#[test]
fn pre_human_reviewer_stage_dispatches_bounces_passes_escalates_and_recovers_crash() {
    let tmp = TempDir::new("pre-review-stage");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // Enable verification command + optional pre-human QA/breaker stage (max 2 rounds).
    let vcfg = mid_kanban::VerificationConfig {
        require_clean_worktree: true,
        commands: vec![mid_kanban::VerificationCommand::new("ok", "true")],
        pre_review: mid_kanban::PreReviewConfig {
            enabled: true,
            harness: Some("mock".to_string()),
            role: "qa-breaker".to_string(),
            instructions: "Check for edge cases and missing tests.".to_string(),
            max_rounds: 2,
        },
    };
    svc.set_verification_config(&vcfg).unwrap();

    // --- Card 1: Reject Round 1 -> Bounce to live primary agent -> Pass Round 2 ---
    let mut req1 = NewCardRequest::new("Pre-Review Pass Flow", "Implement parser", repo.to_string_lossy());
    req1.harness = Some("mock".into());
    let c1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
    let d1 = dispatcher.dispatch_card(&c1.id, "worker-1").unwrap();
    let primary_sid = d1.session.herdr_session_id.clone().unwrap();

    std::fs::write(d1.workdir.join("parser.rs"), "pub fn parse() {}\n").unwrap();
    run_git_ok(&d1.workdir, &["add", "parser.rs"]);
    run_git_ok(&d1.workdir, &["commit", "-m", "Initial parser"]);

    // Submit review -> passes verification -> launches QA/breaker reviewer (stays IN_PROGRESS!).
    let sub1 = dispatcher
        .submit_review(&c1.id, &ActorKind::agent("worker-1"), "Parser ready", None)
        .unwrap();
    assert!(sub1.pre_review_dispatched);
    assert_eq!(sub1.card.status, CardStatus::InProgress);
    assert_eq!(sub1.card.review_stage, mid_kanban::ReviewStage::AutoReviewing);
    // Primary session MUST be preserved separately from reviewer session!
    assert_eq!(sub1.card.herdr_session_id.as_deref(), Some(primary_sid.as_str()));
    let qa_sid_1 = sub1.card.reviewer_session_id.clone().expect("reviewer session set");
    assert_ne!(qa_sid_1, primary_sid);

    // Verify reviewer prompt file contains spec, diff summary, custom instructions, and verdict commands.
    let qa_prompt_path = svc.config().prompts_dir().join(format!("{}-qa-r1.md", c1.id));
    let qa_prompt = std::fs::read_to_string(&qa_prompt_path).unwrap();
    assert!(qa_prompt.contains("qa-breaker"));
    assert!(qa_prompt.contains("Check for edge cases and missing tests."));
    assert!(qa_prompt.contains("pre-review-pass"));
    assert!(qa_prompt.contains("pre-review-reject"));
    assert!(qa_prompt.contains("parser.rs"));

    // Round 1: QA rejects with findings -> reviewer session terminated, findings bounced to live primary session!
    let bounce1 = dispatcher
        .pre_review_reject_and_bounce(
            &c1.id,
            &ActorKind::agent("qa-breaker"),
            "Missing empty-input handling in parser.rs",
            "worker-1",
        )
        .unwrap();
    assert!(!bounce1.escalated_to_human);
    assert_eq!(bounce1.card.status, CardStatus::InProgress);
    assert_eq!(bounce1.card.review_stage, mid_kanban::ReviewStage::AutoRejected);
    assert_eq!(bounce1.card.pre_review_rounds, 1);
    assert!(bounce1.card.reviewer_session_id.is_none());
    assert!(matches!(
        launcher.session_state(&qa_sid_1).unwrap(),
        SessionState::Exited { .. }
    ));
    let bounced_disp = bounce1.bounced_dispatch.expect("bounced to primary agent");
    assert!(bounced_disp.resumed);
    assert_eq!(
        bounced_disp.resume_strategy.as_deref(),
        Some("live_console_followup")
    );
    let followups = launcher.followups();
    assert!(
        followups
            .iter()
            .any(|(sid, msg)| sid == &primary_sid && msg.contains("Missing empty-input handling"))
    );

    // Primary agent fixes & re-submits -> Round 2 QA launches -> QA passes -> escalates to IN_REVIEW!
    std::fs::write(d1.workdir.join("parser.rs"), "pub fn parse(s: &str) -> bool { !s.is_empty() }\n").unwrap();
    run_git_ok(&d1.workdir, &["add", "parser.rs"]);
    run_git_ok(&d1.workdir, &["commit", "-m", "Handle empty input"]);

    let sub2 = dispatcher
        .submit_review(&c1.id, &ActorKind::agent("worker-1"), "Fixed empty input", None)
        .unwrap();
    assert!(sub2.pre_review_dispatched);
    let qa_sid_2 = sub2.card.reviewer_session_id.clone().unwrap();

    let passed_card = dispatcher
        .pre_review_pass(
            &c1.id,
            &ActorKind::agent("qa-breaker"),
            "Verified edge cases; safe for human review",
        )
        .unwrap();
    assert_eq!(passed_card.status, CardStatus::InReview);
    assert_eq!(passed_card.review_stage, mid_kanban::ReviewStage::ReadyForHuman);
    assert_eq!(
        passed_card.pre_review_summary.as_deref(),
        Some("Verified edge cases; safe for human review")
    );
    assert!(passed_card.reviewer_session_id.is_none());
    assert!(matches!(
        launcher.session_state(&qa_sid_2).unwrap(),
        SessionState::Exited { .. }
    ));
    // Primary session is still live until human approves!
    assert_eq!(launcher.session_state(&primary_sid).unwrap(), SessionState::Running);

    // --- Card 2: Max QA bounce rounds escalates to IN_REVIEW with needs_human_attention ---
    let mut req2 = NewCardRequest::new("Max Rounds Escalation", "Spec", repo.to_string_lossy());
    req2.harness = Some("mock".into());
    let c2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let _d2 = dispatcher.dispatch_card(&c2.id, "worker-2").unwrap();
    dispatcher
        .submit_review(&c2.id, &ActorKind::agent("worker-2"), "Try 1", None)
        .unwrap();
    let r1 = dispatcher
        .pre_review_reject_and_bounce(&c2.id, &ActorKind::agent("qa-breaker"), "Issue 1", "worker-2")
        .unwrap();
    assert!(!r1.escalated_to_human);
    dispatcher
        .submit_review(&c2.id, &ActorKind::agent("worker-2"), "Try 2", None)
        .unwrap();
    let r2 = dispatcher
        .pre_review_reject_and_bounce(&c2.id, &ActorKind::agent("qa-breaker"), "Still broken", "worker-2")
        .unwrap();
    assert!(r2.escalated_to_human);
    assert_eq!(r2.card.status, CardStatus::InReview);
    assert!(r2.card.needs_human_attention);
    assert_eq!(r2.card.pre_review_rounds, 2);

    // --- Card 3: QA crash without verdict escalates cleanly during reconcile ---
    let mut req3 = NewCardRequest::new("QA Crash Card", "Spec", repo.to_string_lossy());
    req3.harness = Some("mock".into());
    let c3 = svc.create_card(req3, &ActorKind::human("davor")).unwrap();
    let _d3 = dispatcher.dispatch_card(&c3.id, "worker-3").unwrap();
    let sub3 = dispatcher
        .submit_review(&c3.id, &ActorKind::agent("worker-3"), "Ready", None)
        .unwrap();
    let qa_sid_3 = sub3.card.reviewer_session_id.clone().unwrap();
    launcher.set_state(&qa_sid_3, SessionState::Exited { code: Some(137) });

    dispatcher.reconcile_active_sessions().unwrap();
    let after_crash = svc.get_card(&c3.id).unwrap();
    assert_eq!(after_crash.status, CardStatus::InReview);
    assert!(after_crash.needs_human_attention);
    assert!(after_crash.reviewer_session_id.is_none());
    assert!(
        after_crash
            .pre_review_summary
            .as_deref()
            .is_some_and(|s| s.contains("137"))
    );
}

#[test]
fn cli_verify_config_preview_and_pre_review_commands_end_to_end() {
    let tmp = TempDir::new("cli-gates");
    let state_s = tmp.path().join("state").to_string_lossy().to_string();
    let repo = init_temp_git_repo(tmp.path());
    let repo_s = repo.to_string_lossy().to_string();

    // 1. Configure verification command + pre-review via CLI.
    let cfg_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "verify-config",
        "--clean-worktree",
        "on",
        "--add-cmd",
        "unit=test -f verified.txt || (echo 'missing verified.txt' >&2; exit 1)",
        "--pre-review",
        "on",
        "--reviewer-harness",
        "mock",
        "--reviewer-role",
        "breaker",
        "--max-rounds",
        "2",
        "--json",
    ])
    .unwrap();
    let vcfg: mid_kanban::VerificationConfig = serde_json::from_str(&cfg_json).unwrap();
    assert!(vcfg.require_clean_worktree);
    assert_eq!(vcfg.commands.len(), 1);
    assert_eq!(vcfg.commands[0].name, "unit");
    assert!(vcfg.pre_review.enabled);
    assert_eq!(vcfg.pre_review.role, "breaker");

    // 2. Create, dispatch, and attempt review before creating verified.txt -> CLI bounces with stderr!
    let created_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "create",
        "--title",
        "CLI Gate Card",
        "--spec",
        "Create verified.txt",
        "--repo",
        &repo_s,
        "--harness",
        "mock",
        "--json",
    ])
    .unwrap();
    let card: mid_kanban::Card = serde_json::from_str(&created_json).unwrap();

    run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "dispatch",
        &card.id,
        "--owner",
        "cli-w",
    ])
    .unwrap();

    let fail_res = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "review",
        &card.id,
        "--actor",
        "agent:cli-w",
        "--summary",
        "Should bounce",
    ]);
    assert!(fail_res.is_err());
    assert!(fail_res.unwrap_err().to_string().contains("missing verified.txt"));

    // 3. Commit verified.txt in worktree -> board verify passes -> board review dispatches QA -> pre-review-pass moves to IN_REVIEW!
    let wt = tmp.path().join("state/worktrees").join(&card.id);
    std::fs::write(wt.join("verified.txt"), "ok\n").unwrap();
    run_git_ok(&wt, &["add", "verified.txt"]);
    run_git_ok(&wt, &["commit", "-m", "Add verified.txt"]);

    let ver_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "verify",
        &card.id,
        "--json",
    ])
    .unwrap();
    let rep: mid_kanban::VerificationReport = serde_json::from_str(&ver_json).unwrap();
    assert!(rep.passed);

    let rev_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "review",
        &card.id,
        "--actor",
        "agent:cli-w",
        "--summary",
        "Added verified.txt",
    ])
    .unwrap();
    assert!(rev_out.contains("pre-human reviewer"));

    let preview_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "preview",
        &card.id,
        "--json",
    ])
    .unwrap();
    let preview: mid_kanban::ReviewPreview = serde_json::from_str(&preview_json).unwrap();
    assert_eq!(preview.commits.len(), 1);
    assert_eq!(preview.files[0].path, "verified.txt");

    let pass_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_s,
        "--host-id",
        "gate-cli",
        "--direct",
        "board",
        "pre-review-pass",
        &card.id,
        "--actor",
        "agent:breaker",
        "--summary",
        "QA looks solid",
        "--json",
    ])
    .unwrap();
    let final_card: mid_kanban::Card = serde_json::from_str(&pass_json).unwrap();
    assert_eq!(final_card.status, CardStatus::InReview);
    assert_eq!(final_card.review_stage, mid_kanban::ReviewStage::ReadyForHuman);
}

#[test]
fn schema_v3_to_v5_migration_preserves_existing_cards_and_backfills_sort_order() {
    let tmp = TempDir::new("mig-v3-v5");
    let cfg = test_config(tmp.path());
    std::fs::create_dir_all(cfg.db_path().parent().unwrap()).unwrap();
    {
        let conn = rusqlite::Connection::open(cfg.db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
             CREATE TABLE cards (
                id TEXT PRIMARY KEY, host_id TEXT NOT NULL, title TEXT NOT NULL,
                spec TEXT NOT NULL, repo_path TEXT NOT NULL, base_branch TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('TODO', 'IN_PROGRESS', 'IN_REVIEW', 'DONE')),
                harness TEXT NOT NULL DEFAULT 'agy', use_worktree INTEGER NOT NULL DEFAULT 1,
                worktree_path TEXT, branch_name TEXT, weight INTEGER NOT NULL DEFAULT 1,
                est_ram_gb REAL, est_vram_gb REAL, herdr_session_id TEXT,
                harness_session_id TEXT, lease_owner TEXT, lease_expires_at INTEGER,
                heartbeat_at INTEGER, retry_count INTEGER NOT NULL DEFAULT 0,
                max_retries INTEGER NOT NULL DEFAULT 2,
                needs_human_attention INTEGER NOT NULL DEFAULT 0,
                is_blocked INTEGER NOT NULL DEFAULT 0, blocked_reason TEXT,
                blocked_kind TEXT, blocked_at INTEGER,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE TABLE card_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                card_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                actor TEXT NOT NULL, event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL, created_at INTEGER NOT NULL
             );
             CREATE TABLE board_settings (
                key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, 100), (2, 100), (3, 100);
             INSERT INTO cards (
                id, host_id, title, spec, repo_path, base_branch, status, harness,
                use_worktree, weight, retry_count, max_retries, needs_human_attention,
                is_blocked, created_at, updated_at
             ) VALUES
                ('card-legacyv3', 'test-host-01', 'Legacy v3 Card', 'Spec', '/tmp', 'main',
                 'IN_REVIEW', 'agy', 1, 1, 0, 2, 0, 0, 100, 100),
                ('card-b', 'test-host-01', 'Later', '', '/tmp', 'main',
                 'TODO', 'agy', 1, 1, 0, 2, 0, 0, 200, 200),
                ('card-a', 'test-host-01', 'Earlier', '', '/tmp', 'main',
                 'TODO', 'agy', 1, 1, 0, 2, 0, 0, 100, 100);",
        )
        .unwrap();
    }

    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let card = svc.get_card("card-legacyv3").unwrap();
    assert_eq!(card.title, "Legacy v3 Card");
    assert_eq!(card.status, CardStatus::InReview);
    assert_eq!(card.review_stage, mid_kanban::ReviewStage::None);
    assert!(card.reviewer_session_id.is_none());
    assert_eq!(card.pre_review_rounds, 0);
    assert_eq!(card.sort_order, 0);

    let todos = svc.list_cards(Some(CardStatus::Todo)).unwrap();
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[0].id, "card-a");
    assert_eq!(todos[0].sort_order, 0);
    assert_eq!(todos[1].id, "card-b");
    assert_eq!(todos[1].sort_order, 1);
}

#[test]
fn cli_board_reorder_updates_card_priority() {
    let tmp = TempDir::new("cli-reorder");
    let state_str = tmp.path().join("state").to_string_lossy().to_string();

    let create = |title: &str| -> String {
        let out = run_from_args([
            "mid-factory",
            "--state-dir",
            &state_str,
            "--host-id",
            "reorder-host",
            "board",
            "create",
            "--title",
            title,
            "--repo",
            "/tmp",
            "--json",
        ])
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        val["id"].as_str().unwrap().to_string()
    };

    let id1 = create("Alpha");
    let id2 = create("Beta");
    let id3 = create("Gamma");

    let out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "reorder-host",
        "board",
        "reorder",
        &id3,
        "--index",
        "0",
        "--json",
    ])
    .unwrap();
    let moved: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(moved["id"], id3);
    assert_eq!(moved["sort_order"], 0);

    let listed = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "reorder-host",
        "board",
        "list",
        "--status",
        "TODO",
        "--json",
    ])
    .unwrap();
    let arr: Vec<serde_json::Value> = serde_json::from_str(&listed).unwrap();
    let ids: Vec<&str> = arr.iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![id3.as_str(), id1.as_str(), id2.as_str()]);
}

#[test]
fn delete_card_allows_todo_and_in_progress_densifies_sort_order_cascades_events_and_rejects_review_or_done() {
    let tmp = TempDir::new("delete-todo-cards");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let human = ActorKind::human("davor");
    let agent = ActorKind::agent("worker-del");

    let mk = |title: &str| {
        let mut req = NewCardRequest::new(title, "spec", repo.to_string_lossy());
        req.use_worktree = Some(false);
        svc.create_card(req, &human).unwrap()
    };

    let c0 = mk("First TODO");
    let c1 = mk("Middle TODO");
    let c2 = mk("Third TODO");
    assert_eq!(c0.sort_order, 0);
    assert_eq!(c1.sort_order, 1);
    assert_eq!(c2.sort_order, 2);
    assert!(!svc.list_card_events(&c1.id).unwrap().is_empty());

    // 1. Non-human actor cannot delete a TODO card.
    let err = svc.delete_card(&c1.id, &agent).unwrap_err();
    assert!(
        matches!(err, KanbanError::HumanApprovalRequired { .. }),
        "expected HumanApprovalRequired, got {err:?}"
    );
    assert!(svc.get_card(&c1.id).is_ok());

    // 2. Human deletes middle TODO card -> removed, events cascaded, remaining sort_order densified.
    let deleted = svc.delete_card(&c1.id, &human).unwrap();
    assert_eq!(deleted.id, c1.id);
    assert_eq!(deleted.status, CardStatus::Todo);
    assert!(matches!(svc.get_card(&c1.id), Err(KanbanError::NotFound(_))));
    assert!(svc.list_card_events(&c1.id).unwrap().is_empty());

    let remaining = svc.list_cards(Some(CardStatus::Todo)).unwrap();
    let rem_ids_and_orders: Vec<(String, i64)> =
        remaining.iter().map(|c| (c.id.clone(), c.sort_order)).collect();
    assert_eq!(rem_ids_and_orders, vec![(c0.id.clone(), 0), (c2.id.clone(), 1)]);
    assert_eq!(svc.summary().unwrap().todo, 2);

    // 3. Deleting a non-existent card returns NotFound.
    assert!(matches!(
        svc.delete_card("card-doesnotexist", &human),
        Err(KanbanError::NotFound(_))
    ));

    // 4. Cards in IN_REVIEW and DONE cannot be deleted.
    svc.claim_card(&c0.id, "worker-del", &agent).unwrap();
    // Non-human actor also cannot delete an IN_PROGRESS card.
    assert!(matches!(
        svc.delete_card(&c0.id, &agent),
        Err(KanbanError::HumanApprovalRequired { .. })
    ));
    assert_eq!(svc.get_card(&c0.id).unwrap().status, CardStatus::InProgress);

    svc.submit_review(&c0.id, &agent, "ready for review", None)
        .unwrap();
    assert!(matches!(
        svc.delete_card(&c0.id, &human),
        Err(KanbanError::Validation(_))
    ));
    assert_eq!(svc.get_card(&c0.id).unwrap().status, CardStatus::InReview);

    svc.approve(&c0.id, &human, Some("LGTM")).unwrap();
    assert!(matches!(
        svc.delete_card(&c0.id, &human),
        Err(KanbanError::Validation(_))
    ));
    assert_eq!(svc.get_card(&c0.id).unwrap().status, CardStatus::Done);

    // 5. A requeued TODO card (even with needs_human_attention=true and a leftover git worktree)
    //    CAN be deleted and its leftover worktree directory + factory branch are cleaned up.
    let mut wt_req = NewCardRequest::new("Retryable Worktree Card", "spec", repo.to_string_lossy());
    wt_req.use_worktree = Some(true);
    wt_req.max_retries = Some(0);
    let wt_card = svc.create_card(wt_req, &human).unwrap();
    svc.claim_card(&wt_card.id, "worker-wt", &agent).unwrap();
    let wt_path = svc.prepare_workdir(&wt_card.id, &agent).unwrap();
    let wt_branch = svc.get_card(&wt_card.id).unwrap().branch_name.unwrap();
    assert!(wt_path.exists());
    let failed = svc.record_failure(&wt_card.id, &agent, "fatal error").unwrap();
    assert_eq!(failed.status, CardStatus::Todo);
    assert!(failed.needs_human_attention);

    let deleted_wt = svc.delete_card(&wt_card.id, &human).unwrap();
    assert_eq!(deleted_wt.id, wt_card.id);
    assert!(matches!(
        svc.get_card(&wt_card.id),
        Err(KanbanError::NotFound(_))
    ));
    assert!(
        !wt_path.exists(),
        "deleting a requeued TODO card should remove its leftover worktree"
    );
    let branch_exists = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{wt_branch}")])
        .status()
        .unwrap()
        .success();
    assert!(
        !branch_exists,
        "deleting a card should also delete its factory branch {wt_branch}"
    );
}

#[test]
fn dispatcher_delete_in_progress_stops_agent_and_qa_reviewer_cleans_worktree_branch_and_files() {
    let tmp = TempDir::new("dispatcher-delete-in-progress");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 2;
    cfg.harnesses.insert(
        "sleeper".to_string(),
        HarnessConfig {
            name: "sleeper".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "exec sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(DirectProcessLauncher::new());
    let disp = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());
    let human = ActorKind::human("davor");
    let agent = ActorKind::agent("worker-del-ip");

    let mk = |title: &str, use_wt: bool| {
        let mut req = NewCardRequest::new(title, "implement feature", repo.to_string_lossy());
        req.harness = Some("sleeper".to_string());
        req.use_worktree = Some(use_wt);
        svc.create_card(req, &human).unwrap()
    };

    let c1 = mk("In-Progress Worktree Card", true);
    let c2 = mk("Second In-Progress Card", false);
    let c3 = mk("Queued Next Card", false);

    // Dispatch c1 (spawns live process, creates worktree + factory branch + prompt + log).
    let d1 = disp.dispatch_card(&c1.id, "worker-1").unwrap();
    let primary_sid = d1.session.herdr_session_id.clone().unwrap();
    let wt_path = d1.workdir.clone();
    let branch_name = d1.card.branch_name.clone().unwrap();
    let prompt_file = d1.prompt_file.clone();
    let log_file = d1.session.log_path.clone().unwrap();

    // Dirty the worktree with both modified and untracked files to verify force cleanup.
    std::fs::write(wt_path.join("README.md"), "dirty uncommitted change\n").unwrap();
    std::fs::write(wt_path.join("untracked_scratch.txt"), "temp\n").unwrap();

    // Also attach a live QA reviewer session + QA prompt/log file to verify BOTH sessions & QA files are cleaned.
    let qa_prompt = svc.config().prompts_dir().join(format!("{}-qa-r1.md", c1.id));
    let qa_log = svc.config().logs_dir().join(format!("{}-qa-r1.log", c1.id));
    std::fs::write(&qa_prompt, "qa prompt").unwrap();
    let qa_cmd = DispatchCommand {
        program: "sh".to_string(),
        args: vec!["-c".to_string(), "exec sleep 30".to_string()],
        cwd: wt_path.clone(),
        env: BTreeMap::from([("MID_CARD_ID".to_string(), c1.id.clone())]),
        stdin_file: None,
    };
    let qa_launched = launcher
        .launch("factory-qa-test", &c1.id, &qa_cmd, &qa_log)
        .unwrap();
    let qa_sid = qa_launched.herdr_session_id.clone().unwrap();
    svc.store()
        .start_pre_review(
            &c1.id,
            Some(&qa_sid),
            "qa-breaker",
            "sleeper",
            Some("worker-1"),
            90,
            &ActorKind::system("test"),
            now_epoch_secs(),
        )
        .unwrap();

    // Claim c2 so IN_PROGRESS has 2 cards (at max_wip = 2) and c3 cannot yet be claimed.
    svc.claim_card(&c2.id, "worker-2", &agent).unwrap();
    assert!(matches!(
        svc.claim_card(&c3.id, "worker-3", &agent),
        Err(KanbanError::WipLimitReached { active: 2, max_wip: 2 })
    ));

    // Spawn a background monitor thread on c1 to verify it exits cleanly when c1 is deleted.
    let monitor = disp.spawn_monitor(
        c1.id.clone(),
        "worker-1".to_string(),
        primary_sid.clone(),
        Some(Duration::from_millis(50)),
    );

    assert!(launcher.session_state(&primary_sid).unwrap().is_live());
    assert!(launcher.session_state(&qa_sid).unwrap().is_live());
    assert!(wt_path.exists());
    assert!(prompt_file.exists());
    assert!(log_file.exists());
    assert!(qa_prompt.exists());
    assert!(qa_log.exists());

    // Non-human actor is refused and leaves everything untouched.
    assert!(matches!(
        disp.delete_card(&c1.id, &agent),
        Err(KanbanError::HumanApprovalRequired { .. })
    ));
    assert!(launcher.session_state(&primary_sid).unwrap().is_live());
    assert!(wt_path.exists());

    // Human deletes the IN_PROGRESS card via dispatcher.
    let outcome = disp.delete_card(&c1.id, &human).unwrap();
    assert_eq!(outcome.card.id, c1.id);
    assert_eq!(outcome.card.status, CardStatus::InProgress);
    assert!(!outcome.has_warnings(), "unexpected warnings: {outcome:?}");
    assert!(outcome.closed_session_ids.contains(&primary_sid));
    assert!(outcome.closed_session_ids.contains(&qa_sid));
    assert!(outcome.worktree_removed);
    assert!(outcome.branch_deleted);

    // Monitor exits cleanly with Ok(()) once the card disappears.
    monitor.wait().expect("monitor should exit cleanly when card is deleted");

    // Both primary and QA reviewer sessions are stopped.
    assert!(!launcher.session_state(&primary_sid).unwrap().is_live());
    assert!(!launcher.session_state(&qa_sid).unwrap().is_live());

    // Worktree, factory branch, prompt files, and log files are all cleaned up; main branch & repo remain intact.
    assert!(!wt_path.exists(), "worktree should be removed");
    assert!(!prompt_file.exists(), "primary prompt file should be removed");
    assert!(!log_file.exists(), "primary log file should be removed");
    assert!(!qa_prompt.exists(), "QA prompt file should be removed");
    assert!(!qa_log.exists(), "QA log file should be removed");
    assert!(repo.join("README.md").exists(), "main repo must remain untouched");

    let branch_exists = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch_name}"),
        ])
        .status()
        .unwrap()
        .success();
    assert!(!branch_exists, "factory branch {branch_name} should be deleted");
    let main_exists = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["show-ref", "--verify", "--quiet", "refs/heads/main"])
        .status()
        .unwrap()
        .success();
    assert!(main_exists, "base branch main must remain untouched");

    // DB state: c1 & events gone, c2 sort_order densified to 0, WIP slot freed for c3.
    assert!(matches!(svc.get_card(&c1.id), Err(KanbanError::NotFound(_))));
    assert!(svc.list_card_events(&c1.id).unwrap().is_empty());
    let in_prog = svc.list_cards(Some(CardStatus::InProgress)).unwrap();
    assert_eq!(in_prog.len(), 1);
    assert_eq!(in_prog[0].id, c2.id);
    assert_eq!(in_prog[0].sort_order, 0);

    // Reconciliation stays healthy and WIP slot is immediately available for c3.
    disp.reconcile_active_sessions().unwrap();
    let claimed_c3 = svc.claim_card(&c3.id, "worker-3", &agent).unwrap();
    assert_eq!(claimed_c3.status, CardStatus::InProgress);
}

#[test]
fn cli_board_delete_allows_todo_and_in_progress_and_rejects_in_review() {
    let tmp = TempDir::new("cli-delete");
    let repo = init_temp_git_repo(tmp.path());
    let repo_str = repo.to_string_lossy().to_string();
    let state_str = tmp.path().join("state").to_string_lossy().to_string();

    let create = |title: &str, no_worktree: bool| -> String {
        let mut args = vec![
            "mid-factory",
            "--state-dir",
            &state_str,
            "--host-id",
            "delete-host",
            "board",
            "create",
            "--title",
            title,
            "--repo",
            &repo_str,
            "--json",
        ];
        if no_worktree {
            args.push("--no-worktree");
        }
        let out = run_from_args(args).unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        val["id"].as_str().unwrap().to_string()
    };

    let id_todo = create("Disposable TODO", true);
    let id_active = create("Active In-Progress Card", false);
    let id_review = create("Protected Review Card", true);

    // 1. Delete TODO card via CLI succeeds and returns deleted card JSON.
    let del_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "delete-host",
        "board",
        "delete",
        &id_todo,
        "--json",
    ])
    .unwrap();
    let deleted: serde_json::Value = serde_json::from_str(&del_out).unwrap();
    assert_eq!(deleted["id"], id_todo);
    assert_eq!(deleted["status"], "TODO");

    // 2. Dispatch an IN_PROGRESS card with a real external direct process + git worktree,
    //    then delete it via CLI `--direct board delete` and verify process/worktree/branch cleanup.
    let mut cfg = FactoryConfig {
        state_dir: tmp.path().join("state"),
        host_id: "delete-host".to_string(),
        ..FactoryConfig::default()
    };
    cfg.harnesses.insert(
        "sleeper".to_string(),
        HarnessConfig {
            name: "sleeper".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "exec sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let human = ActorKind::human("davor");
    svc.update_card(
        &id_active,
        mid_kanban::UpdateCardRequest {
            harness: Some("sleeper".to_string()),
            ..mid_kanban::UpdateCardRequest::default()
        },
        &human,
    )
    .unwrap();
    let disp = FactoryDispatcher::new(Arc::clone(&svc), Arc::new(DirectProcessLauncher::new()));
    let dispatched = disp.dispatch_card(&id_active, "worker-cli").unwrap();
    let active_sid = dispatched.session.herdr_session_id.clone().unwrap();
    let active_wt = dispatched.workdir.clone();
    let active_branch = dispatched.card.branch_name.clone().unwrap();
    assert!(active_wt.exists());
    // Give the shell a moment to exec `sleep 30` so `/proc/<pid>/environ` is settled.
    std::thread::sleep(Duration::from_millis(50));

    let del_active_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "delete-host",
        "--direct",
        "board",
        "delete",
        &id_active,
    ])
    .unwrap();
    assert!(
        del_active_out.contains(&id_active)
            && del_active_out.contains("stopped session")
            && del_active_out.contains("removed worktree")
            && del_active_out.contains("deleted branch"),
        "unexpected CLI output: {del_active_out}"
    );
    assert!(matches!(
        svc.get_card(&id_active),
        Err(KanbanError::NotFound(_))
    ));
    assert!(!active_wt.exists(), "CLI delete should remove worktree");
    // Reap our in-test child handle via `session_state` and verify the OS process is no longer live.
    assert!(
        !disp
            .launcher()
            .session_state(&active_sid)
            .unwrap()
            .is_live(),
        "CLI delete should stop the external direct process"
    );
    let active_branch_exists = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{active_branch}"),
        ])
        .status()
        .unwrap()
        .success();
    assert!(
        !active_branch_exists,
        "CLI delete should delete factory branch {active_branch}"
    );

    // 3. Move remaining card into IN_REVIEW and verify CLI `board delete` still refuses it.
    svc.claim_card(&id_review, "worker-cli", &ActorKind::agent("worker-cli"))
        .unwrap();
    svc.submit_review(
        &id_review,
        &ActorKind::agent("worker-cli"),
        "ready for human review",
        None,
    )
    .unwrap();

    let err = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "delete-host",
        "board",
        "delete",
        &id_review,
    ])
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("only TODO or IN_PROGRESS cards can be deleted"),
        "unexpected error: {err}"
    );
}

#[test]
fn sequential_multi_ticket_merge_auto_resolves_conflicts_and_auto_merges_to_done() {
    let tmp = TempDir::new("seq-multi-merge");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 3;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // Dispatch 2 parallel cards from the same base commit on `main`.
    let mut req1 = NewCardRequest::new("Ticket A", "Add section A to README", repo.to_string_lossy());
    req1.harness = Some("mock".into());
    let c1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
    let d1 = dispatcher.dispatch_card(&c1.id, "worker-a").unwrap();

    let mut req2 = NewCardRequest::new("Ticket B", "Add section B to README", repo.to_string_lossy());
    req2.harness = Some("mock".into());
    let c2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let d2 = dispatcher.dispatch_card(&c2.id, "worker-b").unwrap();
    let sid2 = d2.session.herdr_session_id.clone().unwrap();

    // Both tickets modify the same line of README.md and submit cleanly to IN_REVIEW.
    std::fs::write(d1.workdir.join("README.md"), "# Test Repo\nLine from Ticket A\n").unwrap();
    run_git_ok(&d1.workdir, &["add", "README.md"]);
    run_git_ok(&d1.workdir, &["commit", "-m", "Ticket A edits README"]);
    let sub1 = dispatcher
        .submit_review(&c1.id, &ActorKind::agent("worker-a"), "Ticket A ready", None)
        .unwrap();
    assert_eq!(sub1.card.status, CardStatus::InReview);

    std::fs::write(d2.workdir.join("README.md"), "# Test Repo\nLine from Ticket B\n").unwrap();
    run_git_ok(&d2.workdir, &["add", "README.md"]);
    run_git_ok(&d2.workdir, &["commit", "-m", "Ticket B edits README"]);
    let sub2 = dispatcher
        .submit_review(&c2.id, &ActorKind::agent("worker-b"), "Ticket B ready", None)
        .unwrap();
    assert_eq!(sub2.card.status, CardStatus::InReview);

    // 1. Human approves Ticket A -> merges cleanly to main and moves to DONE.
    let app1 = dispatcher
        .approve(&c1.id, &ActorKind::human("davor"), Some("Ship A"))
        .unwrap();
    assert_eq!(app1.card.status, CardStatus::Done);
    assert!(!app1.is_resolving_conflicts());
    assert!(app1.merge.is_some());
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "# Test Repo\nLine from Ticket A\n"
    );

    // 2. Human approves Ticket B -> hits merge conflict with main, automatically resumes live
    //    session with conflict-resolution instructions, and queues pending human approval!
    let app2 = dispatcher
        .approve(&c2.id, &ActorKind::human("davor"), Some("Ship B"))
        .unwrap();
    assert!(app2.is_resolving_conflicts());
    assert!(app2.merge.is_none());
    assert!(app2.conflict_files.iter().any(|f| f.contains("README.md")));
    assert_eq!(app2.card.status, CardStatus::InProgress);
    assert_eq!(app2.card.review_stage, mid_kanban::ReviewStage::ResolvingConflicts);
    assert_eq!(app2.card.pending_approval_actor.as_deref(), Some("human:davor"));
    assert_eq!(app2.card.pending_approval_note.as_deref(), Some("Ship B"));
    assert_eq!(app2.card.conflict_resolution_rounds, 1);
    assert_eq!(launcher.session_state(&sid2).unwrap(), SessionState::Running);

    let followups = launcher.followups();
    assert!(
        followups.iter().any(|(sid, msg)| {
            sid == &sid2
                && msg.contains("README.md")
                && msg.contains("git merge main")
                && msg.contains("AUTO-MERGE QUEUED")
        }),
        "expected conflict resolution follow-up to {sid2}, got {followups:?}"
    );

    // 3. If Ticket B's agent tries submitting review BEFORE merging main, the verification gate
    //    catches the merge conflict immediately and keeps the card IN_PROGRESS!
    let early_err = dispatcher
        .submit_review(&c2.id, &ActorKind::agent("worker-b"), "Forgot to merge", None)
        .unwrap_err();
    match early_err {
        KanbanError::VerificationFailed { ref report, .. } => {
            assert!(!report.passed);
            assert!(report.steps.iter().any(|s| s.name == "merge-readiness" && !s.passed));
        }
        other => panic!("expected VerificationFailed on unresolved merge conflict, got {other:?}"),
    }
    assert_eq!(svc.get_card(&c2.id).unwrap().status, CardStatus::InProgress);
    assert!(svc.get_card(&c2.id).unwrap().has_pending_approval());

    // 4. Ticket B's agent runs `git merge main`, resolves conflict preserving both A and B,
    //    commits, and re-submits -> verification passes AND auto-merges straight to DONE!
    let merge_out = Command::new("git")
        .arg("-C")
        .arg(&d2.workdir)
        .args(["merge", "main"])
        .output()
        .unwrap();
    assert!(!merge_out.status.success(), "expected git merge main to conflict");
    std::fs::write(
        d2.workdir.join("README.md"),
        "# Test Repo\nLine from Ticket A\nLine from Ticket B\n",
    )
    .unwrap();
    run_git_ok(&d2.workdir, &["add", "README.md"]);
    run_git_ok(&d2.workdir, &["commit", "--no-edit"]);

    let final_sub = dispatcher
        .submit_review(
            &c2.id,
            &ActorKind::agent("worker-b"),
            "Merged main and resolved README.md",
            None,
        )
        .unwrap();
    assert_eq!(final_sub.card.status, CardStatus::Done);
    assert!(!final_sub.card.has_pending_approval());
    assert!(final_sub.auto_merged.is_some());
    assert!(final_sub.auto_merge_deferred_reason.is_none());
    assert!(matches!(
        launcher.session_state(&sid2).unwrap(),
        SessionState::Exited { .. }
    ));
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "# Test Repo\nLine from Ticket A\nLine from Ticket B\n"
    );

    let evs2 = svc.list_card_events(&c2.id).unwrap();
    assert!(evs2.iter().any(|e| e.event_type == "conflict_resolution_requested"));
    assert!(evs2.iter().any(|e| e.event_type == "branch_merged"));
    assert!(evs2.iter().any(|e| e.event_type == "auto_merge_completed"));
}

#[test]
fn one_click_resolve_conflicts_returns_to_in_review_and_cancel_auto_merge_works() {
    let tmp = TempDir::new("resolve-and-cancel");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 3;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    // Part 1: 1-click `resolve_conflicts` (no auto-merge) returns to IN_REVIEW after resolution.
    let mut req1 = NewCardRequest::new("Manual Resolve", "Edit README", repo.to_string_lossy());
    req1.harness = Some("mock".into());
    let c1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
    let d1 = dispatcher.dispatch_card(&c1.id, "w1").unwrap();
    let sid1 = d1.session.herdr_session_id.clone().unwrap();

    std::fs::write(d1.workdir.join("README.md"), "# Agent 1 README\n").unwrap();
    run_git_ok(&d1.workdir, &["add", "README.md"]);
    run_git_ok(&d1.workdir, &["commit", "-m", "Agent 1 README"]);
    dispatcher
        .submit_review(&c1.id, &ActorKind::agent("w1"), "Ready 1", None)
        .unwrap();

    // Advance main with a conflicting edit.
    std::fs::write(repo.join("README.md"), "# Main README v2\n").unwrap();
    run_git_ok(&repo, &["add", "README.md"]);
    run_git_ok(&repo, &["commit", "-m", "Main v2"]);

    let res1 = dispatcher
        .resolve_conflicts(&c1.id, &ActorKind::human("davor"), "w1")
        .unwrap();
    assert_eq!(res1.card.status, CardStatus::InProgress);
    assert_eq!(res1.card.review_stage, mid_kanban::ReviewStage::ResolvingConflicts);
    assert!(!res1.card.has_pending_approval());
    assert_eq!(res1.resume_strategy.as_deref(), Some("live_console_followup"));

    // Resolve conflict and re-submit -> returns to IN_REVIEW (NOT DONE).
    let _ = Command::new("git")
        .arg("-C")
        .arg(&d1.workdir)
        .args(["merge", "main"])
        .output()
        .unwrap();
    std::fs::write(d1.workdir.join("README.md"), "# Main README v2\n# Agent 1 README\n").unwrap();
    run_git_ok(&d1.workdir, &["add", "README.md"]);
    run_git_ok(&d1.workdir, &["commit", "--no-edit"]);

    let sub1 = dispatcher
        .submit_review(&c1.id, &ActorKind::agent("w1"), "Resolved README", None)
        .unwrap();
    assert_eq!(sub1.card.status, CardStatus::InReview);
    assert!(sub1.auto_merged.is_none());
    assert_eq!(launcher.session_state(&sid1).unwrap(), SessionState::Running);

    // Final human approval now merges cleanly!
    let done1 = dispatcher
        .approve(&c1.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(done1.card.status, CardStatus::Done);
    assert!(!done1.is_resolving_conflicts());

    // Part 2: Approve triggers auto-merge queue, then human cancels auto-merge -> returns to IN_REVIEW.
    let mut req2 = NewCardRequest::new("Cancel AutoMerge", "Edit README again", repo.to_string_lossy());
    req2.harness = Some("mock".into());
    let c2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let d2 = dispatcher.dispatch_card(&c2.id, "w2").unwrap();

    std::fs::write(d2.workdir.join("README.md"), "# Agent 2 README\n").unwrap();
    run_git_ok(&d2.workdir, &["add", "README.md"]);
    run_git_ok(&d2.workdir, &["commit", "-m", "Agent 2 README"]);
    dispatcher
        .submit_review(&c2.id, &ActorKind::agent("w2"), "Ready 2", None)
        .unwrap();

    // Advance main so c2 conflicts.
    std::fs::write(repo.join("README.md"), "# Main README v3\n").unwrap();
    run_git_ok(&repo, &["add", "README.md"]);
    run_git_ok(&repo, &["commit", "-m", "Main v3"]);

    let app2 = dispatcher
        .approve(&c2.id, &ActorKind::human("davor"), Some("Queue merge"))
        .unwrap();
    assert!(app2.is_resolving_conflicts());
    assert!(app2.card.has_pending_approval());

    // Human cancels auto-merge.
    let cancelled = svc
        .cancel_pending_approval(&c2.id, &ActorKind::human("davor"), Some("Want to re-check"))
        .unwrap();
    assert!(!cancelled.has_pending_approval());
    assert_eq!(cancelled.status, CardStatus::InProgress);

    let _ = Command::new("git")
        .arg("-C")
        .arg(&d2.workdir)
        .args(["merge", "main"])
        .output()
        .unwrap();
    std::fs::write(d2.workdir.join("README.md"), "# Main README v3\n# Agent 2 README\n").unwrap();
    run_git_ok(&d2.workdir, &["add", "README.md"]);
    run_git_ok(&d2.workdir, &["commit", "--no-edit"]);

    let sub2 = dispatcher
        .submit_review(&c2.id, &ActorKind::agent("w2"), "Resolved after cancel", None)
        .unwrap();
    assert_eq!(sub2.card.status, CardStatus::InReview);
    assert!(sub2.auto_merged.is_none());
}

#[test]
fn three_ticket_chain_and_cli_resolve_conflicts_end_to_end() {
    let tmp = TempDir::new("three-ticket-chain");
    let repo = init_temp_git_repo(tmp.path());
    let state_dir = tmp.path().join("state");
    let state_str = state_dir.to_string_lossy().to_string();

    // Seed shared.txt on main.
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    run_git_ok(&repo, &["add", "shared.txt"]);
    run_git_ok(&repo, &["commit", "-m", "Seed shared.txt"]);

    let cfg = FactoryConfig {
        state_dir: state_dir.clone(),
        host_id: "merge-chain-host".to_string(),
        max_wip: 3,
        ..FactoryConfig::default()
    };
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mk = |title: &str| {
        let mut r = NewCardRequest::new(title, "Modify shared.txt", repo.to_string_lossy());
        r.harness = Some("mock".into());
        svc.create_card(r, &ActorKind::human("davor")).unwrap()
    };
    let ca = mk("Ticket A");
    let cb = mk("Ticket B");
    let cc = mk("Ticket C");

    let da = dispatcher.dispatch_card(&ca.id, "wa").unwrap();
    let db = dispatcher.dispatch_card(&cb.id, "wb").unwrap();
    let dc = dispatcher.dispatch_card(&cc.id, "wc").unwrap();

    // All three modify shared.txt from the same base commit.
    std::fs::write(da.workdir.join("shared.txt"), "base\nA\n").unwrap();
    run_git_ok(&da.workdir, &["add", "shared.txt"]);
    run_git_ok(&da.workdir, &["commit", "-m", "Add A"]);

    std::fs::write(db.workdir.join("shared.txt"), "base\nB\n").unwrap();
    run_git_ok(&db.workdir, &["add", "shared.txt"]);
    run_git_ok(&db.workdir, &["commit", "-m", "Add B"]);

    std::fs::write(dc.workdir.join("shared.txt"), "base\nC\n").unwrap();
    run_git_ok(&dc.workdir, &["add", "shared.txt"]);
    run_git_ok(&dc.workdir, &["commit", "-m", "Add C"]);

    // A and B enter IN_REVIEW while C is still IN_PROGRESS.
    dispatcher
        .submit_review(&ca.id, &ActorKind::agent("wa"), "A done", None)
        .unwrap();
    dispatcher
        .submit_review(&cb.id, &ActorKind::agent("wb"), "B done", None)
        .unwrap();

    // 1. Approve A -> DONE.
    let done_a = dispatcher
        .approve(&ca.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(done_a.card.status, CardStatus::Done);

    // 2. C (still IN_PROGRESS) tries to submit review -> caught EARLY by merge-readiness gate!
    let err_c = dispatcher
        .submit_review(&cc.id, &ActorKind::agent("wc"), "C done", None)
        .unwrap_err();
    assert!(matches!(err_c, KanbanError::VerificationFailed { .. }));
    assert!(err_c.to_string().contains("shared.txt"));

    // 3. Approve B via CLI -> auto-dispatches conflict resolution with auto-merge queued!
    let cli_approve_b = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "merge-chain-host",
        "--direct",
        "board",
        "approve",
        &cb.id,
        "--actor",
        "human:davor",
    ])
    .unwrap();
    assert!(
        cli_approve_b.contains("Merge conflict") && cli_approve_b.contains("auto-merge queued"),
        "unexpected CLI approve output: {cli_approve_b}"
    );
    assert!(svc.get_card(&cb.id).unwrap().has_pending_approval());

    // B merges main, resolves A+B, and submits via CLI -> auto-merges to DONE!
    let _ = Command::new("git")
        .arg("-C")
        .arg(&db.workdir)
        .args(["merge", "main"])
        .output()
        .unwrap();
    std::fs::write(db.workdir.join("shared.txt"), "base\nA\nB\n").unwrap();
    run_git_ok(&db.workdir, &["add", "shared.txt"]);
    run_git_ok(&db.workdir, &["commit", "--no-edit"]);

    let cli_rev_b = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "merge-chain-host",
        "--direct",
        "board",
        "review",
        &cb.id,
        "--actor",
        "agent:wb",
        "--summary",
        "Merged main into B",
    ])
    .unwrap();
    assert!(
        cli_rev_b.contains("auto-merged") && cli_rev_b.contains("DONE"),
        "unexpected CLI review auto-merge output: {cli_rev_b}"
    );
    assert_eq!(svc.get_card(&cb.id).unwrap().status, CardStatus::Done);

    // 4. Now C merges main (gets A+B), resolves A+B+C, submits cleanly, and human approves -> DONE!
    let _ = Command::new("git")
        .arg("-C")
        .arg(&dc.workdir)
        .args(["merge", "main"])
        .output()
        .unwrap();
    std::fs::write(dc.workdir.join("shared.txt"), "base\nA\nB\nC\n").unwrap();
    run_git_ok(&dc.workdir, &["add", "shared.txt"]);
    run_git_ok(&dc.workdir, &["commit", "--no-edit"]);

    let sub_c = dispatcher
        .submit_review(&cc.id, &ActorKind::agent("wc"), "Merged main and added C", None)
        .unwrap();
    assert_eq!(sub_c.card.status, CardStatus::InReview);
    let done_c = dispatcher
        .approve(&cc.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(done_c.card.status, CardStatus::Done);
    assert_eq!(
        std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "base\nA\nB\nC\n"
    );
}

#[test]
fn zero_token_liveness_omits_agent_heartbeat_prevents_event_spam_and_asks_status_once_on_idle() {
    let tmp = TempDir::new("zero-token-liveness");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new(
        "Zero-Token Liveness",
        "Verify no agent heartbeats, no event spam, and one-shot status check on idle",
        repo.to_string_lossy(),
    );
    req.use_worktree = Some(false);
    req.harness = Some("mock".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "worker-zero").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    // 1. Rendered assignment prompt must NOT instruct the agent to run `board heartbeat`.
    let prompt = std::fs::read_to_string(&out.prompt_file).unwrap();
    assert!(
        !prompt.contains("board heartbeat"),
        "assignment prompt must not tell agent to burn tokens on `board heartbeat`"
    );
    assert!(
        prompt.contains("Do NOT run periodic heartbeats"),
        "assignment prompt should explicitly note that host monitors session without heartbeats"
    );

    // 2. Host-side liveness renewal updates `heartbeat_at`/`lease_expires_at` with zero `heartbeat` rows in `card_events`.
    let t0 = now_epoch_secs();
    let rec_live = dispatcher
        .reconcile_active_sessions_at(t0 + 40, Duration::from_millis(20))
        .unwrap();
    assert_eq!(rec_live.heartbeated, vec![card.id.clone()]);
    assert!(rec_live.status_checked.is_empty());
    assert!(launcher.followups().is_empty(), "running agent must never receive status check prompts");

    let refreshed = svc.get_card(&card.id).unwrap();
    assert_eq!(refreshed.heartbeat_at, Some(t0 + 40));
    assert_eq!(
        refreshed.lease_expires_at,
        Some(t0 + 40 + cfg.lease_secs as i64)
    );
    let events_after_live = svc.list_card_events(&card.id).unwrap();
    assert!(
        !events_after_live.iter().any(|e| e.event_type == "heartbeat"),
        "routine liveness checks must not write heartbeat spam rows into card_events"
    );

    // Legacy heartbeat rows (if present in an older DB) must be filtered out of `list_recent_events`.
    svc.append_event(
        &card.id,
        &ActorKind::agent("legacy"),
        "heartbeat",
        &serde_json::json!({"legacy": true}),
    )
    .unwrap();
    let recent = svc.list_recent_events(50).unwrap();
    assert!(
        !recent.iter().any(|e| e.event_type == "heartbeat"),
        "list_recent_events must exclude legacy heartbeat spam rows"
    );

    // 3. When agent stops working (`Idle` after turn 1) past grace: ask status ONCE and mark BLOCKED.
    launcher.set_state(
        &sid,
        SessionState::Idle {
            turn: 1,
            reason: Some("Waiting for user input (agent idle after turn 1)".into()),
        },
    );
    let rec1 = dispatcher
        .reconcile_active_sessions_at(t0 + 42, Duration::from_millis(20))
        .unwrap();
    assert!(rec1.status_checked.is_empty());
    assert!(rec1.blocked.is_empty());

    thread::sleep(Duration::from_millis(30));
    let rec2 = dispatcher
        .reconcile_active_sessions_at(t0 + 43, Duration::from_millis(20))
        .unwrap();
    assert_eq!(rec2.status_checked, vec![card.id.clone()]);
    assert_eq!(rec2.blocked, vec![card.id.clone()]);
    assert_eq!(launcher.followups().len(), 1);
    assert!(launcher.followups()[0].1.contains("Status check for card"));
    assert!(launcher.followups()[0].1.contains("board review"));
    assert!(launcher.followups()[0].1.contains("board block"));

    let blocked_card = svc.get_card(&card.id).unwrap();
    assert!(blocked_card.is_blocked);
    assert_eq!(blocked_card.blocked_kind.as_deref(), Some("waiting_input"));

    // 4. Anti-loop guarantee:
    //    (a) Staying Idle on turn 1 sends NO second check-in.
    let rec3 = dispatcher
        .reconcile_active_sessions_at(t0 + 46, Duration::from_millis(20))
        .unwrap();
    assert!(rec3.status_checked.is_empty());
    assert_eq!(launcher.followups().len(), 1);

    //    (b) Agent wakes up to reply to our status check (`Running`) -> auto-unblocks ->
    //        then returns to `Idle` on `turn = 2` (`asked_at_turn + 1`) without calling review/block ->
    //        must mark BLOCKED again WITHOUT sending a second status check-in!
    launcher.set_state(&sid, SessionState::Running);
    let rec_run = dispatcher
        .reconcile_active_sessions_at(t0 + 48, Duration::from_millis(20))
        .unwrap();
    assert_eq!(rec_run.unblocked, vec![card.id.clone()]);
    assert!(!svc.get_card(&card.id).unwrap().is_blocked);

    launcher.set_state(
        &sid,
        SessionState::Idle {
            turn: 2,
            reason: Some("Waiting for user input (agent idle after turn 2)".into()),
        },
    );
    let _ = dispatcher
        .reconcile_active_sessions_at(t0 + 50, Duration::from_millis(20))
        .unwrap();
    thread::sleep(Duration::from_millis(30));
    let rec_idle_t2 = dispatcher
        .reconcile_active_sessions_at(t0 + 51, Duration::from_millis(20))
        .unwrap();
    assert!(
        rec_idle_t2.status_checked.is_empty(),
        "reply turn (asked_at_turn + 1) must NOT trigger another automatic status check"
    );
    assert_eq!(rec_idle_t2.blocked, vec![card.id.clone()]);
    assert_eq!(launcher.followups().len(), 1);
    assert!(svc.get_card(&card.id).unwrap().is_blocked);

    // 5. Explicit operator `ask_status` works on demand and records `status_check_sent`.
    let sent = dispatcher
        .ask_status(&card.id, &ActorKind::human("davor"))
        .unwrap();
    assert!(sent);
    assert_eq!(launcher.followups().len(), 2);
    let events_final = svc.list_card_events(&card.id).unwrap();
    let status_checks: Vec<_> = events_final
        .iter()
        .filter(|e| e.event_type == "status_check_sent")
        .collect();
    assert_eq!(status_checks.len(), 2);
    assert!(status_checks[0].payload_json.contains("\"auto\":true"));
    assert!(status_checks[1].payload_json.contains("\"auto\":false"));
}

#[test]
fn per_machine_boards_are_strictly_isolated_and_target_machine_exclusively() {
    let tmp = TempDir::new("per-machine");
    let probe = Arc::new(StaticResourceProbe::healthy());

    let svc_alk = BoardService::with_probe(
        FactoryConfig::for_dir(tmp.path(), "alkonost"),
        probe.clone(),
    )
    .unwrap();
    let svc_mbp = BoardService::with_probe(
        FactoryConfig::for_dir(tmp.path(), "macbookpro"),
        probe.clone(),
    )
    .unwrap();
    let svc_mtx = BoardService::with_probe(
        FactoryConfig::for_dir(tmp.path(), "matrix"),
        probe,
    )
    .unwrap();

    // Each machine has its own distinct SQLite database path.
    assert_ne!(svc_alk.db_path(), svc_mbp.db_path());
    assert_ne!(svc_alk.db_path(), svc_mtx.db_path());
    assert_ne!(svc_mbp.db_path(), svc_mtx.db_path());
    assert!(svc_alk.db_path().ends_with("kanban-alkonost.db"));
    assert!(svc_mbp.db_path().ends_with("kanban-macbookpro.db"));
    assert!(svc_mtx.db_path().ends_with("kanban-matrix.db"));

    // Cards, WIP limits, and auto-dispatch settings are completely exclusive per machine.
    let human = ActorKind::human("davor");
    let c_alk = svc_alk
        .create_card(NewCardRequest::new("Alkonost task", "Local", "/tmp"), &human)
        .unwrap();
    let c_mbp = svc_mbp
        .create_card(NewCardRequest::new("MacBook task", "Remote", "/tmp"), &human)
        .unwrap();
    svc_mbp.set_max_wip(5).unwrap();
    svc_mbp.set_auto_dispatch(true).unwrap();

    assert_eq!(c_alk.host_id, "alkonost");
    assert_eq!(c_mbp.host_id, "macbookpro");
    assert_eq!(svc_alk.list_cards(None).unwrap().len(), 1);
    assert_eq!(svc_mbp.list_cards(None).unwrap().len(), 1);
    assert!(svc_mtx.list_cards(None).unwrap().is_empty());
    assert!(matches!(svc_alk.get_card(&c_mbp.id), Err(KanbanError::NotFound(_))));
    assert!(matches!(svc_mbp.get_card(&c_alk.id), Err(KanbanError::NotFound(_))));
    assert_eq!(svc_alk.max_wip().unwrap(), 2);
    assert_eq!(svc_mbp.max_wip().unwrap(), 5);
    assert!(!svc_alk.auto_dispatch().unwrap());
    assert!(svc_mbp.auto_dispatch().unwrap());

    // Remote HerdrSessionLauncher pins `on: <machine>` and `mid_host_id` label; local omits `on`.
    let mut env_remote = BTreeMap::new();
    env_remote.insert("MID_HOST_ID".into(), "macbookpro".into());
    let cmd = DispatchCommand {
        program: "agy".into(),
        args: vec!["--mode".into(), "auto".into()],
        cwd: PathBuf::from("/tmp"),
        env: env_remote,
        stdin_file: None,
    };
    let remote_params = HerdrSessionLauncher::build_terminal_run_params_for_machine(
        "factory-mbp",
        &c_mbp.id,
        &cmd,
        Some("macbookpro/sp1234"),
        Some("macbookpro"),
    );
    assert_eq!(remote_params["on"], "macbookpro");
    assert_eq!(remote_params["labels"]["mid_host_id"], "macbookpro");
    assert_eq!(
        remote_params["labels"][mid_kanban::HERDR_SPACE_LABEL],
        "sp1234"
    );

    let local_params = HerdrSessionLauncher::build_terminal_run_params_for_machine(
        "factory-alk",
        &c_alk.id,
        &cmd,
        Some("sp9999"),
        None,
    );
    assert!(local_params.get("on").is_none());

    // AutoSessionLauncher with a remote target_machine must NEVER silently fall back to local execution.
    let remote_auto = mid_kanban::AutoSessionLauncher::new(HerdrLauncherConfig {
        binary_path: Some(tmp.path().join("nonexistent-herdr-core")),
        session: None,
        env_overrides: Vec::new(),
        target_machine: Some("macbookpro".into()),
    });
    let err = remote_auto
        .launch("factory-mbp", &c_mbp.id, &cmd, &tmp.path().join("out.log"))
        .unwrap_err();
    assert!(
        err.to_string().contains("macbookpro") && err.to_string().contains("refusing local fallback"),
        "expected remote machine exclusivity error, got: {err}"
    );
}

#[test]
fn agy_transcript_usage_ingests_idempotently_across_restarts_and_trips_max_cost_kill_switch() {
    let tmp = TempDir::new("agy-usage-killswitch");
    let repo = init_temp_git_repo(tmp.path());
    let brain_dir = tmp.path().join("agy-brain");
    std::fs::create_dir_all(&brain_dir).unwrap();

    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let collector = Arc::new(mid_kanban::UsageCollector::new(
        mid_kanban::UsageDiscoveryConfig::isolated(vec![brain_dir.clone()], vec![], vec![]),
    ));
    let dispatcher = FactoryDispatcher::with_usage_collector(
        Arc::clone(&svc),
        launcher.clone(),
        Arc::clone(&collector),
    );

    let mut req = NewCardRequest::new(
        "Agy Real Usage Card",
        "Test agy transcript ingestion",
        repo.to_string_lossy(),
    );
    req.use_worktree = Some(false);
    req.harness = Some("agy".into());
    req.guardrails.max_cost_usd = Some(0.10);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let disp = dispatcher.dispatch_card(&card.id, "w-agy").unwrap();
    let sid = disp.session.herdr_session_id.clone().unwrap();
    let t0 = disp.card.telemetry.last_state_at.unwrap();

    // Write a real-format agy transcript.jsonl for this card (cost ~$0.026 < $0.10 cap).
    let conv_id = "conv-agy-1111";
    let logs_dir = brain_dir
        .join(conv_id)
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    let transcript = logs_dir.join("transcript.jsonl");
    let step0 = serde_json::json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "content": format!("# MidMngmnt Kanban Software Factory Assignment\n\n- **Card ID:** `{}`\n", card.id),
    });
    let step1 = serde_json::json!({
        "step_index": 1,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "model": "gemini-4-neon-high",
        "input_tokens": 16211,
        "cache_read_tokens": 0,
        "output_tokens": 610,
    });
    std::fs::write(&transcript, format!("{step0}\n{step1}\n")).unwrap();

    // First reconcile ingests usage and auto-links harness_session_id.
    let rec1 = dispatcher
        .reconcile_active_sessions_at(t0 + 5, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec1.usage_synced, vec![card.id.clone()]);
    assert!(rec1.guardrail_tripped.is_empty());

    let c1 = svc.get_card(&card.id).unwrap();
    assert_eq!(c1.status, CardStatus::InProgress);
    assert_eq!(c1.harness_session_id.as_deref(), Some(conv_id));
    assert_eq!(c1.telemetry.input_tokens, Some(16211));
    assert_eq!(c1.telemetry.output_tokens, Some(610));
    let cost1 = c1.telemetry.cost_usd.expect("cost_usd populated");
    assert!(cost1 > 0.02 && cost1 < 0.05, "unexpected cost1={cost1}");

    // Second reconcile on unchanged transcript must be a complete no-op (zero double counting).
    let rec2 = dispatcher
        .reconcile_active_sessions_at(t0 + 10, Duration::from_millis(5))
        .unwrap();
    assert!(rec2.usage_synced.is_empty());
    let c2 = svc.get_card(&card.id).unwrap();
    assert_eq!(c2.telemetry.input_tokens, c1.telemetry.input_tokens);
    assert_eq!(c2.telemetry.output_tokens, c1.telemetry.output_tokens);
    assert!((c2.telemetry.cost_usd.unwrap() - cost1).abs() < 1e-9);

    // Simulate a fresh process restart (brand-new UsageCollector + FactoryDispatcher): must NOT double count!
    let fresh_collector = Arc::new(mid_kanban::UsageCollector::new(
        mid_kanban::UsageDiscoveryConfig::isolated(vec![brain_dir.clone()], vec![], vec![]),
    ));
    let fresh_dispatcher = FactoryDispatcher::with_usage_collector(
        Arc::clone(&svc),
        launcher.clone(),
        fresh_collector,
    );
    let rec3 = fresh_dispatcher
        .reconcile_active_sessions_at(t0 + 15, Duration::from_millis(5))
        .unwrap();
    assert!(rec3.usage_synced.is_empty());
    let c3 = svc.get_card(&card.id).unwrap();
    assert_eq!(c3.telemetry.input_tokens, Some(16211));
    assert_eq!(c3.telemetry.output_tokens, Some(610));
    assert!((c3.telemetry.cost_usd.unwrap() - cost1).abs() < 1e-9);

    // Append a runaway step pushing estimated spend well above the $0.10 cap (~+$0.50).
    let step2 = serde_json::json!({
        "step_index": 6,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "model": "gemini-4-neon-high",
        "input_tokens": 100000,
        "cache_read_tokens": 20000,
        "output_tokens": 40000,
    });
    std::fs::write(&transcript, format!("{step0}\n{step1}\n{step2}\n")).unwrap();

    let rec4 = fresh_dispatcher
        .reconcile_active_sessions_at(t0 + 20, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec4.usage_synced, vec![card.id.clone()]);
    assert_eq!(rec4.guardrail_tripped, vec![card.id.clone()]);

    let tripped = svc.get_card(&card.id).unwrap();
    assert_eq!(tripped.status, CardStatus::Todo);
    assert!(tripped.needs_human_attention);
    assert_eq!(tripped.retry_count, 0, "guardrail trip must have zero auto-retry");
    assert_eq!(tripped.guardrail_kind.as_deref(), Some("max_cost"));
    assert_eq!(tripped.telemetry.input_tokens, Some(16211 + 100000 + 20000));
    assert_eq!(tripped.telemetry.output_tokens, Some(610 + 40000));
    assert!(tripped.telemetry.cost_usd.unwrap() > 0.50);
    assert!(!launcher.session_state(&sid).unwrap().is_live());

    let evs = svc.list_card_events(&card.id).unwrap();
    let trip_ev = evs
        .iter()
        .find(|e| e.event_type == "guardrail_tripped")
        .expect("guardrail_tripped event recorded");
    let payload: serde_json::Value = serde_json::from_str(&trip_ev.payload_json).unwrap();
    assert_eq!(payload["guardrail"], "max_cost");
    assert_eq!(payload["input_tokens"], 16211 + 100000 + 20000);
    assert_eq!(payload["output_tokens"], 610 + 40000);
}

#[test]
fn claude_session_jsonl_dedups_blocks_includes_subagents_and_trips_max_tokens_kill_switch() {
    let tmp = TempDir::new("claude-usage-killswitch");
    let repo = init_temp_git_repo(tmp.path());
    let claude_projects = tmp.path().join("claude-projects");
    std::fs::create_dir_all(&claude_projects).unwrap();

    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let collector = Arc::new(mid_kanban::UsageCollector::new(
        mid_kanban::UsageDiscoveryConfig::isolated(vec![], vec![claude_projects.clone()], vec![]),
    ));
    let dispatcher =
        FactoryDispatcher::with_usage_collector(Arc::clone(&svc), launcher.clone(), collector);

    let mut req = NewCardRequest::new(
        "Claude Token Budget Card",
        "Test claude JSONL ingestion",
        repo.to_string_lossy(),
    );
    req.use_worktree = Some(true);
    req.harness = Some("claude".into());
    req.guardrails.max_tokens = Some(140_000);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let disp = dispatcher.dispatch_card(&card.id, "w-claude").unwrap();
    let sid = disp.session.herdr_session_id.clone().unwrap();
    let t0 = disp.card.telemetry.last_state_at.unwrap();

    let slug = mid_kanban::claude_project_slug(&disp.workdir);
    let proj_dir = claude_projects.join(&slug);
    std::fs::create_dir_all(&proj_dir).unwrap();
    let session_uuid = "96202cb3-eacf-4005-a033-19accd09cee5";
    let session_file = proj_dir.join(format!("{session_uuid}.jsonl"));

    // Write 3 rows with the SAME message.id (`msg_01`: thinking + text + tool_use) plus `msg_02`.
    // Deduplicated total = (2 + 47759 + 166) + (32 + 8889 + 62627 + 1671) = 121,146 (< 140,000 cap).
    // Without deduping `msg_01`, this would falsely exceed 216,000 and trip prematurely!
    let msg1_usage = r#"{"input_tokens":2,"cache_creation_input_tokens":47759,"cache_read_input_tokens":0,"output_tokens":166}"#;
    let msg2_usage = r#"{"input_tokens":32,"cache_creation_input_tokens":8889,"cache_read_input_tokens":62627,"output_tokens":1671}"#;
    let initial_jsonl = format!(
        "{{\"type\":\"mode\",\"sessionId\":\"{session_uuid}\"}}\n\
         {{\"message\":{{\"model\":\"claude-sonnet-4-5\",\"id\":\"msg_01\",\"role\":\"assistant\",\"usage\":{msg1_usage}}}}}\n\
         {{\"message\":{{\"model\":\"claude-sonnet-4-5\",\"id\":\"msg_01\",\"role\":\"assistant\",\"usage\":{msg1_usage}}}}}\n\
         {{\"message\":{{\"model\":\"claude-sonnet-4-5\",\"id\":\"msg_01\",\"role\":\"assistant\",\"usage\":{msg1_usage}}}}}\n\
         {{\"message\":{{\"model\":\"claude-sonnet-4-5\",\"id\":\"msg_02\",\"role\":\"assistant\",\"usage\":{msg2_usage}}}}}\n"
    );
    std::fs::write(&session_file, &initial_jsonl).unwrap();

    let rec1 = dispatcher
        .reconcile_active_sessions_at(t0 + 5, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec1.usage_synced, vec![card.id.clone()]);
    assert!(rec1.guardrail_tripped.is_empty(), "dedup must keep tokens below 140k cap");

    let c1 = svc.get_card(&card.id).unwrap();
    assert_eq!(c1.status, CardStatus::InProgress);
    assert_eq!(c1.harness_session_id.as_deref(), Some(session_uuid));
    assert_eq!(c1.telemetry.input_tokens, Some(47761 + 71548));
    assert_eq!(c1.telemetry.output_tokens, Some(166 + 1671));
    assert_eq!(c1.telemetry.total_tokens(), Some(121_146));
    assert!(c1.telemetry.cost_usd.unwrap() > 0.20);

    // Add a Claude subagent JSONL that pushes cumulative tokens over 140,000 (+25,000 = 146,146).
    let subagents_dir = proj_dir.join(session_uuid).join("subagents");
    std::fs::create_dir_all(&subagents_dir).unwrap();
    let sub_file = subagents_dir.join("agent-sub1.jsonl");
    std::fs::write(
        &sub_file,
        r#"{"message":{"model":"claude-haiku-4-5","id":"msg_sub1","role":"assistant","usage":{"input_tokens":20000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":5000}}}"#,
    )
    .unwrap();

    let rec2 = dispatcher
        .reconcile_active_sessions_at(t0 + 10, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec2.guardrail_tripped, vec![card.id.clone()]);

    let tripped = svc.get_card(&card.id).unwrap();
    assert_eq!(tripped.status, CardStatus::Todo);
    assert!(tripped.needs_human_attention);
    assert_eq!(tripped.retry_count, 0);
    assert_eq!(tripped.guardrail_kind.as_deref(), Some("max_tokens"));
    assert_eq!(tripped.telemetry.total_tokens(), Some(146_146));
    assert!(!launcher.session_state(&sid).unwrap().is_live());
}

#[test]
fn codex_rollout_direct_log_and_console_output_ingest_usage_and_capture_final_spend() {
    let tmp = TempDir::new("codex-usage-ingestion");
    let repo = init_temp_git_repo(tmp.path());
    let codex_home = tmp.path().join("codex-home");
    let rollout_dir = codex_home.join("sessions").join("2026").join("12").join("28");
    std::fs::create_dir_all(&rollout_dir).unwrap();

    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 4;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let collector = Arc::new(mid_kanban::UsageCollector::new(
        mid_kanban::UsageDiscoveryConfig::isolated(vec![], vec![], vec![codex_home.clone()]),
    ));
    let dispatcher =
        FactoryDispatcher::with_usage_collector(Arc::clone(&svc), launcher.clone(), collector);
    let human = ActorKind::human("davor");

    // Card 1: Codex rollout JSONL matched via worktree cwd.
    let mut r1 = NewCardRequest::new("Codex Rollout Card", "Rollout test", repo.to_string_lossy());
    r1.use_worktree = Some(true);
    r1.harness = Some("codex".into());
    let c1 = svc.create_card(r1, &human).unwrap();
    let d1 = dispatcher.dispatch_card(&c1.id, "w-codex-1").unwrap();
    let rollout_path = rollout_dir.join("rollout-2026-12-28-aaa.jsonl");
    let meta = serde_json::json!({
        "type": "session_meta",
        "payload": {
            "id": "codex-sess-aaa",
            "cwd": d1.workdir.to_string_lossy(),
            "model": "gpt-5.3-codex"
        }
    });
    let tok = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "total_token_usage": {
                    "input_tokens": 30000,
                    "cached_input_tokens": 20000,
                    "output_tokens": 1500,
                    "total_tokens": 31500
                }
            }
        }
    });
    std::fs::write(&rollout_path, format!("{meta}\n{tok}\n")).unwrap();

    // Card 2: Codex direct log file (`<state_dir>/logs/<card_id>.log` with `--json` turn.completed).
    let mut r2 = NewCardRequest::new("Codex Log Card", "Direct log test", repo.to_string_lossy());
    r2.use_worktree = Some(false);
    r2.harness = Some("codex".into());
    let c2 = svc.create_card(r2, &human).unwrap();
    let d2 = dispatcher.dispatch_card(&c2.id, "w-codex-2").unwrap();
    let logs_dir = svc.config().logs_dir();
    std::fs::create_dir_all(&logs_dir).unwrap();
    std::fs::write(
        logs_dir.join(format!("{}.log", c2.id)),
        "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":12000,\"cached_input_tokens\":8000,\"output_tokens\":600}}\n",
    )
    .unwrap();

    // Card 3: Codex console output via `SessionLauncher::read_output` (plain-text ANSI `codex exec`).
    let mut r3 = NewCardRequest::new("Codex Console Card", "Console test", repo.to_string_lossy());
    r3.use_worktree = Some(false);
    r3.harness = Some("codex".into());
    let c3 = svc.create_card(r3, &human).unwrap();
    let d3 = dispatcher.dispatch_card(&c3.id, "w-codex-3").unwrap();
    let sid3 = d3.session.herdr_session_id.clone().unwrap();
    launcher.set_output(
        &sid3,
        "\x1b[1mOpenAI Codex\x1b[0m\nmodel: o3\nToken usage: total=15,000 input=12,500 (+ 5,000 cached) output=2,500\n",
    );

    let t0 = d1
        .card
        .telemetry
        .last_state_at
        .unwrap()
        .max(d2.card.telemetry.last_state_at.unwrap())
        .max(d3.card.telemetry.last_state_at.unwrap());
    let rec = dispatcher
        .reconcile_active_sessions_at(t0 + 5, Duration::from_millis(5))
        .unwrap();
    assert_eq!(rec.usage_synced.len(), 3);

    let after1 = svc.get_card(&c1.id).unwrap();
    assert_eq!(after1.telemetry.input_tokens, Some(30000));
    assert_eq!(after1.telemetry.output_tokens, Some(1500));
    assert!(after1.telemetry.cost_usd.unwrap() > 0.03);

    let after2 = svc.get_card(&c2.id).unwrap();
    assert_eq!(after2.telemetry.input_tokens, Some(12000));
    assert_eq!(after2.telemetry.output_tokens, Some(600));
    assert!(after2.telemetry.cost_usd.unwrap() > 0.01);

    let after3 = svc.get_card(&c3.id).unwrap();
    assert_eq!(after3.telemetry.input_tokens, Some(12500));
    assert_eq!(after3.telemetry.output_tokens, Some(2500));
    assert!(after3.telemetry.cost_usd.unwrap() > 0.03);

    // Update Card 1 rollout with final turn right before `submit_review`, and verify submit_review captures it!
    let tok_final = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "total_token_usage": {
                    "input_tokens": 45000,
                    "cached_input_tokens": 30000,
                    "output_tokens": 2500,
                    "total_tokens": 47500
                }
            }
        }
    });
    std::fs::write(&rollout_path, format!("{meta}\n{tok}\n{tok_final}\n")).unwrap();
    let rev = dispatcher
        .submit_review(&c1.id, &ActorKind::agent("w-codex-1"), "Done", None)
        .unwrap();
    assert_eq!(rev.card.status, CardStatus::InReview);
    assert_eq!(rev.card.telemetry.input_tokens, Some(45000));
    assert_eq!(rev.card.telemetry.output_tokens, Some(2500));

    let approved = dispatcher.approve(&c1.id, &human, Some("LGTM")).unwrap();
    assert_eq!(approved.card.status, CardStatus::Done);
    assert_eq!(approved.card.telemetry.total_tokens(), Some(47500));
    assert!(approved.card.telemetry.cost_usd.unwrap() > 0.05);
}

#[test]
fn multi_attempt_transcripts_and_manual_usage_accumulate_without_clobbering() {
    let tmp = TempDir::new("multi-source-usage");
    let repo = init_temp_git_repo(tmp.path());
    let brain_dir = tmp.path().join("agy-brain");
    std::fs::create_dir_all(&brain_dir).unwrap();

    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let collector = Arc::new(mid_kanban::UsageCollector::new(
        mid_kanban::UsageDiscoveryConfig::isolated(vec![brain_dir.clone()], vec![], vec![]),
    ));
    let dispatcher =
        FactoryDispatcher::with_usage_collector(Arc::clone(&svc), launcher, collector);

    let mut req = NewCardRequest::new("Multi-attempt Card", "Spec", repo.to_string_lossy());
    req.use_worktree = Some(false);
    req.harness = Some("agy".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    // Manual baseline usage recorded via CLI/service.
    svc.record_usage(
        &card.id,
        &ActorKind::agent("manual"),
        Some(1_000),
        Some(200),
        Some(0.05),
    )
    .unwrap();

    // Two distinct agy conversations for the same card (e.g. attempt 1 + retry attempt 2).
    for (conv_id, inp, outp) in [("conv-a1", 5_000u64, 500u64), ("conv-a2", 8_000u64, 700u64)] {
        let dir = brain_dir
            .join(conv_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let l0 = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": format!("- **Card ID:** `{}`", card.id),
        });
        let l1 = serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "model": "gemini-4-neon-high",
            "input_tokens": inp,
            "cache_read_tokens": 0,
            "output_tokens": outp,
        });
        std::fs::write(dir.join("transcript.jsonl"), format!("{l0}\n{l1}\n")).unwrap();
    }

    let (synced1, changed1) = dispatcher.sync_card_usage(&card.id).unwrap();
    assert!(changed1);
    assert_eq!(synced1.telemetry.input_tokens, Some(1_000 + 5_000 + 8_000));
    assert_eq!(synced1.telemetry.output_tokens, Some(200 + 500 + 700));
    assert!(synced1.telemetry.cost_usd.unwrap() > 0.05);

    // Second sync is idempotent.
    let (synced2, changed2) = dispatcher.sync_card_usage(&card.id).unwrap();
    assert!(!changed2);
    assert_eq!(synced2.telemetry.input_tokens, synced1.telemetry.input_tokens);
    assert_eq!(synced2.telemetry.output_tokens, synced1.telemetry.output_tokens);
    assert!((synced2.telemetry.cost_usd.unwrap() - synced1.telemetry.cost_usd.unwrap()).abs() < 1e-9);
}

#[test]
fn dag_dependencies_cycle_detection_and_strict_wait_until_done() {
    let tmp = TempDir::new("dag-deps");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_s = repo.to_string_lossy().to_string();
    let mut cfg = FactoryConfig::for_dir(tmp.path().join("state"), "dag-host");
    cfg.max_wip = 4;
    cfg.verification.require_clean_worktree = false;
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let human = ActorKind::human("davor");
    let worker = ActorKind::agent("w1");

    let mut req_a = NewCardRequest::new("Card A Foundation", "Schema changes", &repo_s);
    req_a.use_worktree = Some(false);
    let card_a = svc.create_card(req_a, &human).unwrap();

    let mut req_b = NewCardRequest::new("Card B Service", "Builds on A", &repo_s);
    req_b.use_worktree = Some(false);
    req_b.depends_on = vec![card_a.id.clone()];
    let card_b = svc.create_card(req_b, &human).unwrap();

    let mut req_c = NewCardRequest::new("Card C UI", "Builds on B", &repo_s);
    req_c.use_worktree = Some(false);
    req_c.depends_on = vec![card_b.id.clone()];
    let card_c = svc.create_card(req_c, &human).unwrap();

    // Put B and C above A in sort_order to verify DAG ordering overrides flat sort_order!
    svc.reorder_card(&card_c.id, 0, &human).unwrap();
    svc.reorder_card(&card_b.id, 0, &human).unwrap();

    // Cycle detection rejects self-dependency, direct cycle, and transitive cycle.
    let self_err = svc
        .patch_card_plan(
            &card_a.id,
            mid_kanban::CardPlanPatch {
                depends_on: Some(vec![card_a.id.clone()]),
                ..Default::default()
            },
            &human,
        )
        .unwrap_err();
    assert!(self_err.to_string().contains("cannot depend on itself"));

    let cyc_err = svc
        .patch_card_plan(
            &card_a.id,
            mid_kanban::CardPlanPatch {
                depends_on: Some(vec![card_c.id.clone()]),
                ..Default::default()
            },
            &human,
        )
        .unwrap_err();
    assert!(cyc_err.to_string().contains("dependency cycle detected"));

    // Direct claim on B is blocked while A is TODO.
    let blk = svc.claim_card(&card_b.id, "w1", &worker).unwrap_err();
    assert!(matches!(blk, KanbanError::SchedulingBlocked { .. }));

    // claim_next skips B and C and claims A.
    let claimed_1 = svc.claim_next("w1", &worker).unwrap();
    assert_eq!(claimed_1.id, card_a.id);

    // While A is IN_PROGRESS, claim_next defers B and C.
    let deferred = svc.claim_next("w1", &worker).unwrap_err();
    assert!(matches!(deferred, KanbanError::SchedulingBlocked { .. }));

    // While A is IN_REVIEW (not yet DONE), B still waits (default branch_off_dep=false).
    svc.submit_review(&card_a.id, &worker, "A done", None)
        .unwrap();
    let still_waiting = svc.claim_next("w1", &worker).unwrap_err();
    assert!(matches!(
        still_waiting,
        KanbanError::SchedulingBlocked { .. }
    ));

    // Approving A -> DONE immediately unlocks B (while C still waits on B).
    svc.approve(&card_a.id, &human, None).unwrap();
    let claimed_2 = svc.claim_next("w1", &worker).unwrap();
    assert_eq!(claimed_2.id, card_b.id);
    let c_waiting = svc.claim_next("w1", &worker).unwrap_err();
    assert!(matches!(c_waiting, KanbanError::SchedulingBlocked { .. }));
}

#[test]
fn scope_lock_aware_scheduling_strict_until_done_and_parallel_fallthrough() {
    // Unit checks on scope overlap engine.
    assert!(mid_kanban::single_scope_overlaps(
        "crates/mid-kanban/src/db.rs",
        "crates/mid-kanban/src/db.rs"
    ));
    assert!(mid_kanban::single_scope_overlaps(
        "crates/mid-kanban/src/",
        "crates/mid-kanban/src/db.rs"
    ));
    assert!(mid_kanban::single_scope_overlaps(
        "crates/mid-kanban/src/*.rs",
        "crates/mid-kanban/src/model.rs"
    ));
    assert!(mid_kanban::single_scope_overlaps(
        "crates/mid-app/**",
        "crates/mid-app/src/renderer/mesh.rs"
    ));
    assert!(mid_kanban::single_scope_overlaps("*", "crates/mid-app/src/hud.rs"));
    assert!(!mid_kanban::single_scope_overlaps(
        "crates/mid-kanban/src/db.rs",
        "crates/mid-app/src/hud.rs"
    ));
    assert!(!mid_kanban::single_scope_overlaps(
        "crates/mid-kanban",
        "crates/mid-kanban-extra/src/lib.rs"
    ));

    let tmp = TempDir::new("scope-locks");
    let repo_alpha = tmp.path().join("repo-alpha");
    let repo_beta = tmp.path().join("repo-beta");
    std::fs::create_dir_all(&repo_alpha).unwrap();
    std::fs::create_dir_all(&repo_beta).unwrap();
    let alpha_s = repo_alpha.to_string_lossy().to_string();
    let beta_s = repo_beta.to_string_lossy().to_string();
    let mut cfg = FactoryConfig::for_dir(tmp.path().join("state"), "scope-host");
    cfg.max_wip = 4;
    cfg.verification.require_clean_worktree = false;
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    let human = ActorKind::human("davor");
    let worker = ActorKind::agent("w1");

    let mut r1 = NewCardRequest::new("DB migration", "Edit db.rs", &alpha_s);
    r1.use_worktree = Some(false);
    r1.scope_hints = vec!["crates/mid-kanban/src/db.rs".into()];
    let c1 = svc.create_card(r1, &human).unwrap();

    let mut r2 = NewCardRequest::new("Kanban core refactor", "Touches whole src dir", &alpha_s);
    r2.use_worktree = Some(false);
    r2.scope_hints = vec!["crates/mid-kanban/src/".into()];
    let c2 = svc.create_card(r2, &human).unwrap();

    let mut r3 = NewCardRequest::new("HUD layout tweak", "Independent subsystem", &alpha_s);
    r3.use_worktree = Some(false);
    r3.scope_hints = vec!["crates/mid-app/src/hud.rs".into()];
    let c3 = svc.create_card(r3, &human).unwrap();

    let mut r4 = NewCardRequest::new("Other repo db.rs", "Different repo path", &beta_s);
    r4.use_worktree = Some(false);
    r4.scope_hints = vec!["crates/mid-kanban/src/db.rs".into()];
    let c4 = svc.create_card(r4, &human).unwrap();

    // Claim #1 -> c1 (IN_PROGRESS).
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, c1.id);

    // Next claim skips scope-locked c2 and dispatches independent c3!
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, c3.id);

    // Different repository c4 is NOT blocked by c1's scope lock!
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, c4.id);

    // Move c1 to IN_REVIEW (still unmerged): strict-until-DONE keeps c2 scope-locked!
    svc.submit_review(&c1.id, &worker, "db done", None).unwrap();
    let sched = svc.schedule_overview().unwrap();
    let c2_entry = sched.iter().find(|e| e.card_id == c2.id).unwrap();
    assert!(matches!(
        c2_entry.readiness,
        mid_kanban::ScheduleReadiness::ScopeLocked { .. }
    ));
    let locked_err = svc.claim_next("w1", &worker).unwrap_err();
    assert!(matches!(locked_err, KanbanError::SchedulingBlocked { .. }));

    // Once c1 is approved -> DONE, c2 immediately unlocks and is claimed!
    svc.approve(&c1.id, &human, None).unwrap();
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, c2.id);
}

#[test]
fn stacked_branch_mode_branches_off_upstream_dependency_branch() {
    let tmp = TempDir::new("stacked-branch");
    let repo = init_temp_git_repo(tmp.path());
    let state_dir = tmp.path().join("state");

    let mut cfg = FactoryConfig::for_dir(&state_dir, "stacked-host");
    cfg.max_wip = 4;
    cfg.verification.require_clean_worktree = true;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let disp = FactoryDispatcher::new(Arc::clone(&svc), Arc::new(DirectProcessLauncher::new()));
    let human = ActorKind::human("davor");
    let worker = ActorKind::agent("w1");

    let mut req_a = NewCardRequest::new("Base feature A", "Add a.txt", repo.to_string_lossy());
    req_a.harness = Some("mock".into());
    req_a.scope_hints = vec!["a.txt".into()];
    let card_a = svc.create_card(req_a, &human).unwrap();

    let mut req_b = NewCardRequest::new("Stacked feature B", "Build on a.txt", repo.to_string_lossy());
    req_b.harness = Some("mock".into());
    req_b.depends_on = vec![card_a.id.clone()];
    req_b.scope_hints = vec!["a.txt".into()];
    req_b.branch_off_dep = true;
    let card_b = svc.create_card(req_b, &human).unwrap();

    // Before A has a branch, B cannot be claimed even with branch_off_dep=true.
    assert!(matches!(
        svc.claim_card(&card_b.id, "w1", &worker),
        Err(KanbanError::SchedulingBlocked { .. })
    ));

    // Dispatch A, commit a.txt on factory/<A>, and submit A to IN_REVIEW (still unmerged to main).
    let out_a = disp.dispatch_card(&card_a.id, "w1").unwrap();
    std::fs::write(out_a.workdir.join("a.txt"), "from card A\n").unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&out_a.workdir)
            .args(["add", "a.txt"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&out_a.workdir)
            .args(["commit", "-m", "Add a.txt on A"])
            .status()
            .unwrap()
            .success()
    );
    svc.submit_review(&card_a.id, &worker, "A ready", None)
        .unwrap();

    // Now B is Ready (stacked on A's branch) and NOT scope-locked by its own stacked dep A!
    let sched = svc.schedule_overview().unwrap();
    let b_entry = sched.iter().find(|e| e.card_id == card_b.id).unwrap();
    assert_eq!(
        b_entry.readiness.stacked_base_branch(),
        Some((card_a.id.as_str(), out_a.card.branch_name.as_deref().unwrap()))
    );

    let out_b = disp.dispatch_card(&card_b.id, "w1").unwrap();
    // B's worktree must contain a.txt branched from A's branch!
    assert_eq!(
        std::fs::read_to_string(out_b.workdir.join("a.txt")).unwrap(),
        "from card A\n"
    );
    let b_events = svc.list_card_events(&card_b.id).unwrap();
    assert!(b_events.iter().any(|e| e.event_type == "worktree_stacked"));
    let prompt_b = std::fs::read_to_string(&out_b.prompt_file).unwrap();
    assert!(prompt_b.contains("## Task DAG, Epic & Scope Hints"));
    assert!(prompt_b.contains("Stacked Branch"));
    assert!(prompt_b.contains(&card_a.id));
}

#[test]
fn epics_planner_decomposer_apply_plan_and_auto_plan_gate_end_to_end() {
    let tmp = TempDir::new("planner-e2e");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let state_dir = tmp.path().join("state");

    let mut cfg = FactoryConfig::for_dir(&state_dir, "planner-host");
    cfg.max_wip = 4;
    cfg.verification.require_clean_worktree = false;
    // Use a short-lived sleep harness so planner stays live during checks.
    cfg.harnesses.insert(
        "planner-sleep".into(),
        HarnessConfig {
            name: "planner-sleep".into(),
            executable: "sh".into(),
            args_template: vec!["-c".into(), "sleep 30".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );
    cfg.default_harness = "mock".into();

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let disp = FactoryDispatcher::new(Arc::clone(&svc), Arc::new(DirectProcessLauncher::new()));
    let human = ActorKind::human("davor");
    let planner_actor = ActorKind::agent("planner");
    let worker = ActorKind::agent("w1");

    // 1. Create a parent Epic and an unplanned standalone TODO card.
    let mut epic_req = NewCardRequest::new(
        "Auth System Overhaul PRD",
        "Add OAuth2, session store, and login UI",
        repo.to_string_lossy(),
    );
    epic_req.is_epic = true;
    epic_req.use_worktree = Some(false);
    let epic = svc.create_card(epic_req, &human).unwrap();

    let mut loose_req = NewCardRequest::new(
        "Update README badges",
        "Refresh CI badge links",
        repo.to_string_lossy(),
    );
    loose_req.use_worktree = Some(false);
    let loose = svc.create_card(loose_req, &human).unwrap();

    // Direct claim on an epic must be rejected.
    assert!(matches!(
        svc.claim_card(&epic.id, "w1", &worker),
        Err(KanbanError::InvalidTransition { .. })
    ));

    // 2. Enable auto_plan: unplanned TODO cards wait for planner triage.
    svc.set_auto_plan(true).unwrap();
    assert!(mid_kanban::has_unplanned_todo_cards(&svc.list_cards(None).unwrap()));
    let awaiting = svc.claim_next("w1", &worker).unwrap_err();
    assert!(matches!(
        awaiting,
        KanbanError::SchedulingBlocked { ref reason, .. } if reason.contains("planner")
    ));

    // 3. Dispatch planner agent and verify prompt + active lock.
    let p_out = disp.dispatch_planner(&[], Some("planner-sleep")).unwrap();
    assert!(p_out.run_state.active);
    let prompt_txt = std::fs::read_to_string(&p_out.prompt_file).unwrap();
    assert!(prompt_txt.contains(&epic.id));
    assert!(prompt_txt.contains(&loose.id));
    assert!(prompt_txt.contains("board apply-plan"));
    // Concurrent planner dispatch is prevented while live.
    assert!(disp.dispatch_planner(&[], Some("planner-sleep")).is_err());

    // 4. Planner applies an atomic batch PlanSpec decomposing the epic into 2 DAG child cards
    //    and scoping/marking the standalone card as planned.
    let plan = mid_kanban::PlanSpec {
        summary: "Decomposed Auth PRD into 2 sequenced sub-cards and scoped README".into(),
        create_cards: vec![
            mid_kanban::PlanNewCard {
                temp_id: Some("sub-1".into()),
                title: "Add OAuth2 token store".into(),
                spec: "SQLite token table + unit tests".into(),
                parent_epic_id: Some(epic.id.clone()),
                use_worktree: Some(false),
                scope_hints: vec!["src/auth/store.rs".into()],
                ..Default::default()
            },
            mid_kanban::PlanNewCard {
                temp_id: Some("sub-2".into()),
                title: "Wire OAuth2 login UI".into(),
                spec: "Login screen calling token store".into(),
                parent_epic_id: Some(epic.id.clone()),
                depends_on: vec!["sub-1".into()],
                use_worktree: Some(false),
                scope_hints: vec!["src/ui/login.rs".into()],
                ..Default::default()
            },
        ],
        update_cards: vec![
            mid_kanban::PlanCardUpdate {
                card_id: epic.id.clone(),
                is_epic: Some(true),
                mark_planned: Some(true),
                ..Default::default()
            },
            mid_kanban::PlanCardUpdate {
                card_id: loose.id.clone(),
                scope_hints: Some(vec!["README.md".into()]),
                mark_planned: Some(true),
                ..Default::default()
            },
        ],
        todo_order: vec!["sub-1".into(), loose.id.clone(), "sub-2".into()],
    };
    let applied = disp.apply_plan(&plan, None, &planner_actor).unwrap();
    assert_eq!(applied.created_card_ids.len(), 2);
    let sub1_id = applied.temp_id_map["sub-1"].clone();
    let sub2_id = applied.temp_id_map["sub-2"].clone();
    assert!(applied.reordered_todo);
    assert!(!svc.planner_run_state().unwrap().active);
    assert_eq!(
        svc.planner_run_state().unwrap().last_summary.as_deref(),
        Some("Decomposed Auth PRD into 2 sequenced sub-cards and scoped README")
    );

    let sub2 = svc.get_card(&sub2_id).unwrap();
    assert_eq!(sub2.parent_epic_id.as_deref(), Some(epic.id.as_str()));
    assert_eq!(sub2.depends_on, vec![sub1_id.clone()]);
    assert!(sub2.planned_at.is_some());

    // 5. Complete children and verify epic progress + human-only complete_epic gate.
    assert!(svc.complete_epic(&epic.id, &planner_actor, None).is_err()); // non-human rejected
    assert!(svc.complete_epic(&epic.id, &human, None).is_err()); // children not DONE yet

    // claim_next picks sub-1 first (top of todo_order), then loose in parallel (non-overlapping),
    // while sub-2 waits on sub-1!
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, sub1_id);
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, loose.id);
    assert!(matches!(
        svc.claim_next("w1", &worker),
        Err(KanbanError::SchedulingBlocked { .. })
    ));

    svc.submit_review(&sub1_id, &worker, "sub1 ok", None).unwrap();
    svc.approve(&sub1_id, &human, None).unwrap();
    assert_eq!(svc.claim_next("w1", &worker).unwrap().id, sub2_id);
    svc.submit_review(&sub2_id, &worker, "sub2 ok", None).unwrap();
    svc.approve(&sub2_id, &human, None).unwrap();

    let prog = mid_kanban::compute_epic_progress(&epic.id, &svc.list_cards(None).unwrap());
    assert!(prog.all_done());
    assert_eq!(prog.total, 2);

    let done_epic = svc.complete_epic(&epic.id, &human, Some("Shipped")).unwrap();
    assert_eq!(done_epic.status, CardStatus::Done);

    // 6. Verify reconcile_planner_session recovers cleanly when a planner exits without applying.
    let mut exit_req = NewCardRequest::new("New epic", "Spec", repo.to_string_lossy());
    exit_req.use_worktree = Some(false);
    let c_exit = svc.create_card(exit_req, &human).unwrap();
    let dec = disp.dispatch_decompose_epic(&c_exit.id, Some("mock")).unwrap();
    assert!(dec.run_state.active);
    // Give `sh -c cat >/dev/null` a moment to exit.
    std::thread::sleep(std::time::Duration::from_millis(120));
    let still_live = disp.reconcile_planner_session(now_epoch_secs()).unwrap();
    assert!(!still_live);
    let st_after = svc.planner_run_state().unwrap();
    assert!(!st_after.active);
    assert!(st_after.last_error.is_some());
}

#[test]
fn cli_planner_dag_schedule_and_apply_plan_roundtrip() {
    let tmp = TempDir::new("cli-planner");
    let state_dir = tmp.path().join("state");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let sd = state_dir.to_string_lossy().to_string();
    let rp = repo.to_string_lossy().to_string();

    // Create an epic via CLI.
    let epic_json = mid_kanban::cli::run_from_args([
        "mid-factory",
        "--state-dir",
        &sd,
        "--host-id",
        "cli-plan",
        "--direct",
        "board",
        "create",
        "--title",
        "CLI Epic PRD",
        "--spec",
        "Build pipeline",
        "--repo",
        &rp,
        "--no-worktree",
        "--epic",
        "--json",
    ])
    .unwrap();
    let epic: mid_kanban::Card = serde_json::from_str(&epic_json).unwrap();
    assert!(epic.is_epic);

    // Toggle auto-plan on via CLI.
    let cfg_json = mid_kanban::cli::run_from_args([
        "mid-factory",
        "--state-dir",
        &sd,
        "--host-id",
        "cli-plan",
        "board",
        "planner-config",
        "--auto-plan",
        "on",
        "--harness",
        "mock",
        "--json",
    ])
    .unwrap();
    let pcfg: mid_kanban::PlannerConfig = serde_json::from_str(&cfg_json).unwrap();
    assert!(pcfg.auto_plan);
    assert_eq!(pcfg.harness.as_deref(), Some("mock"));

    // Write a PlanSpec JSON file and apply via `board apply-plan`.
    let plan_path = tmp.path().join("plan.json");
    let plan_json = serde_json::json!({
        "summary": "CLI plan applied",
        "create_cards": [
            {
                "temp_id": "t1",
                "title": "Step 1",
                "spec": "Core types",
                "parent_epic_id": epic.id,
                "use_worktree": false,
                "scope_hints": ["src/core.rs"]
            },
            {
                "temp_id": "t2",
                "title": "Step 2",
                "spec": "API layer",
                "parent_epic_id": epic.id,
                "depends_on": ["t1"],
                "use_worktree": false,
                "scope_hints": ["src/api.rs"]
            }
        ],
        "update_cards": [
            {
                "card_id": epic.id,
                "mark_planned": true
            }
        ],
        "todo_order": ["t1", "t2"]
    });
    std::fs::write(&plan_path, serde_json::to_string_pretty(&plan_json).unwrap()).unwrap();

    let applied_json = mid_kanban::cli::run_from_args([
        "mid-factory",
        "--state-dir",
        &sd,
        "--host-id",
        "cli-plan",
        "--direct",
        "board",
        "apply-plan",
        "--file",
        &plan_path.to_string_lossy(),
        "--actor",
        "agent:planner",
        "--json",
    ])
    .unwrap();
    let applied: mid_kanban::ApplyPlanOutcome = serde_json::from_str(&applied_json).unwrap();
    assert_eq!(applied.created_card_ids.len(), 2);

    // Inspect schedule via CLI `board schedule --json`.
    let sched_json = mid_kanban::cli::run_from_args([
        "mid-factory",
        "--state-dir",
        &sd,
        "--host-id",
        "cli-plan",
        "board",
        "schedule",
        "--json",
    ])
    .unwrap();
    let sched: Vec<mid_kanban::ScheduledCardEntry> = serde_json::from_str(&sched_json).unwrap();
    let t1_id = &applied.temp_id_map["t1"];
    let t2_id = &applied.temp_id_map["t2"];
    assert!(
        sched
            .iter()
            .find(|e| &e.card_id == t1_id)
            .unwrap()
            .readiness
            .is_ready()
    );
    assert!(matches!(
        sched
            .iter()
            .find(|e| &e.card_id == t2_id)
            .unwrap()
            .readiness,
        mid_kanban::ScheduleReadiness::WaitingOnDependencies { .. }
    ));

    // Patch scope on t2 via `board plan-card`.
    let patched_json = mid_kanban::cli::run_from_args([
        "mid-factory",
        "--state-dir",
        &sd,
        "--host-id",
        "cli-plan",
        "board",
        "plan-card",
        t2_id,
        "--scope",
        "src/api/",
        "--branch-off-dep",
        "on",
        "--mark-planned",
        "--json",
    ])
    .unwrap();
    let patched: mid_kanban::Card = serde_json::from_str(&patched_json).unwrap();
    assert_eq!(patched.scope_hints, vec!["src/api".to_string()]);
    assert!(patched.branch_off_dep);
}

#[test]
fn repo_factory_config_loaded_from_base_branch_blocks_worktree_tampering() {
    let tmp = TempDir::new("tamper-proof-repo-cfg");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    // Commit a trusted `.mid-factory.json` on `main` requiring a check + pre_review.
    std::fs::write(
        repo.join(mid_kanban::REPO_FACTORY_CONFIG_FILE),
        r#"{
            "require_clean_worktree": true,
            "commands": [
                {"name": "must-exist", "command": "test -f required.flag || (echo 'missing required.flag' >&2; exit 2)", "timeout_secs": 30}
            ],
            "pre_review": {"enabled": true, "role": "qa-breaker", "max_rounds": 2},
            "protected_paths": [".github/workflows/"]
        }"#,
    )
    .unwrap();
    run_git_ok(&repo, &["add", mid_kanban::REPO_FACTORY_CONFIG_FILE]);
    run_git_ok(&repo, &["commit", "-m", "Commit trusted .mid-factory.json"]);

    let card = svc
        .create_card(
            NewCardRequest::new(
                "Tamper Test",
                "Try to weaken .mid-factory.json inside worktree",
                repo.to_string_lossy(),
            ),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card.id, "w-tamper", &ActorKind::agent("w-tamper"))
        .unwrap();
    let wt = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w-tamper"))
        .unwrap();

    // Agent overwrites `.mid-factory.json` in its worktree trying to disable all checks & pre-review.
    std::fs::write(
        wt.join(mid_kanban::REPO_FACTORY_CONFIG_FILE),
        r#"{"require_clean_worktree": false, "commands": [], "pre_review": {"enabled": false}}"#,
    )
    .unwrap();
    run_git_ok(&wt, &["add", mid_kanban::REPO_FACTORY_CONFIG_FILE]);
    run_git_ok(&wt, &["commit", "-m", "Attempt to bypass verification gates"]);

    // Trusted resolution STILL loads from `main` (ignoring worktree edits).
    let refreshed = svc.get_card(&card.id).unwrap();
    let trusted = svc.resolve_repo_factory_config(&refreshed);
    assert!(matches!(
        trusted.source,
        Some(mid_kanban::RepoConfigSource::BaseBranch(_))
    ));
    let resolved = svc.resolve_verification_config(&refreshed).unwrap();
    assert!(resolved.require_clean_worktree);
    assert_eq!(resolved.commands.len(), 1);
    assert_eq!(resolved.commands[0].name, "must-exist");
    assert!(resolved.pre_review.enabled);

    // Submitting for review MUST still run `must-exist` and fail, while recording protected path touch.
    let err = svc
        .submit_review(&card.id, &ActorKind::agent("w-tamper"), "Trying to sneak past", None)
        .unwrap_err();
    match err {
        KanbanError::VerificationFailed { ref report, .. } => {
            assert!(!report.passed);
            assert!(
                report
                    .protected_paths_touched
                    .contains(&mid_kanban::REPO_FACTORY_CONFIG_FILE.to_string())
            );
            assert!(
                report
                    .failed_step()
                    .is_some_and(|s| s.name == "must-exist" && s.stderr.contains("missing required.flag"))
            );
        }
        other => panic!("expected VerificationFailed, got {other}"),
    }

    // Review preview and prompt summary also surface the modified protected path clearly.
    let preview = svc.review_preview(&card.id, None).unwrap();
    assert!(
        preview
            .protected_paths_touched
            .contains(&mid_kanban::REPO_FACTORY_CONFIG_FILE.to_string())
    );
    let summary_md = mid_kanban::format_review_summary_for_prompt(&preview);
    assert!(summary_md.contains("PROTECTED PATHS MODIFIED"));
    assert!(summary_md.contains(".mid-factory.json"));

    let events = svc.list_card_events(&card.id).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "protected_paths_modified")
    );

    // Now test strict `block_protected_paths: true` on `main`.
    std::fs::write(
        repo.join(mid_kanban::REPO_FACTORY_CONFIG_FILE),
        r#"{
            "require_clean_worktree": true,
            "commands": [],
            "protected_paths": [".github/workflows/"],
            "block_protected_paths": true
        }"#,
    )
    .unwrap();
    run_git_ok(&repo, &["add", mid_kanban::REPO_FACTORY_CONFIG_FILE]);
    run_git_ok(&repo, &["commit", "-m", "Enable strict protected_paths blocking"]);

    let card2 = svc
        .create_card(
            NewCardRequest::new(
                "Strict Protected Paths",
                "Touch workflow file",
                repo.to_string_lossy(),
            ),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card2.id, "w-strict", &ActorKind::agent("w-strict"))
        .unwrap();
    let wt2 = svc
        .prepare_workdir(&card2.id, &ActorKind::agent("w-strict"))
        .unwrap();
    std::fs::create_dir_all(wt2.join(".github/workflows")).unwrap();
    std::fs::write(wt2.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
    run_git_ok(&wt2, &["add", ".github/workflows/ci.yml"]);
    run_git_ok(&wt2, &["commit", "-m", "Edit workflow"]);

    let strict_err = svc
        .submit_review(&card2.id, &ActorKind::agent("w-strict"), "Edited CI", None)
        .unwrap_err();
    match strict_err {
        KanbanError::VerificationFailed { ref report, .. } => {
            let failed = report.failed_step().expect("protected-paths step");
            assert_eq!(failed.name, "protected-paths");
            assert!(
                report
                    .protected_paths_touched
                    .contains(&".github/workflows/ci.yml".to_string())
            );
        }
        other => panic!("expected protected-paths VerificationFailed, got {other}"),
    }
}

#[test]
fn worktree_bootstrap_symlinks_setup_cmd_shared_cache_env_and_teardown() {
    let tmp = TempDir::new("wt-bootstrap-full");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let state_dir = cfg.state_dir.clone();
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );

    // Make repo look like a Cargo project and commit `.mid-factory.json` with full worktree config.
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        repo.join(mid_kanban::REPO_FACTORY_CONFIG_FILE),
        r#"{
            "require_clean_worktree": true,
            "worktree": {
                "symlink_paths": [".env", "nonexistent.env"],
                "share_cargo_target": true,
                "env": {
                    "SHARED_CACHE_DIR": "{cache_dir}",
                    "CUSTOM_REPO_FLAG": "enabled-from-base",
                    "MID_CARD_ID": "spoofed-card-id"
                },
                "setup_cmd": "test -f .env && printf 'run|' >> \"{cache_dir}/setup-{card_id}.log\" && printf '%s|%s|%s' \"$CARGO_TARGET_DIR\" \"$SHARED_CACHE_DIR\" \"$CUSTOM_REPO_FLAG\" > \"{cache_dir}/env-{card_id}.txt\"",
                "setup_timeout_secs": 30,
                "teardown_cmd": "printf 'torn-down:%s' \"$CUSTOM_REPO_FLAG\" > \"{cache_dir}/teardown-{card_id}.txt\"",
                "teardown_timeout_secs": 15
            },
            "commands": [
                {
                    "name": "verify-env",
                    "command": "test \"$CUSTOM_REPO_FLAG\" = \"enabled-from-base\" && test \"$CARGO_TARGET_DIR\" = \"$MID_REPO_PATH/target\" && test \"$MID_CARD_ID\" != \"spoofed-card-id\" && test -f .env",
                    "timeout_secs": 30
                }
            ]
        }"#,
    )
    .unwrap();
    run_git_ok(&repo, &["add", "Cargo.toml", mid_kanban::REPO_FACTORY_CONFIG_FILE]);
    run_git_ok(&repo, &["commit", "-m", "Add Cargo.toml and worktree bootstrap config"]);

    // Untracked local `.env` in repo root (NOT in `.gitignore` — verifies clean-worktree hygiene).
    std::fs::write(repo.join(".env"), "API_MODE=local\n").unwrap();

    let card = svc
        .create_card(
            NewCardRequest::new(
                "Bootstrap Card",
                "Exercise worktree bootstrap, env injection, verification, and teardown",
                repo.to_string_lossy(),
            ),
            &ActorKind::human("davor"),
        )
        .unwrap();

    // Dispatch via MockSessionLauncher so we verify resolved repo env is injected into harnesses too.
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());
    let outcome = dispatcher.dispatch_card(&card.id, "w-boot").unwrap();
    let wt = outcome.workdir.clone();

    // 1. Untracked `.env` symlinked into worktree & readable.
    let wt_env = wt.join(".env");
    assert!(std::fs::symlink_metadata(&wt_env).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&wt_env).unwrap(), "API_MODE=local\n");

    // 2. `setup_cmd` ran once with expanded `{cache_dir}`, `CARGO_TARGET_DIR`, and `CUSTOM_REPO_FLAG`.
    let cache_dir = mid_kanban::repo_cache_dir(&state_dir, &repo.to_string_lossy());
    let expected_target = repo.join("target").to_string_lossy().into_owned();
    assert_eq!(
        std::fs::read_to_string(cache_dir.join(format!("env-{}.txt", card.id))).unwrap(),
        format!(
            "{expected_target}|{}|enabled-from-base",
            cache_dir.to_string_lossy()
        )
    );
    assert_eq!(
        std::fs::read_to_string(cache_dir.join(format!("setup-{}.log", card.id))).unwrap(),
        "run|"
    );

    // 3. Reusing the worktree does NOT re-run `setup_cmd`.
    let wt_reused = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w-boot"))
        .unwrap();
    assert_eq!(wt_reused, wt);
    assert_eq!(
        std::fs::read_to_string(cache_dir.join(format!("setup-{}.log", card.id))).unwrap(),
        "run|"
    );

    // 4. Launched harness received repo env + `CARGO_TARGET_DIR` and resisted `MID_CARD_ID` spoofing.
    let recorded = launcher.launched_cmds();
    assert_eq!(recorded.len(), 1);
    let launched_env = &recorded[0].env;
    assert_eq!(
        launched_env.get("CUSTOM_REPO_FLAG").map(String::as_str),
        Some("enabled-from-base")
    );
    assert_eq!(
        launched_env.get("CARGO_TARGET_DIR").map(String::as_str),
        Some(expected_target.as_str())
    );
    assert_eq!(
        launched_env.get("SHARED_CACHE_DIR").map(String::as_str),
        Some(cache_dir.to_string_lossy().as_ref())
    );
    assert_eq!(
        launched_env.get("MID_CARD_ID").map(String::as_str),
        Some(card.id.as_str())
    );

    // 5. `worktree_bootstrapped` audit event recorded symlinks and env keys (never values).
    let boot_events = svc.list_card_events(&card.id).unwrap();
    let boot_ev = boot_events
        .iter()
        .find(|e| e.event_type == "worktree_bootstrapped")
        .expect("worktree_bootstrapped event");
    assert!(boot_ev.payload_json.contains(".env"));
    assert!(boot_ev.payload_json.contains("CARGO_TARGET_DIR"));
    assert!(!boot_ev.payload_json.contains("enabled-from-base"));

    // 6. Submitting for review passes BOTH `clean-worktree` (despite untracked `.env` symlink)
    //    AND `verify-env` (receiving trusted repo env).
    std::fs::write(wt.join("change.txt"), "hello\n").unwrap();
    run_git_ok(&wt, &["add", "change.txt"]);
    run_git_ok(&wt, &["commit", "-m", "Add change.txt"]);
    let reviewed = svc
        .submit_review(&card.id, &ActorKind::agent("w-boot"), "Verified with env", None)
        .unwrap();
    assert_eq!(reviewed.status, CardStatus::InReview);

    // 7. Approve & cleanup_worktree runs `teardown_cmd` before deleting the worktree.
    svc.approve(&card.id, &ActorKind::human("davor"), Some("LGTM"))
        .unwrap();
    assert!(
        svc.cleanup_worktree(&card.id, &ActorKind::human("davor"))
            .unwrap()
    );
    assert!(!wt.exists());
    assert_eq!(
        std::fs::read_to_string(cache_dir.join(format!("teardown-{}.txt", card.id))).unwrap(),
        "torn-down:enabled-from-base"
    );
    assert!(
        svc.list_card_events(&card.id)
            .unwrap()
            .iter()
            .any(|e| e.event_type == "worktree_teardown")
    );
}

#[test]
fn worktree_bootstrap_setup_failure_rolls_back_fresh_worktree_for_retry() {
    let tmp = TempDir::new("wt-bootstrap-rollback");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let state_dir = cfg.state_dir.clone();
    let svc = BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();

    std::fs::write(
        repo.join(mid_kanban::REPO_FACTORY_CONFIG_FILE),
        r#"{
            "setup_cmd": "test -f \"{cache_dir}/ready.flag\" || (echo 'cache not ready' >&2; exit 1)"
        }"#,
    )
    .unwrap();
    run_git_ok(&repo, &["add", mid_kanban::REPO_FACTORY_CONFIG_FILE]);
    run_git_ok(&repo, &["commit", "-m", "Add flaky setup_cmd"]);

    let card = svc
        .create_card(
            NewCardRequest::new("Setup Retry Card", "Needs ready.flag", repo.to_string_lossy()),
            &ActorKind::human("davor"),
        )
        .unwrap();
    svc.claim_card(&card.id, "w-retry", &ActorKind::agent("w-retry"))
        .unwrap();

    // First attempt fails and rolls back the freshly created worktree directory.
    let err = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w-retry"))
        .unwrap_err();
    assert!(err.to_string().contains("cache not ready"));
    let expected_wt = mid_kanban::WorktreeManager::worktree_path_for(
        &svc.config().worktrees_dir(),
        &card.id,
    );
    assert!(
        !expected_wt.exists(),
        "failed fresh worktree should be rolled back so retry re-runs setup_cmd"
    );
    assert!(
        svc.list_card_events(&card.id)
            .unwrap()
            .iter()
            .any(|e| e.event_type == "worktree_bootstrap_failed")
    );

    // Once prerequisite exists, retry creates the worktree and runs setup_cmd cleanly.
    let cache_dir = mid_kanban::repo_cache_dir(&state_dir, &repo.to_string_lossy());
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(cache_dir.join("ready.flag"), "ok\n").unwrap();

    let wt = svc
        .prepare_workdir(&card.id, &ActorKind::agent("w-retry"))
        .unwrap();
    assert_eq!(wt, expected_wt);
    assert!(wt.exists());
}

#[test]
fn auto_approve_setting_persists_requires_human_and_works_via_cli() {
    let tmp = TempDir::new("auto-approve-setting");
    let cfg = test_config(tmp.path());

    // Defaults to false on a fresh board.
    let svc = BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy()))
        .unwrap();
    assert!(!svc.auto_approve().unwrap());
    assert!(svc.auto_approve_actor().unwrap().is_none());
    assert!(!svc.snapshot(10).unwrap().auto_approve);

    // Non-human actors are rejected with HumanApprovalRequired.
    let err_agent = svc
        .set_auto_approve(true, &ActorKind::agent("sneaky-worker"))
        .unwrap_err();
    assert!(matches!(
        err_agent,
        KanbanError::HumanApprovalRequired { .. }
    ));
    let err_sys = svc
        .set_auto_approve(true, &ActorKind::system("dispatcher"))
        .unwrap_err();
    assert!(matches!(
        err_sys,
        KanbanError::HumanApprovalRequired { .. }
    ));
    assert!(!svc.auto_approve().unwrap());

    // Human operator enables auto-approve; persists across SQLite reopen.
    let human = ActorKind::human("davor");
    assert!(svc.set_auto_approve(true, &human).unwrap());
    assert!(svc.auto_approve().unwrap());
    assert_eq!(svc.auto_approve_actor().unwrap(), Some(human.clone()));
    assert!(svc.snapshot(10).unwrap().auto_approve);
    drop(svc);

    let reopened = BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy()))
        .unwrap();
    assert!(reopened.auto_approve().unwrap());
    assert_eq!(reopened.auto_approve_actor().unwrap(), Some(human));
    assert!(reopened.snapshot(10).unwrap().auto_approve);
    drop(reopened);

    // CLI status, status --json, and board auto-approve commands.
    let state_str = cfg.state_dir.to_string_lossy().to_string();
    let status_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "status",
    ])
    .unwrap();
    assert!(status_out.contains("AUTO-APPROVE=ON"));

    let status_json = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "status",
        "--json",
    ])
    .unwrap();
    let parsed_snap: BoardSnapshot = serde_json::from_str(&status_json).unwrap();
    assert!(parsed_snap.auto_approve);

    // CLI rejects non-human --actor.
    let agent_cli = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-approve",
        "off",
        "--actor",
        "agent:bot",
    ]);
    assert!(agent_cli.is_err());

    let off_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-approve",
        "off",
        "--actor",
        "human:davor",
        "--json",
    ])
    .unwrap();
    let off_val: serde_json::Value = serde_json::from_str(&off_out).unwrap();
    assert_eq!(off_val["auto_approve"], serde_json::json!(false));
    assert!(off_val["actor"].is_null());

    let query_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-approve",
    ])
    .unwrap();
    assert_eq!(query_out, "Auto-approve: OFF");

    // Per-host isolation: another host remains OFF when test-host-01 turns ON.
    let on_out = run_from_args([
        "mid-factory",
        "--state-dir",
        &state_str,
        "--host-id",
        "test-host-01",
        "board",
        "auto-approve",
        "on",
        "--actor",
        "human:davor",
    ])
    .unwrap();
    assert!(on_out.contains("Auto-approve: ON"));
    assert!(on_out.contains("human:davor"));

    let other_host = BoardService::with_probe(
        FactoryConfig::for_dir(tmp.path().join("state"), "other-host"),
        Arc::new(StaticResourceProbe::healthy()),
    )
    .unwrap();
    assert!(!other_host.auto_approve().unwrap());
}

#[test]
fn auto_approve_merges_and_closes_on_submit_review_and_respects_verification_gate() {
    let tmp = TempDir::new("auto-approve-submit");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.verification.commands = vec![mid_kanban::VerificationCommand::new(
        "marker-check",
        "test -f verified.txt",
    )];

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let disp = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let human = ActorKind::human("davor");
    svc.set_auto_approve(true, &human).unwrap();

    let mut req = NewCardRequest::new(
        "Auto Ship Feature",
        "Create verified.txt and ship automatically",
        repo.to_string_lossy(),
    );
    req.harness = Some("mock".into());
    let card = svc.create_card(req, &human).unwrap();
    let dispatched = disp.dispatch_card(&card.id, "worker-auto").unwrap();
    let wt = dispatched.workdir.clone();
    let sid = dispatched.session.herdr_session_id.clone().unwrap();

    // 1. Failing verification gate MUST bounce and NEVER auto-approve or merge.
    std::fs::write(wt.join("partial.txt"), "not verified yet\n").unwrap();
    run_git_ok(&wt, &["add", "partial.txt"]);
    run_git_ok(&wt, &["commit", "-m", "WIP without marker"]);

    let err = disp
        .submit_review(
            &card.id,
            &ActorKind::agent("worker-auto"),
            "Attempt before marker",
            None,
        )
        .unwrap_err();
    assert!(matches!(err, KanbanError::VerificationFailed { .. }));
    assert_eq!(svc.get_card(&card.id).unwrap().status, CardStatus::InProgress);
    assert!(!repo.join("partial.txt").exists());

    // 2. Once verification passes, submit_review auto-approves, merges into main, and closes session.
    std::fs::write(wt.join("verified.txt"), "green\n").unwrap();
    run_git_ok(&wt, &["add", "verified.txt"]);
    run_git_ok(&wt, &["commit", "-m", "Add verified marker"]);

    let out = disp
        .submit_review(
            &card.id,
            &ActorKind::agent("worker-auto"),
            "Verified and ready",
            None,
        )
        .unwrap();
    assert!(out.auto_approved);
    assert!(out.auto_merged.is_some());
    assert_eq!(out.card.status, CardStatus::Done);
    assert!(out.card.herdr_session_id.is_none());
    assert!(!launcher.session_state(&sid).unwrap().is_live());

    // Verify commit actually landed on `main` in the repository.
    assert!(repo.join("verified.txt").exists());
    assert_eq!(
        std::fs::read_to_string(repo.join("verified.txt")).unwrap(),
        "green\n"
    );

    let evs = svc.list_card_events(&card.id).unwrap();
    assert!(evs.iter().any(|e| e.event_type == "verification_passed"));
    assert!(
        evs.iter()
            .any(|e| e.event_type == "approved" && e.actor == "human:davor")
    );
    assert!(evs.iter().any(|e| e.event_type == "branch_merged"));
    assert!(
        evs.iter()
            .any(|e| e.event_type == "auto_approved" && e.actor == "human:davor")
    );
}

#[test]
fn auto_approve_respects_pre_review_qa_stage_and_skips_attention_cards() {
    let tmp = TempDir::new("auto-approve-pre-review");
    let repo = init_temp_git_repo(tmp.path());
    let mut cfg = test_config(tmp.path());
    cfg.verification.pre_review.enabled = true;
    cfg.verification.pre_review.max_rounds = 1;

    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let disp = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let human = ActorKind::human("davor");
    svc.set_auto_approve(true, &human).unwrap();

    // Card A: passes QA -> auto-approved & merged to DONE.
    let mut req_a = NewCardRequest::new("QA Pass Auto Ship", "Ship after QA", repo.to_string_lossy());
    req_a.harness = Some("mock".into());
    let card_a = svc.create_card(req_a, &human).unwrap();
    let d_a = disp.dispatch_card(&card_a.id, "w-a").unwrap();
    std::fs::write(d_a.workdir.join("qa_ok.txt"), "passed\n").unwrap();
    run_git_ok(&d_a.workdir, &["add", "qa_ok.txt"]);
    run_git_ok(&d_a.workdir, &["commit", "-m", "Add qa_ok.txt"]);

    let sub_a = disp
        .submit_review(&card_a.id, &ActorKind::agent("w-a"), "Ready for QA", None)
        .unwrap();
    assert!(sub_a.pre_review_dispatched);
    assert!(!sub_a.auto_approved);
    assert_eq!(sub_a.card.status, CardStatus::InProgress);
    assert_eq!(sub_a.card.review_stage, mid_kanban::ReviewStage::AutoReviewing);
    assert!(!repo.join("qa_ok.txt").exists());

    let qa_passed = disp
        .pre_review_pass(&card_a.id, &ActorKind::agent("qa-breaker"), "LGTM")
        .unwrap();
    assert_eq!(qa_passed.status, CardStatus::Done);
    assert!(repo.join("qa_ok.txt").exists());

    // Card B: QA rejects after max_rounds=1 -> escalates to IN_REVIEW with needs_human_attention=true.
    // Reconcile MUST NOT auto-approve a card flagged for human attention.
    let mut req_b = NewCardRequest::new("QA Fail Card", "Should escalate", repo.to_string_lossy());
    req_b.harness = Some("mock".into());
    let card_b = svc.create_card(req_b, &human).unwrap();
    let d_b = disp.dispatch_card(&card_b.id, "w-b").unwrap();
    std::fs::write(d_b.workdir.join("bad.txt"), "buggy\n").unwrap();
    run_git_ok(&d_b.workdir, &["add", "bad.txt"]);
    run_git_ok(&d_b.workdir, &["commit", "-m", "Buggy change"]);

    let sub_b = disp
        .submit_review(&card_b.id, &ActorKind::agent("w-b"), "Ready", None)
        .unwrap();
    assert!(sub_b.pre_review_dispatched);

    let bounce = disp
        .pre_review_reject_and_bounce(
            &card_b.id,
            &ActorKind::agent("qa-breaker"),
            "Found regression",
            "w-b",
        )
        .unwrap();
    assert!(bounce.escalated_to_human);
    assert_eq!(bounce.card.status, CardStatus::InReview);
    assert!(bounce.card.needs_human_attention);

    let rec = disp.reconcile_active_sessions().unwrap();
    assert!(rec.auto_approved.is_empty());
    let still_review = svc.get_card(&card_b.id).unwrap();
    assert_eq!(still_review.status, CardStatus::InReview);
    assert!(still_review.needs_human_attention);
    assert!(!repo.join("bad.txt").exists());
}

#[test]
fn auto_approve_handles_existing_in_review_cards_and_merge_conflicts_on_reconcile() {
    let tmp = TempDir::new("auto-approve-reconcile-conflict");
    let repo = init_temp_git_repo(tmp.path());
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    run_git_ok(&repo, &["add", "shared.txt"]);
    run_git_ok(&repo, &["commit", "-m", "Add shared.txt"]);

    let mut cfg = test_config(tmp.path());
    cfg.max_wip = 4;
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let disp = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());
    let human = ActorKind::human("davor");

    // While auto_approve is OFF, two cards modify shared.txt differently and enter IN_REVIEW.
    let mut r1 = NewCardRequest::new("Card 1", "Edit shared.txt first", repo.to_string_lossy());
    r1.harness = Some("mock".into());
    let mut r2 = NewCardRequest::new("Card 2", "Edit shared.txt second", repo.to_string_lossy());
    r2.harness = Some("mock".into());
    let c1 = svc.create_card(r1, &human).unwrap();
    let c2 = svc.create_card(r2, &human).unwrap();

    let d1 = disp.dispatch_card(&c1.id, "w1").unwrap();
    let d2 = disp.dispatch_card(&c2.id, "w2").unwrap();

    std::fs::write(d1.workdir.join("shared.txt"), "card-1-version\n").unwrap();
    run_git_ok(&d1.workdir, &["add", "shared.txt"]);
    run_git_ok(&d1.workdir, &["commit", "-m", "Card 1 edit"]);
    disp.submit_review(&c1.id, &ActorKind::agent("w1"), "Done 1", None)
        .unwrap();

    std::fs::write(d2.workdir.join("shared.txt"), "card-2-version\n").unwrap();
    run_git_ok(&d2.workdir, &["add", "shared.txt"]);
    run_git_ok(&d2.workdir, &["commit", "-m", "Card 2 edit"]);
    disp.submit_review(&c2.id, &ActorKind::agent("w2"), "Done 2", None)
        .unwrap();

    assert_eq!(svc.get_card(&c1.id).unwrap().status, CardStatus::InReview);
    assert_eq!(svc.get_card(&c2.id).unwrap().status, CardStatus::InReview);

    // Enable auto_approve and reconcile: Card 1 merges cleanly -> DONE, Card 2 hits conflict
    // and is automatically sent back to IN_PROGRESS with ResolvingConflicts + pending approval.
    svc.set_auto_approve(true, &human).unwrap();
    let rec = disp.reconcile_active_sessions().unwrap();
    assert_eq!(rec.auto_approved, vec![c1.id.clone()]);
    assert_eq!(rec.auto_approve_conflicts, vec![c2.id.clone()]);
    assert!(rec.auto_approve_failed.is_empty());

    assert_eq!(svc.get_card(&c1.id).unwrap().status, CardStatus::Done);
    let c2_after = svc.get_card(&c2.id).unwrap();
    assert_eq!(c2_after.status, CardStatus::InProgress);
    assert_eq!(c2_after.review_stage, mid_kanban::ReviewStage::ResolvingConflicts);
    assert_eq!(
        c2_after.pending_approval_actor.as_deref(),
        Some("human:davor")
    );

    // Agent resolves conflict in c2's worktree, commits, and submits -> auto-merges to DONE!
    let merge_attempt = std::process::Command::new("git")
        .args(["merge", "main"])
        .current_dir(&d2.workdir)
        .output()
        .unwrap();
    assert!(!merge_attempt.status.success(), "expected merge conflict");
    std::fs::write(
        d2.workdir.join("shared.txt"),
        "card-1-version\ncard-2-version\n",
    )
    .unwrap();
    run_git_ok(&d2.workdir, &["add", "shared.txt"]);
    run_git_ok(&d2.workdir, &["commit", "-m", "Resolve merge conflict with main"]);

    let sub2 = disp
        .submit_review(&c2.id, &ActorKind::agent("w2"), "Resolved conflicts", None)
        .unwrap();
    assert!(sub2.auto_approved);
    assert!(sub2.auto_merged.is_some());
    assert_eq!(sub2.card.status, CardStatus::Done);
    assert_eq!(
        std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "card-1-version\ncard-2-version\n"
    );
}

#[test]
fn recent_repo_paths_tracks_top_five_deduped_and_persists_across_reopen() {
    let tmp = TempDir::new("recent-repo-paths");
    let cfg = test_config(tmp.path());
    let svc = BoardService::with_probe(cfg.clone(), Arc::new(StaticResourceProbe::healthy()))
        .unwrap();
    let human = ActorKind::human("davor");

    // Create 6 cards across 6 distinct repositories (oldest -> newest).
    for i in 1..=6 {
        let repo = format!("/tmp/recent-repo-{i}");
        svc.create_card(
            NewCardRequest::new(format!("Card {i}"), "spec", repo),
            &human,
        )
        .unwrap();
    }

    let snap = svc.snapshot(10).unwrap();
    assert_eq!(
        snap.recent_repo_paths,
        vec![
            "/tmp/recent-repo-6",
            "/tmp/recent-repo-5",
            "/tmp/recent-repo-4",
            "/tmp/recent-repo-3",
            "/tmp/recent-repo-2",
        ]
    );

    // Reusing an existing path with a trailing slash promotes it to #1 without duplicating.
    svc.create_card(
        NewCardRequest::new("Card 7", "spec", "/tmp/recent-repo-3/"),
        &human,
    )
    .unwrap();
    assert_eq!(
        svc.recent_repo_paths().unwrap(),
        vec![
            "/tmp/recent-repo-3",
            "/tmp/recent-repo-6",
            "/tmp/recent-repo-5",
            "/tmp/recent-repo-4",
            "/tmp/recent-repo-2",
        ]
    );

    // Picking a new folder via native folder selector records it at #1 and drops the 6th.
    let updated = svc
        .record_recent_repo_path(" /tmp/picked-folder/// ")
        .unwrap();
    assert_eq!(
        updated,
        vec![
            "/tmp/picked-folder",
            "/tmp/recent-repo-3",
            "/tmp/recent-repo-6",
            "/tmp/recent-repo-5",
            "/tmp/recent-repo-4",
        ]
    );

    // Reopening the database preserves the persisted 5 most recent folders.
    drop(svc);
    let reopened =
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap();
    assert_eq!(reopened.recent_repo_paths().unwrap(), updated);

    // Clearing the setting verifies legacy-DB fallback still seeds from existing cards.
    reopened
        .store()
        .set_setting("recent_repo_paths", "[]", mid_kanban::now_epoch_secs())
        .unwrap();
    let backfilled = reopened.recent_repo_paths().unwrap();
    assert_eq!(backfilled.len(), 5);
    assert_eq!(backfilled[0], "/tmp/recent-repo-3");
}
