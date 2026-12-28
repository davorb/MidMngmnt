use mid_kanban::cli::run_from_args;
use mid_kanban::{
    ActorKind, BoardService, BoardSnapshot, CardStatus, ConfigurableHarness, DirectProcessLauncher,
    DispatchCommand, FactoryConfig, FactoryDispatcher, GateDecision, HarnessAdapter, HarnessConfig,
    HerdrLauncherConfig, HerdrSessionLauncher, KanbanError, LaunchedSession, NewCardRequest,
    PromptDelivery, ResourceProfile, ResourceSnapshot, SessionLauncher, SessionState,
    StaticResourceProbe, WorktreeManager, evaluate_resource_gate,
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
        if st.sessions.get(console_session_id) != Some(&SessionState::Running) {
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
    assert!(events.iter().any(|e| e.event_type == "heartbeat"));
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
        created_at: 0,
        updated_at: 0,
    };

    let start_cmd = agy
        .build_start_command(&card, Path::new("/tmp/wt"), Path::new("/tmp/p.md"), "PROMPT")
        .unwrap();
    assert_eq!(start_cmd.program, "agy");
    assert_eq!(
        start_cmd.args,
        vec!["--mode", "accept-edits", "-i", "PROMPT"]
    );

    let params = HerdrSessionLauncher::build_terminal_run_params("factory-123456", &card.id, &start_cmd);
    assert_eq!(params["name"], "factory-123456");
    assert_eq!(params["cwd"], "/tmp/wt");
    assert_eq!(params["no_parent"], true);
    assert_eq!(params["outlive_parent"], true);
    assert_eq!(params["argv"][0], "agy");
    assert_eq!(params["labels"]["mid_card_id"], "card-123456");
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
fn approve_merges_committed_and_uncommitted_worktree_changes_into_main_before_closing_session() {
    let tmp = TempDir::new("approve-merge-main");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let mut req = NewCardRequest::new(
        "Ship Feature",
        "Merge committed + uncommitted files into main",
        repo.to_string_lossy(),
    );
    req.harness = Some("mock".into());
    req.use_worktree = Some(true);
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();

    let out = dispatcher.dispatch_card(&card.id, "w-merge").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();
    assert_eq!(launcher.session_state(&sid).unwrap(), SessionState::Running);

    // 1. Agent commits one file in the worktree...
    std::fs::write(out.workdir.join("committed.txt"), "committed work\n").unwrap();
    let git_wt = |args: &[&str]| {
        let res = Command::new("git")
            .arg("-C")
            .arg(&out.workdir)
            .args(args)
            .output()
            .unwrap();
        assert!(res.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&res.stderr));
    };
    git_wt(&["add", "committed.txt"]);
    git_wt(&["commit", "-m", "Add committed.txt"]);

    // 2. ...and leaves an uncommitted + untracked file in the worktree too.
    std::fs::write(out.workdir.join("uncommitted.txt"), "uncommitted work\n").unwrap();

    svc.submit_review(&card.id, &ActorKind::agent("w-merge"), "Ready", None)
        .unwrap();

    // Main does NOT have the files yet before approval.
    assert!(!repo.join("committed.txt").exists());
    assert!(!repo.join("uncommitted.txt").exists());

    // Approve -> auto-commits uncommitted.txt, merges branch into main, marks DONE, closes session.
    let approved = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), Some("Ship it"))
        .unwrap();
    assert_eq!(approved.card.status, CardStatus::Done);
    assert_eq!(approved.closed_session_id.as_deref(), Some(sid.as_str()));
    assert!(approved.card.herdr_session_id.is_none());
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. }
    ));

    let merge = approved.merge.expect("merge outcome returned");
    assert_eq!(merge.base_branch, "main");
    assert!(merge.auto_committed);
    assert!(merge.merged);
    assert!(merge.fast_forward);
    assert!(merge.merged_sha.is_some());

    // Both files are now present on `main`!
    assert_eq!(
        std::fs::read_to_string(repo.join("committed.txt")).unwrap(),
        "committed work\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("uncommitted.txt")).unwrap(),
        "uncommitted work\n"
    );

    let events = svc.list_card_events(&card.id).unwrap();
    assert!(events.iter().any(|e| e.event_type == "branch_merged"));
    assert!(events.iter().any(|e| e.event_type == "session_closed"));
}

#[test]
fn approve_merges_diverged_worktree_branch_with_merge_commit_and_handles_conflict_safely() {
    let tmp = TempDir::new("approve-merge-conflict");
    let repo = init_temp_git_repo(tmp.path());
    let cfg = test_config(tmp.path());
    let svc = Arc::new(
        BoardService::with_probe(cfg, Arc::new(StaticResourceProbe::healthy())).unwrap(),
    );
    let launcher = Arc::new(MockSessionLauncher::default());
    let dispatcher = FactoryDispatcher::new(Arc::clone(&svc), launcher.clone());

    let git_in = |dir: &Path, args: &[&str]| {
        let res = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(res.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&res.stderr));
    };

    // Case A: Non-conflicting diverged branches -> clean 3-way merge commit into main.
    let mut req1 = NewCardRequest::new("Diverged OK", "Merge without conflict", repo.to_string_lossy());
    req1.harness = Some("mock".into());
    let card1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
    let out1 = dispatcher.dispatch_card(&card1.id, "w-div1").unwrap();
    let sid1 = out1.session.herdr_session_id.clone().unwrap();

    // Advance main with a different file.
    std::fs::write(repo.join("main_only.txt"), "from main\n").unwrap();
    git_in(&repo, &["add", "main_only.txt"]);
    git_in(&repo, &["commit", "-m", "Advance main"]);

    // Advance worktree with its own file.
    std::fs::write(out1.workdir.join("agent_only.txt"), "from agent\n").unwrap();
    git_in(&out1.workdir, &["add", "agent_only.txt"]);
    git_in(&out1.workdir, &["commit", "-m", "Agent work"]);

    svc.submit_review(&card1.id, &ActorKind::agent("w-div1"), "Done", None)
        .unwrap();
    let approved1 = dispatcher
        .approve(&card1.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(approved1.card.status, CardStatus::Done);
    let m1 = approved1.merge.unwrap();
    assert!(m1.merged);
    assert!(!m1.fast_forward);
    assert!(repo.join("main_only.txt").exists());
    assert!(repo.join("agent_only.txt").exists());
    assert!(matches!(
        launcher.session_state(&sid1).unwrap(),
        SessionState::Exited { .. }
    ));

    // Case B: Conflicting edit on README.md -> merge aborts cleanly, card stays IN_REVIEW,
    //         and agent session stays RUNNING so human can reject & resume!
    let mut req2 = NewCardRequest::new("Conflict Card", "Edits README", repo.to_string_lossy());
    req2.harness = Some("mock".into());
    let card2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
    let out2 = dispatcher.dispatch_card(&card2.id, "w-conf").unwrap();
    let sid2 = out2.session.herdr_session_id.clone().unwrap();

    std::fs::write(repo.join("README.md"), "# Main Version\n").unwrap();
    git_in(&repo, &["add", "README.md"]);
    git_in(&repo, &["commit", "-m", "Main edits README"]);

    std::fs::write(out2.workdir.join("README.md"), "# Agent Version\n").unwrap();
    git_in(&out2.workdir, &["add", "README.md"]);
    git_in(&out2.workdir, &["commit", "-m", "Agent edits README"]);

    svc.submit_review(&card2.id, &ActorKind::agent("w-conf"), "Updated README", None)
        .unwrap();

    let err = dispatcher
        .approve(&card2.id, &ActorKind::human("davor"), None)
        .unwrap_err();
    assert!(matches!(err, KanbanError::Worktree(_)));

    // Card MUST remain IN_REVIEW and session MUST stay Running!
    assert_eq!(svc.get_card(&card2.id).unwrap().status, CardStatus::InReview);
    assert_eq!(launcher.session_state(&sid2).unwrap(), SessionState::Running);

    // Main repo MUST be clean (no left-over conflict markers / MERGE_HEAD).
    let main_status = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&main_status.stdout).trim().is_empty(),
        "main worktree must remain clean after aborted merge conflict"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "# Main Version\n"
    );

    let events = svc.list_card_events(&card2.id).unwrap();
    assert!(events.iter().any(|e| e.event_type == "merge_failed"));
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

    let git_in = |dir: &Path, args: &[&str]| {
        let res = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(res.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&res.stderr));
    };

    // Switch main repo away from `main` onto a separate branch.
    git_in(&repo, &["checkout", "-b", "wip-other"]);

    let mut req = NewCardRequest::new("Other Branch Merge", "FF main without checkout", repo.to_string_lossy());
    req.harness = Some("mock".into());
    let card = svc.create_card(req, &ActorKind::human("davor")).unwrap();
    let out = dispatcher.dispatch_card(&card.id, "w-ob").unwrap();
    let sid = out.session.herdr_session_id.clone().unwrap();

    std::fs::write(out.workdir.join("new_feature.rs"), "// hello\n").unwrap();
    svc.submit_review(&card.id, &ActorKind::agent("w-ob"), "Done", None)
        .unwrap();

    let approved = dispatcher
        .approve(&card.id, &ActorKind::human("davor"), None)
        .unwrap();
    assert_eq!(approved.card.status, CardStatus::Done);
    assert!(approved.merge.as_ref().is_some_and(|m| m.merged && m.fast_forward));
    assert!(matches!(
        launcher.session_state(&sid).unwrap(),
        SessionState::Exited { .. }
    ));

    // Main repo stayed on `wip-other`, while `refs/heads/main` now contains `new_feature.rs`!
    let cur_branch = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&cur_branch.stdout).trim(), "wip-other");

    let show_file = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["show", "main:new_feature.rs"])
        .output()
        .unwrap();
    assert!(show_file.status.success());
    assert_eq!(String::from_utf8_lossy(&show_file.stdout), "// hello\n");
}
