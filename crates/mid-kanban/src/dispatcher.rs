use crate::db::now_epoch_secs;
use crate::harness::{ConfigurableHarness, DispatchCommand, HarnessAdapter, render_card_prompt};
use crate::model::{ActorKind, Card, CardStatus, KanbanError, SweepOutcome};
use crate::service::BoardService;
use crate::worktree::MergeResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default grace window before an `IN_PROGRESS` agent sitting `Idle` (with `turn >= 1`)
/// is automatically flagged as blocked waiting for user input.
pub const DEFAULT_IDLE_BLOCK_GRACE: Duration = Duration::from_secs(3);

/// Runtime state of a launched factory session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Running,
    Blocked {
        kind: Option<String>,
        reason: Option<String>,
    },
    /// Live interactive agent session that completed at least one turn (`turn >= 1`) and is now
    /// idle/done while the Kanban card is still `IN_PROGRESS`.
    Idle {
        turn: u64,
        reason: Option<String>,
    },
    Exited { code: Option<i32> },
    NotFound,
}

impl SessionState {
    /// Returns `true` while the underlying terminal/process is still alive.
    pub fn is_live(&self) -> bool {
        matches!(
            self,
            SessionState::Running | SessionState::Blocked { .. } | SessionState::Idle { .. }
        )
    }
}

/// Format a clear, human-readable blocked reason from an optional category (`kind`) and detail message.
pub fn format_blocked_reason(kind: Option<&str>, detail: Option<&str>) -> String {
    if let Some(msg) = detail.map(str::trim).filter(|s| !s.is_empty()) {
        return msg.to_string();
    }
    match kind
        .map(|k| k.trim().to_ascii_lowercase())
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        Some("permission") => "Waiting for user permission approval".to_string(),
        Some("question") => "Waiting for user answer".to_string(),
        Some("waiting_input") | Some("needs_input") => "Waiting for user input".to_string(),
        Some("auth") => "Waiting for authentication".to_string(),
        Some("quota") => "Blocked on quota limit".to_string(),
        Some("stalled") => "Agent appears stalled".to_string(),
        Some("error") => "Agent encountered an error and needs attention".to_string(),
        Some(other) => format!("Agent is blocked ({other})"),
        None => "Agent is blocked waiting for input".to_string(),
    }
}

/// Classify a `herdr-core` `terminal.get` JSON payload into a typed `SessionState`,
/// automatically surfacing OSC 7501 `blocked`/`error` prompts and post-turn `idle` waits.
pub fn classify_herdr_terminal_get(val: &Value) -> SessionState {
    let state = val
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("finished");
    if state != "live" {
        let code = val
            .get("exit_code")
            .and_then(|v| v.as_i64())
            .map(|c| c as i32);
        return SessionState::Exited { code };
    }

    let turn = val.get("turn").and_then(|v| v.as_u64()).unwrap_or(0);
    let status_val = val.get("status");
    let (status_state, status_kind, status_msg) = match status_val {
        Some(Value::Object(map)) => {
            let st = map
                .get("state")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            let kind = map
                .get("kind")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase());
            let msg = map
                .get("msg")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (st, kind, msg)
        }
        Some(Value::String(s)) => (Some(s.trim().to_ascii_lowercase()), None, None),
        _ => (None, None, None),
    };

    match status_state.as_deref() {
        Some("blocked" | "error" | "stalled" | "quota" | "waiting_input" | "needs_input") => {
            let effective_kind = status_kind.or_else(|| status_state.clone());
            let reason = format_blocked_reason(effective_kind.as_deref(), status_msg.as_deref());
            SessionState::Blocked {
                kind: effective_kind,
                reason: Some(reason),
            }
        }
        Some("idle" | "done") if turn >= 1 => {
            let reason = status_msg.unwrap_or_else(|| {
                format!("Waiting for user input (agent idle after turn {turn})")
            });
            SessionState::Idle {
                turn,
                reason: Some(reason),
            }
        }
        _ => SessionState::Running,
    }
}

/// Identifiers returned by a `SessionLauncher` when a worker session starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchedSession {
    /// Console session ID (`herdr-core` address like `t12` or `direct:<pid>`).
    pub herdr_session_id: Option<String>,
    /// Underlying agent harness resume ID, if known at launch.
    pub harness_session_id: Option<String>,
    /// Log file path for direct-process runs, if applicable.
    pub log_path: Option<PathBuf>,
}

/// Transport abstraction for launching and inspecting structured agent sessions.
pub trait SessionLauncher: Send + Sync {
    fn launch(
        &self,
        session_name: &str,
        card_id: &str,
        cmd: &DispatchCommand,
        log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError>;

    fn session_state(&self, console_session_id: &str) -> Result<SessionState, KanbanError>;

    /// Deliver a follow-up message to an existing live factory-owned session if supported.
    /// Returns `Ok(true)` if delivered, `Ok(false)` if session is not live or transport does not support interactive follow-ups.
    fn send_followup(&self, console_session_id: &str, message: &str) -> Result<bool, KanbanError>;

    fn terminate(&self, console_session_id: &str) -> Result<(), KanbanError>;

    /// Terminate a console session associated with `card_id`.
    /// When `require_card_label` is `true`, transports that support terminal labels only terminate
    /// if the live terminal's `mid_card_id` label matches `card_id` (avoiding killing a reused
    /// terminal address during background reconciliation).
    /// Returns `Ok(true)` if the session was closed or already gone, or `Ok(false)` if the
    /// address belonged to a different terminal and was left untouched.
    fn terminate_for_card(
        &self,
        console_session_id: &str,
        _card_id: &str,
        _require_card_label: bool,
    ) -> Result<bool, KanbanError> {
        self.terminate(console_session_id)?;
        Ok(true)
    }
}

/// Configuration for `HerdrSessionLauncher`.
#[derive(Debug, Clone)]
pub struct HerdrLauncherConfig {
    pub binary_path: Option<PathBuf>,
    pub session: Option<String>,
    pub env_overrides: Vec<(String, String)>,
}

impl Default for HerdrLauncherConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            session: std::env::var("HC_SESSION").ok(),
            env_overrides: Vec::new(),
        }
    }
}

impl HerdrLauncherConfig {
    pub fn resolve_binary(&self) -> Result<PathBuf, KanbanError> {
        if let Some(p) = &self.binary_path {
            if p.exists() {
                return Ok(p.clone());
            }
            return Err(KanbanError::Harness(format!(
                "configured herdr-core binary not found: {}",
                p.display()
            )));
        }

        if let Ok(home) = std::env::var("HOME") {
            for candidate in [
                PathBuf::from(&home).join(".local/bin/herdr-core"),
                PathBuf::from(&home).join(".local/bin/hc"),
            ] {
                if candidate.exists() {
                    return Ok(candidate);
                }
            }
        }

        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                for bin in ["herdr-core", "hc"] {
                    let candidate = dir.join(bin);
                    if candidate.exists() {
                        return Ok(candidate);
                    }
                }
            }
        }

        Err(KanbanError::Harness(
            "could not locate `herdr-core` or `hc` in ~/.local/bin or PATH".into(),
        ))
    }
}

/// Primary interactive console transport using `herdr-core connect` JSON-RPC 2.0 (`terminal.run`).
/// Spawns structured `argv` sessions in dedicated terminals (never spoofing keystrokes into user shells).
#[derive(Debug, Clone, Default)]
pub struct HerdrSessionLauncher {
    config: HerdrLauncherConfig,
}

impl HerdrSessionLauncher {
    pub fn new(config: HerdrLauncherConfig) -> Self {
        Self { config }
    }

    pub fn is_available(&self) -> bool {
        self.config.resolve_binary().is_ok()
    }

    fn call_rpc(&self, method: &str, params: Value) -> Result<Value, KanbanError> {
        let mut conn = HerdrRpcClient::connect(&self.config)?;
        conn.call(method, params)
    }

    /// Build verified OpenRPC `terminal.run` params for a `DispatchCommand`.
    pub fn build_terminal_run_params(
        session_name: &str,
        card_id: &str,
        cmd: &DispatchCommand,
    ) -> Value {
        let safe_name = sanitize_herdr_name(session_name);
        let mut env = cmd.env.clone();
        let argv: Vec<String> = if let Some(stdin_file) = &cmd.stdin_file {
            env.insert(
                "MID_STDIN_FILE".to_string(),
                stdin_file.to_string_lossy().to_string(),
            );
            let mut v = vec![
                "sh".to_string(),
                "-c".to_string(),
                "exec \"$@\" < \"$MID_STDIN_FILE\"".to_string(),
                "--".to_string(),
                cmd.program.clone(),
            ];
            v.extend(cmd.args.iter().cloned());
            v
        } else {
            let mut v = Vec::with_capacity(1 + cmd.args.len());
            v.push(cmd.program.clone());
            v.extend(cmd.args.iter().cloned());
            v
        };

        json!({
            "name": safe_name,
            "argv": argv,
            "cwd": cmd.cwd.to_string_lossy(),
            "env": env,
            "labels": {
                "mid_factory": "true",
                "mid_card_id": card_id,
            },
            "no_parent": true,
            "outlive_parent": true,
            "no_notify": true,
            "wait": false,
        })
    }
}

impl SessionLauncher for HerdrSessionLauncher {
    fn launch(
        &self,
        session_name: &str,
        card_id: &str,
        cmd: &DispatchCommand,
        _log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError> {
        let params = Self::build_terminal_run_params(session_name, card_id, cmd);
        let res = self.call_rpc("terminal.run", params)?;
        let address = res
            .get("address")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| {
                KanbanError::Harness(format!(
                    "herdr-core terminal.run response missing 'address': {res}"
                ))
            })?;
        Ok(LaunchedSession {
            herdr_session_id: Some(address),
            harness_session_id: None,
            log_path: None,
        })
    }

    fn session_state(&self, console_session_id: &str) -> Result<SessionState, KanbanError> {
        match self.call_rpc(
            "terminal.get",
            json!({ "terminal": console_session_id }),
        ) {
            Ok(val) => Ok(classify_herdr_terminal_get(&val)),
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => {
                Ok(SessionState::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    fn send_followup(&self, console_session_id: &str, message: &str) -> Result<bool, KanbanError> {
        if !self.session_state(console_session_id)?.is_live() {
            return Ok(false);
        }
        match self.call_rpc(
            "terminal.send",
            json!({
                "terminal": console_session_id,
                "text": message,
                "force": false,
            }),
        ) {
            Ok(_) => Ok(true),
            Err(KanbanError::Harness(msg))
                if msg.contains("finished") || msg.contains("not_found") =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn terminate(&self, console_session_id: &str) -> Result<(), KanbanError> {
        let mut conn = HerdrRpcClient::connect(&self.config)?;
        match conn.call(
            "terminal.kill",
            json!({ "terminal": console_session_id }),
        ) {
            Ok(_) => {
                // Remove the finished terminal record so closed factory sessions do not linger.
                let _ = conn.call("terminal.rm", json!({ "terminal": console_session_id }));
                Ok(())
            }
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn terminate_for_card(
        &self,
        console_session_id: &str,
        card_id: &str,
        require_card_label: bool,
    ) -> Result<bool, KanbanError> {
        let mut conn = HerdrRpcClient::connect(&self.config)?;
        match conn.call(
            "terminal.get",
            json!({ "terminal": console_session_id }),
        ) {
            Ok(val) => {
                let label_card_id = val
                    .get("labels")
                    .and_then(|l| l.get("mid_card_id"))
                    .and_then(|v| v.as_str());
                match label_card_id {
                    Some(owner) if owner != card_id => return Ok(false),
                    None if require_card_label => return Ok(false),
                    _ => {}
                }
            }
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => return Ok(true),
            Err(e) => return Err(e),
        }

        match conn.call(
            "terminal.kill",
            json!({ "terminal": console_session_id }),
        ) {
            Ok(_) => {
                let _ = conn.call("terminal.rm", json!({ "terminal": console_session_id }));
                Ok(true)
            }
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => Ok(true),
            Err(e) => Err(e),
        }
    }
}

struct HerdrRpcClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
}

impl HerdrRpcClient {
    fn connect(cfg: &HerdrLauncherConfig) -> Result<Self, KanbanError> {
        let bin = cfg.resolve_binary()?;
        let mut cmd = Command::new(&bin);
        cmd.arg("connect");
        if let Some(sess) = &cfg.session {
            cmd.arg("--session").arg(sess);
        }
        for (k, v) in &cfg.env_overrides {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().map_err(|e| {
            KanbanError::Harness(format!("failed to spawn {} connect: {e}", bin.display()))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| KanbanError::Harness("missing stdin on herdr-core connect".into()))?;
        let stdout = BufReader::new(
            child.stdout.take().ok_or_else(|| {
                KanbanError::Harness("missing stdout on herdr-core connect".into())
            })?,
        );

        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: AtomicU64::new(1),
        };
        let _ = client.call("hello", json!({ "generation": 1 }))?;
        Ok(client)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, KanbanError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut encoded = serde_json::to_string(&req)
            .map_err(|e| KanbanError::Harness(format!("JSON encode error: {e}")))?;
        encoded.push('\n');
        self.stdin
            .write_all(encoded.as_bytes())
            .map_err(|e| KanbanError::Harness(format!("herdr-core write error: {e}")))?;
        self.stdin
            .flush()
            .map_err(|e| KanbanError::Harness(format!("herdr-core flush error: {e}")))?;

        let mut line = String::new();
        loop {
            line.clear();
            let n = self
                .stdout
                .read_line(&mut line)
                .map_err(|e| KanbanError::Harness(format!("herdr-core read error: {e}")))?;
            if n == 0 {
                return Err(KanbanError::Harness(
                    "herdr-core connect closed unexpectedly".into(),
                ));
            }
            let msg: Value = serde_json::from_str(line.trim()).map_err(|e| {
                KanbanError::Harness(format!("invalid JSON from herdr-core: {e}"))
            })?;
            if msg.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    let kind = err
                        .get("data")
                        .and_then(|d| d.get("kind"))
                        .and_then(|k| k.as_str())
                        .unwrap_or("rpc_error");
                    let message = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown error");
                    return Err(KanbanError::Harness(format!("{kind}: {message}")));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }
}

impl Drop for HerdrRpcClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum DirectChildRecord {
    Running(Child),
    Exited(Option<i32>),
}

/// Direct OS process launcher with log capture (`<state_dir>/logs/<card_id>.log`).
/// Used for headless runs, tests, and environments without `herdr-core`.
#[derive(Default)]
pub struct DirectProcessLauncher {
    children: Mutex<HashMap<String, DirectChildRecord>>,
}

impl DirectProcessLauncher {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SessionLauncher for DirectProcessLauncher {
    fn launch(
        &self,
        _session_name: &str,
        _card_id: &str,
        cmd: &DispatchCommand,
        log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError> {
        if let Some(parent) = log_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?;
        let err_file = log_file.try_clone()?;

        let mut proc_cmd = Command::new(&cmd.program);
        proc_cmd
            .args(&cmd.args)
            .current_dir(&cmd.cwd)
            .envs(&cmd.env)
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(err_file));

        if let Some(stdin_path) = &cmd.stdin_file {
            let f = File::open(stdin_path)?;
            proc_cmd.stdin(Stdio::from(f));
        } else {
            proc_cmd.stdin(Stdio::null());
        }

        let child = proc_cmd.spawn().map_err(|e| {
            KanbanError::Harness(format!(
                "failed to spawn '{}' in {}: {e}",
                cmd.program,
                cmd.cwd.display()
            ))
        })?;
        let pid = child.id();
        let sid = format!("direct:{pid}");
        if let Ok(mut map) = self.children.lock() {
            map.insert(sid.clone(), DirectChildRecord::Running(child));
        }

        Ok(LaunchedSession {
            herdr_session_id: Some(sid),
            harness_session_id: None,
            log_path: Some(log_path.to_path_buf()),
        })
    }

    fn session_state(&self, console_session_id: &str) -> Result<SessionState, KanbanError> {
        let mut map = self
            .children
            .lock()
            .map_err(|_| KanbanError::Other("direct launcher mutex poisoned".into()))?;
        let Some(rec) = map.get_mut(console_session_id) else {
            return Ok(SessionState::NotFound);
        };
        match rec {
            DirectChildRecord::Exited(code) => Ok(SessionState::Exited { code: *code }),
            DirectChildRecord::Running(child) => match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code();
                    *rec = DirectChildRecord::Exited(code);
                    Ok(SessionState::Exited { code })
                }
                Ok(None) => Ok(SessionState::Running),
                Err(e) => Err(KanbanError::Io(e)),
            },
        }
    }

    fn send_followup(&self, _console_session_id: &str, _message: &str) -> Result<bool, KanbanError> {
        Ok(false)
    }

    fn terminate(&self, console_session_id: &str) -> Result<(), KanbanError> {
        let mut map = self
            .children
            .lock()
            .map_err(|_| KanbanError::Other("direct launcher mutex poisoned".into()))?;
        if let Some(DirectChildRecord::Running(child)) = map.get_mut(console_session_id) {
            let _ = child.kill();
            let status = child.wait().ok().and_then(|s| s.code());
            map.insert(
                console_session_id.to_string(),
                DirectChildRecord::Exited(status),
            );
        }
        Ok(())
    }
}

/// Auto-selecting launcher that uses `HerdrSessionLauncher` when `herdr-core` is available
/// and falls back to `DirectProcessLauncher` otherwise.
pub struct AutoSessionLauncher {
    herdr: HerdrSessionLauncher,
    direct: DirectProcessLauncher,
}

impl AutoSessionLauncher {
    pub fn new(herdr_cfg: HerdrLauncherConfig) -> Self {
        Self {
            herdr: HerdrSessionLauncher::new(herdr_cfg),
            direct: DirectProcessLauncher::new(),
        }
    }
}

impl Default for AutoSessionLauncher {
    fn default() -> Self {
        Self::new(HerdrLauncherConfig::default())
    }
}

impl SessionLauncher for AutoSessionLauncher {
    fn launch(
        &self,
        session_name: &str,
        card_id: &str,
        cmd: &DispatchCommand,
        log_path: &Path,
    ) -> Result<LaunchedSession, KanbanError> {
        if self.herdr.is_available() {
            match self.herdr.launch(session_name, card_id, cmd, log_path) {
                Ok(sess) => return Ok(sess),
                Err(e) => {
                    tracing::warn!(
                        "herdr-core launch unavailable ({e}); falling back to direct process launcher"
                    );
                }
            }
        }
        self.direct.launch(session_name, card_id, cmd, log_path)
    }

    fn session_state(&self, console_session_id: &str) -> Result<SessionState, KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct.session_state(console_session_id)
        } else {
            self.herdr.session_state(console_session_id)
        }
    }

    fn send_followup(&self, console_session_id: &str, message: &str) -> Result<bool, KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct.send_followup(console_session_id, message)
        } else {
            self.herdr.send_followup(console_session_id, message)
        }
    }

    fn terminate(&self, console_session_id: &str) -> Result<(), KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct.terminate(console_session_id)
        } else {
            self.herdr.terminate(console_session_id)
        }
    }

    fn terminate_for_card(
        &self,
        console_session_id: &str,
        card_id: &str,
        require_card_label: bool,
    ) -> Result<bool, KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct
                .terminate_for_card(console_session_id, card_id, require_card_label)
        } else {
            self.herdr
                .terminate_for_card(console_session_id, card_id, require_card_label)
        }
    }
}

/// Outcome of human approval (`IN_REVIEW -> DONE`) including merge and session closure status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApproveOutcome {
    pub card: Card,
    pub merge: Option<MergeResult>,
    pub closed_session_id: Option<String>,
    pub session_close_error: Option<String>,
}

/// Outcome of dispatching or context-preservingly resuming a card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DispatchOutcome {
    pub card: Card,
    pub workdir: PathBuf,
    pub prompt_file: PathBuf,
    pub session: LaunchedSession,
    pub resumed: bool,
    pub resume_strategy: Option<String>,
}

/// Handle for a background heartbeat & exit-code monitor thread.
pub struct MonitorHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<Result<(), KanbanError>>>,
}

impl MonitorHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }

    pub fn wait(mut self) -> Result<(), KanbanError> {
        if let Some(j) = self.join.take() {
            match j.join() {
                Ok(res) => res,
                Err(_) => Err(KanbanError::Other("monitor thread panicked".into())),
            }
        } else {
            Ok(())
        }
    }
}

impl Drop for MonitorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Coordinates atomic claiming, worktree preparation, prompt generation, harness dispatch,
/// context-preserving rejection/resume, lease heartbeats, and crash reconciliation.
pub struct FactoryDispatcher {
    service: Arc<BoardService>,
    launcher: Arc<dyn SessionLauncher>,
}

impl FactoryDispatcher {
    pub fn new(service: Arc<BoardService>, launcher: Arc<dyn SessionLauncher>) -> Self {
        Self { service, launcher }
    }

    pub fn service(&self) -> &Arc<BoardService> {
        &self.service
    }

    pub fn launcher(&self) -> &Arc<dyn SessionLauncher> {
        &self.launcher
    }

    /// Atomically claim the next eligible `TODO` card, prepare its workdir, generate its prompt,
    /// and launch its configured harness session.
    pub fn dispatch_next(&self, owner: &str) -> Result<DispatchOutcome, KanbanError> {
        let actor = ActorKind::agent(owner);
        let claimed = self.service.claim_next(owner, &actor)?;
        self.launch_claimed_card(claimed, owner, &actor, None)
    }

    /// Atomically claim a specific `TODO` card and launch its configured harness session.
    pub fn dispatch_card(
        &self,
        card_id: &str,
        owner: &str,
    ) -> Result<DispatchOutcome, KanbanError> {
        let actor = ActorKind::agent(owner);
        let claimed = self.service.claim_card(card_id, owner, &actor)?;
        self.launch_claimed_card(claimed, owner, &actor, None)
    }

    /// Human-only rejection (`IN_REVIEW -> IN_PROGRESS`) with context-preserving resume:
    /// 1. Persists the review note and transitions `IN_REVIEW -> IN_PROGRESS`.
    /// 2. Tries delivering the review note to a still-live console session (`live_console_followup`).
    /// 3. Else tries resuming via `harness_session_id` (`harness_resume`, e.g. `agy --resume <id>`).
    /// 4. Only if the previous session is dead/unresumable: logs `resume_fallback` and dispatches
    ///    a fresh session seeded with the full `card_events` history + review note.
    pub fn reject_and_resume(
        &self,
        card_id: &str,
        actor: &ActorKind,
        review_note: &str,
        owner: &str,
    ) -> Result<DispatchOutcome, KanbanError> {
        let card = self
            .service
            .reject(card_id, actor, review_note, Some(owner))?;
        let sys = ActorKind::system("dispatcher");
        let workdir = match self.service.prepare_workdir(&card.id, &sys) {
            Ok(w) => w,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    "reject_and_resume worktree preparation failed",
                    e,
                );
            }
        };
        let events = match self.service.list_card_events(&card.id) {
            Ok(evs) => evs,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    "reject_and_resume failed loading card events",
                    e,
                );
            }
        };
        let prompt_text = render_card_prompt(
            &card,
            &workdir,
            owner,
            &self.service.config().state_dir,
            &events,
            Some(review_note),
        );
        let prompt_file = match self.write_prompt_file(&card.id, &prompt_text) {
            Ok(p) => p,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    "reject_and_resume failed writing prompt file",
                    e,
                );
            }
        };
        let log_path = self.service.config().logs_dir().join(format!("{}.log", card.id));
        let session_name = make_session_name(&card.id);

        // Strategy 1: Reuse still-live interactive console session.
        if let Some(console_id) = card.herdr_session_id.clone()
            && self
                .launcher
                .session_state(&console_id)
                .is_ok_and(|st| st.is_live())
        {
            let followup = format!(
                "HUMAN REVIEW REJECTED card {}: {}\nPlease address this feedback, re-verify, and re-submit via `mid-factory board review {}`.",
                card.id,
                review_note.trim(),
                card.id
            );
            if matches!(self.launcher.send_followup(&console_id, &followup), Ok(true)) {
                let _ = self.service.append_event(
                    &card.id,
                    &sys,
                    "session_resumed",
                    &json!({
                        "strategy": "live_console_followup",
                        "herdr_session_id": console_id,
                    }),
                );
                let refreshed = self.service.get_card(&card.id)?;
                return Ok(DispatchOutcome {
                    card: refreshed,
                    workdir,
                    prompt_file,
                    session: LaunchedSession {
                        herdr_session_id: Some(console_id),
                        harness_session_id: card.harness_session_id.clone(),
                        log_path: None,
                    },
                    resumed: true,
                    resume_strategy: Some("live_console_followup".to_string()),
                });
            }
        }

        let harness = match self.resolve_harness(&card.harness) {
            Ok(h) => h,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    "reject_and_resume failed resolving harness",
                    e,
                );
            }
        };

        // Strategy 2: Resume via persisted harness_session_id (e.g. `agy --resume <id>`).
        if let Some(hsid) = card.harness_session_id.clone() {
            let resume_cmd_opt = match harness.build_resume_command(
                &card,
                &workdir,
                &hsid,
                &prompt_file,
                &prompt_text,
            ) {
                Ok(cmd) => cmd,
                Err(e) => {
                    return self.fail_after_in_progress(
                        &card.id,
                        "reject_and_resume failed building resume command",
                        e,
                    );
                }
            };
            if let Some(resume_cmd) = resume_cmd_opt {
                match self
                    .launcher
                    .launch(&session_name, &card.id, &resume_cmd, &log_path)
                {
                    Ok(launched) => {
                        let updated = self.service.set_session_ids(
                            &card.id,
                            Some(launched.herdr_session_id.clone()),
                            Some(Some(hsid.clone())),
                            &sys,
                        )?;
                        let _ = self.service.append_event(
                            &card.id,
                            &sys,
                            "session_resumed",
                            &json!({
                                "strategy": "harness_resume",
                                "harness_session_id": hsid,
                                "herdr_session_id": launched.herdr_session_id,
                            }),
                        );
                        return Ok(DispatchOutcome {
                            card: updated,
                            workdir,
                            prompt_file,
                            session: launched,
                            resumed: true,
                            resume_strategy: Some("harness_resume".to_string()),
                        });
                    }
                    Err(e) => {
                        let _ = self.service.append_event(
                            &card.id,
                            &sys,
                            "resume_attempt_failed",
                            &json!({
                                "strategy": "harness_resume",
                                "harness_session_id": hsid,
                                "error": e.to_string(),
                            }),
                        );
                    }
                }
            }
        }

        // Strategy 3: Fallback — previous session is dead or unresumable.
        let fallback_reason = if card.herdr_session_id.is_none() && card.harness_session_id.is_none()
        {
            "no prior session IDs recorded"
        } else {
            "previous console session is no longer running and harness resume is unavailable"
        };

        let _ = self.service.append_event(
            &card.id,
            &sys,
            "resume_fallback",
            &json!({
                "reason": fallback_reason,
                "previous_herdr_session_id": card.herdr_session_id,
                "previous_harness_session_id": card.harness_session_id,
                "event_history_count": events.len(),
            }),
        );

        let start_cmd =
            match harness.build_start_command(&card, &workdir, &prompt_file, &prompt_text) {
                Ok(cmd) => cmd,
                Err(e) => {
                    return self.fail_after_in_progress(
                        &card.id,
                        "reject_and_resume failed building fallback command",
                        e,
                    );
                }
            };
        let launched = match self
            .launcher
            .launch(&session_name, &card.id, &start_cmd, &log_path)
        {
            Ok(s) => s,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    "reject_and_resume fallback session launch failed",
                    e,
                );
            }
        };
        let updated = self.service.set_session_ids(
            &card.id,
            Some(launched.herdr_session_id.clone()),
            Some(launched.harness_session_id.clone()),
            &sys,
        )?;
        let _ = self.service.append_event(
            &card.id,
            &sys,
            "dispatched",
            &json!({
                "mode": "fresh_with_history",
                "harness": card.harness,
                "workdir": workdir.to_string_lossy(),
                "prompt_file": prompt_file.to_string_lossy(),
                "herdr_session_id": launched.herdr_session_id,
            }),
        );

        Ok(DispatchOutcome {
            card: updated,
            workdir,
            prompt_file,
            session: launched,
            resumed: false,
            resume_strategy: Some("fresh_with_history".to_string()),
        })
    }

    fn fail_after_in_progress<T>(
        &self,
        card_id: &str,
        context: &str,
        err: KanbanError,
    ) -> Result<T, KanbanError> {
        let _ = self.service.record_failure(
            card_id,
            &ActorKind::system("dispatcher"),
            &format!("{context}: {err}"),
        );
        Err(err)
    }

    /// Spawn a background heartbeat, blocked-state sync, & exit-code monitor for an active session.
    /// Extends the lease every `heartbeat_interval` while live (including when blocked waiting for
    /// user input), automatically updates the card's blocked state from live session telemetry, and
    /// records a failure if the process exits non-zero or exits without transitioning out of `IN_PROGRESS`.
    pub fn spawn_monitor(
        &self,
        card_id: String,
        owner: String,
        console_session_id: String,
        heartbeat_interval: Option<Duration>,
    ) -> MonitorHandle {
        self.spawn_monitor_with_grace(
            card_id,
            owner,
            console_session_id,
            heartbeat_interval,
            DEFAULT_IDLE_BLOCK_GRACE,
        )
    }

    /// Variant of `spawn_monitor` with a configurable grace duration before post-turn `Idle`
    /// sessions are automatically marked blocked (useful for deterministic tests).
    pub fn spawn_monitor_with_grace(
        &self,
        card_id: String,
        owner: String,
        console_session_id: String,
        heartbeat_interval: Option<Duration>,
        idle_block_grace: Duration,
    ) -> MonitorHandle {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let service = Arc::clone(&self.service);
        let launcher = Arc::clone(&self.launcher);
        let hb_interval = heartbeat_interval
            .unwrap_or_else(|| Duration::from_secs(service.config().heartbeat_secs.max(1)));

        let join = thread::spawn(move || {
            monitor_loop(
                &service,
                &launcher,
                &card_id,
                &owner,
                &console_session_id,
                hb_interval,
                idle_block_grace,
                &stop_clone,
            )
        });

        MonitorHandle {
            stop,
            join: Some(join),
        }
    }

    /// **Mandatory human-only** approval (`IN_REVIEW -> DONE`):
    /// 1. Merges the card's worktree branch into `base_branch` (committing any uncommitted
    ///    worktree changes first). If merging fails (e.g. conflict), the card remains in
    ///    `IN_REVIEW` and the agent session stays open so the issue can be resolved.
    /// 2. Transitions the card to `DONE`.
    /// 3. Closes the card's associated agent session.
    ///
    /// Session termination errors do not roll back an already-persisted approval; instead they
    /// are logged, recorded as `session_close_failed` in `card_events`, and surfaced via
    /// `ApproveOutcome::session_close_error`.
    pub fn approve(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<ApproveOutcome, KanbanError> {
        let (card, merge) = self
            .service
            .approve_with_merge_outcome(card_id, actor, note)?;
        let Some(sid) = card
            .herdr_session_id
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return Ok(ApproveOutcome {
                card,
                merge,
                closed_session_id: None,
                session_close_error: None,
            });
        };

        let sys = ActorKind::system("dispatcher");
        match self.launcher.terminate_for_card(&sid, &card.id, false) {
            Ok(true) => {
                let updated = self
                    .service
                    .clear_herdr_session_id(&card.id, &sid, "approved_done", &sys)?;
                Ok(ApproveOutcome {
                    card: updated,
                    merge,
                    closed_session_id: Some(sid),
                    session_close_error: None,
                })
            }
            Ok(false) => {
                let updated = self.service.clear_herdr_session_id(
                    &card.id,
                    &sid,
                    "session_reassigned_skipped",
                    &sys,
                )?;
                Ok(ApproveOutcome {
                    card: updated,
                    merge,
                    closed_session_id: None,
                    session_close_error: None,
                })
            }
            Err(e) => {
                let err_str = e.to_string();
                tracing::warn!(
                    "card {} approved to DONE, but failed closing session '{}': {}",
                    card.id,
                    sid,
                    err_str
                );
                let _ = self.service.append_event(
                    &card.id,
                    &sys,
                    "session_close_failed",
                    &json!({
                        "herdr_session_id": sid,
                        "reason": "approved_done",
                        "error": err_str,
                    }),
                );
                Ok(ApproveOutcome {
                    card,
                    merge,
                    closed_session_id: None,
                    session_close_error: Some(err_str),
                })
            }
        }
    }

    /// Close any lingering console sessions still attached to `DONE` cards (for example, cards
    /// approved via `BoardService::approve` directly or from another process).
    /// Returns `(card_id, closed_session_id)` pairs for sessions that were closed.
    pub fn reconcile_done_sessions(&self) -> Result<Vec<(String, String)>, KanbanError> {
        let done_cards = self.service.list_cards(Some(CardStatus::Done))?;
        let sys = ActorKind::system("dispatcher");
        let mut closed = Vec::new();

        for card in done_cards {
            let Some(sid) = card
                .herdr_session_id
                .clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            match self.launcher.terminate_for_card(&sid, &card.id, true) {
                Ok(true) => {
                    let _ = self.service.clear_herdr_session_id(
                        &card.id,
                        &sid,
                        "reconciled_done",
                        &sys,
                    );
                    closed.push((card.id, sid));
                }
                Ok(false) => {
                    // Terminal address no longer belongs to this DONE card; clear stale pointer.
                    let _ = self.service.clear_herdr_session_id(
                        &card.id,
                        &sid,
                        "session_reassigned_skipped",
                        &sys,
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "reconcile_done_sessions failed closing session '{}' for DONE card {}: {}",
                        sid,
                        card.id,
                        e
                    );
                }
            }
        }

        Ok(closed)
    }

    /// Sweep expired leases, terminate any orphaned live sessions belonging to swept cards,
    /// and close any lingering sessions still attached to `DONE` cards.
    pub fn sweep_and_reconcile(&self) -> Result<Vec<SweepOutcome>, KanbanError> {
        let outcomes = self.service.sweep_expired_leases()?;
        for outcome in &outcomes {
            if let Some(sid) = &outcome.previous_herdr_session_id
                && self.launcher.session_state(sid).is_ok_and(|st| st.is_live())
            {
                let _ = self.launcher.terminate(sid);
            }
        }
        let _ = self.reconcile_done_sessions();
        Ok(outcomes)
    }

    fn launch_claimed_card(
        &self,
        card: Card,
        owner: &str,
        actor: &ActorKind,
        review_note: Option<&str>,
    ) -> Result<DispatchOutcome, KanbanError> {
        let workdir = match self.service.prepare_workdir(&card.id, actor) {
            Ok(w) => w,
            Err(e) => {
                let _ = self.service.record_failure(
                    &card.id,
                    &ActorKind::system("dispatcher"),
                    &format!("worktree preparation failed: {e}"),
                );
                return Err(e);
            }
        };

        let events = self.service.list_card_events(&card.id)?;
        let refreshed = self.service.get_card(&card.id)?;
        let prompt_text = render_card_prompt(
            &refreshed,
            &workdir,
            owner,
            &self.service.config().state_dir,
            &events,
            review_note,
        );
        let prompt_file = match self.write_prompt_file(&refreshed.id, &prompt_text) {
            Ok(p) => p,
            Err(e) => {
                return self.fail_after_in_progress(
                    &refreshed.id,
                    "failed writing prompt file",
                    e,
                );
            }
        };
        let harness = match self.resolve_harness(&refreshed.harness) {
            Ok(h) => h,
            Err(e) => {
                return self.fail_after_in_progress(&refreshed.id, "failed resolving harness", e);
            }
        };
        let cmd = match harness.build_start_command(&refreshed, &workdir, &prompt_file, &prompt_text) {
            Ok(c) => c,
            Err(e) => {
                return self.fail_after_in_progress(
                    &refreshed.id,
                    "failed building start command",
                    e,
                );
            }
        };
        let log_path = self
            .service
            .config()
            .logs_dir()
            .join(format!("{}.log", refreshed.id));
        let session_name = make_session_name(&refreshed.id);

        let launched = match self
            .launcher
            .launch(&session_name, &refreshed.id, &cmd, &log_path)
        {
            Ok(s) => s,
            Err(e) => {
                let _ = self.service.record_failure(
                    &refreshed.id,
                    &ActorKind::system("dispatcher"),
                    &format!("session launch failed: {e}"),
                );
                return Err(e);
            }
        };

        let updated = self.service.set_session_ids(
            &refreshed.id,
            Some(launched.herdr_session_id.clone()),
            launched.harness_session_id.clone().map(Some),
            &ActorKind::system("dispatcher"),
        )?;

        let _ = self.service.append_event(
            &refreshed.id,
            actor,
            "dispatched",
            &json!({
                "harness": refreshed.harness,
                "workdir": workdir.to_string_lossy(),
                "prompt_file": prompt_file.to_string_lossy(),
                "herdr_session_id": launched.herdr_session_id,
                "log_path": launched.log_path.as_ref().map(|p| p.to_string_lossy().to_string()),
            }),
        );

        Ok(DispatchOutcome {
            card: updated,
            workdir,
            prompt_file,
            session: launched,
            resumed: false,
            resume_strategy: None,
        })
    }

    fn resolve_harness(&self, name: &str) -> Result<ConfigurableHarness, KanbanError> {
        let cfg = self
            .service
            .config()
            .harness_config(name)
            .ok_or_else(|| KanbanError::Harness(format!("unknown harness '{name}'")))?;
        Ok(ConfigurableHarness::new(cfg.clone()))
    }

    fn write_prompt_file(&self, card_id: &str, text: &str) -> Result<PathBuf, KanbanError> {
        let dir = self.service.config().prompts_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{card_id}.md"));
        std::fs::write(&path, text)?;
        Ok(path)
    }
}

#[allow(clippy::too_many_arguments)]
fn monitor_loop(
    service: &BoardService,
    launcher: &Arc<dyn SessionLauncher>,
    card_id: &str,
    owner: &str,
    console_session_id: &str,
    hb_interval: Duration,
    idle_block_grace: Duration,
    stop: &AtomicBool,
) -> Result<(), KanbanError> {
    let poll_step = hb_interval.min(Duration::from_millis(50));
    let mut last_hb = Instant::now();
    let mut idle_since: Option<Instant> = None;
    let mut auto_blocked = false;
    let sys = ActorKind::system("dispatcher");

    while !stop.load(Ordering::Relaxed) {
        let card = service.get_card(card_id)?;
        if card.status != CardStatus::InProgress || card.lease_owner.as_deref() != Some(owner) {
            return Ok(());
        }

        match launcher.session_state(console_session_id)? {
            SessionState::Running => {
                idle_since = None;
                let stale_auto_block = card.is_blocked
                    && card.blocked_kind.as_deref() != Some("manual")
                    && card
                        .blocked_at
                        .is_some_and(|ts| now_epoch_secs().saturating_sub(ts) >= 5);
                if auto_blocked || stale_auto_block {
                    let _ = service.unblock_card(card_id, &sys, Some("Agent resumed working"));
                    auto_blocked = false;
                }
                if last_hb.elapsed() >= hb_interval {
                    let _ = service.heartbeat(card_id, owner);
                    last_hb = Instant::now();
                }
            }
            SessionState::Blocked { kind, reason } => {
                idle_since = None;
                let msg = reason
                    .unwrap_or_else(|| format_blocked_reason(kind.as_deref(), None));
                let _ = service.block_card(card_id, &sys, &msg, kind.as_deref());
                auto_blocked = true;
                if last_hb.elapsed() >= hb_interval {
                    let _ = service.heartbeat(card_id, owner);
                    last_hb = Instant::now();
                }
            }
            SessionState::Idle { turn, reason } => {
                let started = *idle_since.get_or_insert_with(Instant::now);
                if started.elapsed() >= idle_block_grace {
                    let msg = reason.unwrap_or_else(|| {
                        format!("Waiting for user input (agent idle after turn {turn})")
                    });
                    let _ = service.block_card(card_id, &sys, &msg, Some("waiting_input"));
                    auto_blocked = true;
                }
                if last_hb.elapsed() >= hb_interval {
                    let _ = service.heartbeat(card_id, owner);
                    last_hb = Instant::now();
                }
            }
            SessionState::Exited { code } => {
                // Re-read card state in case the process transitioned the card right before exiting.
                let latest = service.get_card(card_id)?;
                if latest.status == CardStatus::InProgress {
                    let reason = match code {
                        Some(0) => {
                            "harness process exited with code 0 without transitioning card out of IN_PROGRESS"
                                .to_string()
                        }
                        Some(c) => format!("harness process crashed with exit code {c}"),
                        None => "harness process terminated by signal without transitioning card"
                            .to_string(),
                    };
                    let _ = service.record_failure(card_id, &sys, &reason);
                }
                return Ok(());
            }
            SessionState::NotFound => {
                let latest = service.get_card(card_id)?;
                if latest.status == CardStatus::InProgress {
                    let _ = service.record_failure(
                        card_id,
                        &sys,
                        &format!("session '{console_session_id}' vanished while card was IN_PROGRESS"),
                    );
                }
                return Ok(());
            }
        }

        thread::sleep(poll_step);
    }

    Ok(())
}

fn make_session_name(card_id: &str) -> String {
    let short: String = card_id
        .trim_start_matches("card-")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(20)
        .collect();
    sanitize_herdr_name(&format!("factory-{short}"))
}

fn sanitize_herdr_name(raw: &str) -> String {
    let cleaned: String = raw
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "factory-worker".to_string()
    } else {
        cleaned
    }
}
