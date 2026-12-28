use crate::db::now_epoch_secs;
use crate::harness::{
    ConfigurableHarness, DispatchCommand, HarnessAdapter, render_card_prompt,
    render_pre_review_prompt, render_status_check_prompt,
};
use crate::model::{
    ActorKind, Card, CardStatus, GuardrailKind, GuardrailPolicy, GuardrailTrip, KanbanError,
    MAX_CONFLICT_RESOLUTION_ROUNDS, ReviewStage, SweepOutcome, TelemetryState,
    format_guardrail_duration,
};
use crate::planner::{
    ApplyPlanOutcome, CardPlanPatch, PlanSpec, PlannerRunState, render_decompose_epic_prompt,
    render_planner_prompt,
};
use crate::review::MergeReadiness;
use crate::service::BoardService;
use crate::usage::{UsageCollector, UsageHarnessFamily};
use crate::verify::{VerificationReport, VerificationStepResult};
use crate::worktree::MergeResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default grace window before an `IN_PROGRESS` agent sitting `Idle` (with `turn >= 1`)
/// is checked for status and flagged as blocked waiting for user input.
pub const DEFAULT_IDLE_BLOCK_GRACE: Duration = Duration::from_secs(3);

/// Minimum cooldown between automatic one-shot status check-ins on the same card, preventing
/// any possibility of repeated status-check loops burning tokens.
pub const DEFAULT_STATUS_CHECK_COOLDOWN: Duration = Duration::from_secs(300);

/// `herdr-core` label key that opts a terminal into the official `herdr-app` window.
pub const HERDR_SPACE_LABEL: &str = "herdr.space";

/// Marker label recording that MidMngmnt has already enrolled a terminal with `herdr-app`
/// (so we do not override an explicit `terminal.park` / "Send back" action by the user).
pub const MID_HERDR_ENROLLED_LABEL: &str = "mid_herdr_enrolled";

/// Deterministic fallback `herdr.space` ID (`"MidMngmntFactory"` in lowercase hex, matching
/// `herdr-app`'s `sp<32-hex>` ID format) used only when the target machine has no existing
/// `herdr-app` spaces yet. `herdr-app` automatically creates a space for an unknown space ID.
pub const DEFAULT_HERDR_SPACE_ID: &str = "sp4d69644d6e676d6e74466163746f7279";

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

/// Card-ownership-aware variant of [`classify_herdr_terminal_get`].
/// If the terminal carries a `labels.mid_card_id` belonging to a *different* card (address reuse),
/// returns [`SessionState::NotFound`] so callers never mistake another card's live terminal for
/// this card's session.
pub fn classify_herdr_terminal_get_for_card(val: &Value, card_id: &str) -> SessionState {
    if let Some(owner_card_id) = val
        .get("labels")
        .and_then(|l| l.get("mid_card_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && owner_card_id != card_id
    {
        return SessionState::NotFound;
    }
    classify_herdr_terminal_get(val)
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

    /// Inspect session state for a specific `card_id`.
    /// Transports that tag sessions with a card identifier (e.g. `herdr-core` `labels.mid_card_id`
    /// or Linux `/proc/<pid>/environ` `MID_CARD_ID`) return `SessionState::NotFound` if the
    /// session address/PID has been reassigned to a different card.
    fn session_state_for_card(
        &self,
        console_session_id: &str,
        _card_id: &str,
    ) -> Result<SessionState, KanbanError> {
        self.session_state(console_session_id)
    }

    /// Batch-inspect session states for multiple `(card_id, console_session_id)` pairs.
    /// Transports like `HerdrSessionLauncher` override this to reuse a single RPC connection
    /// across all active cards instead of spawning one client subprocess per card.
    fn session_states_for_cards(
        &self,
        queries: &[(&str, &str)],
    ) -> HashMap<String, Result<SessionState, KanbanError>> {
        queries
            .iter()
            .map(|(card_id, sid)| {
                (
                    (*card_id).to_string(),
                    self.session_state_for_card(sid, card_id),
                )
            })
            .collect()
    }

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

    /// Ensure an already-running console session is enrolled for visibility in the official
    /// `herdr-app` window (if supported by the transport and not previously enrolled/parked).
    /// Returns `Ok(true)` if the session was newly enrolled, `Ok(false)` if already enrolled,
    /// already visible, not live, or unsupported.
    fn ensure_visible_in_herdr_app(
        &self,
        _console_session_id: &str,
        _preferred_paths: &[&Path],
    ) -> Result<bool, KanbanError> {
        Ok(false)
    }

    /// Read recent console output for a session (used by log-less transports like `herdr-core`
    /// when parsing CLI output such as `codex exec`).
    fn read_output(
        &self,
        _console_session_id: &str,
        _lines: usize,
    ) -> Result<Option<String>, KanbanError> {
        Ok(None)
    }
}

/// Configuration for `HerdrSessionLauncher`.
#[derive(Debug, Clone)]
pub struct HerdrLauncherConfig {
    pub binary_path: Option<PathBuf>,
    pub session: Option<String>,
    pub env_overrides: Vec<(String, String)>,
    /// Optional remote `herdr-core` machine name (e.g. `"macbookpro"`).
    /// `None` launches on the local machine; `Some(machine)` targets that machine exclusively
    /// via `terminal.run` `"on": machine` and never falls back to local direct execution.
    pub target_machine: Option<String>,
}

impl Default for HerdrLauncherConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            session: std::env::var("HC_SESSION").ok(),
            env_overrides: Vec::new(),
            target_machine: None,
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

    /// Return the configured remote machine target, if this launcher is pinned to a remote host.
    pub fn target_machine(&self) -> Option<&str> {
        self.config
            .target_machine
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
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
        Self::build_terminal_run_params_for_machine(session_name, card_id, cmd, None, None)
    }

    /// Build verified OpenRPC `terminal.run` params for a `DispatchCommand`, optionally
    /// attaching `herdr.space` so the official `herdr-app` immediately adopts and displays
    /// the session as a tab in that space.
    pub fn build_terminal_run_params_with_space(
        session_name: &str,
        card_id: &str,
        cmd: &DispatchCommand,
        herdr_space_id: Option<&str>,
    ) -> Value {
        Self::build_terminal_run_params_for_machine(
            session_name,
            card_id,
            cmd,
            herdr_space_id,
            None,
        )
    }

    /// Build verified OpenRPC `terminal.run` params for a `DispatchCommand`, optionally
    /// targeting a specific remote machine (`"on": machine`) and attaching `herdr.space`.
    pub fn build_terminal_run_params_for_machine(
        session_name: &str,
        card_id: &str,
        cmd: &DispatchCommand,
        herdr_space_id: Option<&str>,
        target_machine: Option<&str>,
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

        let mut labels = serde_json::Map::new();
        labels.insert("mid_factory".to_string(), Value::String("true".to_string()));
        labels.insert("mid_card_id".to_string(), Value::String(card_id.to_string()));
        if let Some(host_id) = cmd
            .env
            .get("MID_HOST_ID")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            labels.insert(
                "mid_host_id".to_string(),
                Value::String(host_id.to_string()),
            );
        }
        if let Some(space_id) = herdr_space_id.map(str::trim).filter(|s| !s.is_empty()) {
            labels.insert(
                HERDR_SPACE_LABEL.to_string(),
                Value::String(strip_machine_prefix(space_id).to_string()),
            );
            labels.insert(
                MID_HERDR_ENROLLED_LABEL.to_string(),
                Value::String("true".to_string()),
            );
        }

        let mut params = serde_json::Map::new();
        params.insert("name".to_string(), Value::String(safe_name));
        params.insert("argv".to_string(), json!(argv));
        params.insert(
            "cwd".to_string(),
            Value::String(cmd.cwd.to_string_lossy().to_string()),
        );
        params.insert("env".to_string(), json!(env));
        params.insert("labels".to_string(), Value::Object(labels));
        params.insert("keep".to_string(), Value::Bool(true));
        params.insert("no_parent".to_string(), Value::Bool(true));
        params.insert("outlive_parent".to_string(), Value::Bool(true));
        params.insert("no_notify".to_string(), Value::Bool(true));
        params.insert("wait".to_string(), Value::Bool(false));
        if let Some(machine) = target_machine.map(str::trim).filter(|m| !m.is_empty()) {
            params.insert("on".to_string(), Value::String(machine.to_string()));
        }
        Value::Object(params)
    }

    fn resolve_self_terminal_id(&self) -> Option<String> {
        if !self.config.env_overrides.is_empty() {
            return None;
        }
        let requested_session = self
            .config
            .session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let inherited_session = std::env::var("HC_SESSION").ok();
        let inherited_session = inherited_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if requested_session.is_some() && requested_session != inherited_session {
            return None;
        }
        std::env::var("HC_TERMINAL_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn resolve_target_space_id(
        &self,
        conn: &mut HerdrRpcClient,
        target_machine: Option<&str>,
        preferred_paths: &[&str],
    ) -> String {
        let mut doc_params = serde_json::Map::new();
        doc_params.insert("name".to_string(), Value::String("herdr-app".to_string()));
        if let Some(machine) = target_machine.map(str::trim).filter(|m| !m.is_empty()) {
            doc_params.insert("on".to_string(), Value::String(machine.to_string()));
        }
        let doc_val = conn
            .call("doc.get", Value::Object(doc_params))
            .ok()
            .and_then(|res| res.get("value").cloned());
        let terminals: Vec<Value> = conn
            .call("terminal.list", json!({ "all": false }))
            .ok()
            .and_then(|res| res.get("terminals").and_then(|t| t.as_array()).cloned())
            .unwrap_or_default();
        let self_tid = self.resolve_self_terminal_id();
        resolve_herdr_space_id_from_snapshot(
            doc_val.as_ref(),
            &terminals,
            target_machine,
            preferred_paths,
            self_tid.as_deref(),
        )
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
        let mut conn = HerdrRpcClient::connect(&self.config)?;
        let cwd_str = cmd.cwd.to_string_lossy().to_string();
        let mut preferred_paths: Vec<&str> = Vec::with_capacity(2);
        if let Some(repo) = cmd
            .env
            .get("MID_REPO_PATH")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            preferred_paths.push(repo);
        }
        if !cwd_str.trim().is_empty() {
            preferred_paths.push(cwd_str.as_str());
        }
        let target_machine = self.target_machine();
        let space_id = self.resolve_target_space_id(&mut conn, target_machine, &preferred_paths);
        let params = Self::build_terminal_run_params_for_machine(
            session_name,
            card_id,
            cmd,
            Some(&space_id),
            target_machine,
        );
        let res = conn.call("terminal.run", params)?;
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

    fn session_state_for_card(
        &self,
        console_session_id: &str,
        card_id: &str,
    ) -> Result<SessionState, KanbanError> {
        match self.call_rpc(
            "terminal.get",
            json!({ "terminal": console_session_id }),
        ) {
            Ok(val) => Ok(classify_herdr_terminal_get_for_card(&val, card_id)),
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => {
                Ok(SessionState::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    fn session_states_for_cards(
        &self,
        queries: &[(&str, &str)],
    ) -> HashMap<String, Result<SessionState, KanbanError>> {
        let mut results = HashMap::with_capacity(queries.len());
        if queries.is_empty() {
            return results;
        }
        let mut conn = match HerdrRpcClient::connect(&self.config) {
            Ok(c) => c,
            Err(e) => {
                let err_msg = e.to_string();
                for (card_id, _) in queries {
                    results.insert(
                        (*card_id).to_string(),
                        Err(KanbanError::Harness(err_msg.clone())),
                    );
                }
                return results;
            }
        };
        for (card_id, sid) in queries {
            let state = match conn.call("terminal.get", json!({ "terminal": sid })) {
                Ok(val) => Ok(classify_herdr_terminal_get_for_card(&val, card_id)),
                Err(KanbanError::Harness(msg)) if msg.contains("not_found") => {
                    Ok(SessionState::NotFound)
                }
                Err(e) => Err(e),
            };
            results.insert((*card_id).to_string(), state);
        }
        results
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

    fn ensure_visible_in_herdr_app(
        &self,
        console_session_id: &str,
        preferred_paths: &[&Path],
    ) -> Result<bool, KanbanError> {
        let mut conn = HerdrRpcClient::connect(&self.config)?;
        let term = match conn.call(
            "terminal.get",
            json!({ "terminal": console_session_id }),
        ) {
            Ok(val) => val,
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => return Ok(false),
            Err(e) => return Err(e),
        };
        if term.get("state").and_then(|v| v.as_str()) != Some("live") {
            return Ok(false);
        }
        let labels = term.get("labels").and_then(|v| v.as_object());
        let has_space = labels
            .and_then(|m| m.get(HERDR_SPACE_LABEL))
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        let already_enrolled = labels
            .and_then(|m| m.get(MID_HERDR_ENROLLED_LABEL))
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("true"));
        if has_space || already_enrolled {
            return Ok(false);
        }

        let target_machine = console_session_id
            .split_once('/')
            .map(|(m, _)| m)
            .filter(|m| !m.is_empty());
        let mut owned_paths: Vec<String> = preferred_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .filter(|s| !s.trim().is_empty())
            .collect();
        if let Some(fg_cwd) = term
            .get("foreground")
            .and_then(|f| f.get("cwd"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            owned_paths.push(fg_cwd.to_string());
        } else if let Some(cwd) = term
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            owned_paths.push(cwd.to_string());
        }
        let path_refs: Vec<&str> = owned_paths.iter().map(String::as_str).collect();
        let space_id = self.resolve_target_space_id(&mut conn, target_machine, &path_refs);

        conn.call(
            "terminal.label",
            json!({
                "terminal": console_session_id,
                "labels": {
                    HERDR_SPACE_LABEL: strip_machine_prefix(&space_id),
                    MID_HERDR_ENROLLED_LABEL: "true",
                }
            }),
        )?;
        let _ = conn.call(
            "terminal.keep",
            json!({
                "terminal": console_session_id,
                "keep": true,
            }),
        );
        Ok(true)
    }

    fn read_output(
        &self,
        console_session_id: &str,
        lines: usize,
    ) -> Result<Option<String>, KanbanError> {
        match self.call_rpc(
            "terminal.read",
            json!({
                "terminal": console_session_id,
                "lines": lines.max(1),
            }),
        ) {
            Ok(val) => Ok(val
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::to_string)),
            Err(KanbanError::Harness(msg)) if msg.contains("not_found") => Ok(None),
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
        if let Some(rec) = map.get_mut(console_session_id) {
            return match rec {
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
            };
        }
        drop(map);
        Ok(probe_external_direct_session(console_session_id, None))
    }

    fn session_state_for_card(
        &self,
        console_session_id: &str,
        card_id: &str,
    ) -> Result<SessionState, KanbanError> {
        let mut map = self
            .children
            .lock()
            .map_err(|_| KanbanError::Other("direct launcher mutex poisoned".into()))?;
        if let Some(rec) = map.get_mut(console_session_id) {
            return match rec {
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
            };
        }
        drop(map);
        Ok(probe_external_direct_session(
            console_session_id,
            Some(card_id),
        ))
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
            return Ok(());
        }
        drop(map);
        // Best-effort termination of an external factory direct process across restarts.
        let _ = terminate_external_direct_session(console_session_id, None);
        Ok(())
    }

    fn terminate_for_card(
        &self,
        console_session_id: &str,
        card_id: &str,
        _require_card_label: bool,
    ) -> Result<bool, KanbanError> {
        let mut map = self
            .children
            .lock()
            .map_err(|_| KanbanError::Other("direct launcher mutex poisoned".into()))?;
        if let Some(rec) = map.get_mut(console_session_id) {
            if let DirectChildRecord::Running(child) = rec {
                let _ = child.kill();
                let status = child.wait().ok().and_then(|s| s.code());
                *rec = DirectChildRecord::Exited(status);
            }
            return Ok(true);
        }
        drop(map);
        Ok(terminate_external_direct_session(
            console_session_id,
            Some(card_id),
        ))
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
        // Remote machine boards MUST execute exclusively on their target machine via herdr-core;
        // never silently fall back to local direct execution on the wrong host.
        if let Some(remote) = self.herdr.target_machine() {
            return self.herdr.launch(session_name, card_id, cmd, log_path).map_err(|e| {
                KanbanError::Harness(format!(
                    "failed to launch card {card_id} on remote machine '{remote}' via herdr-core (refusing local fallback): {e}"
                ))
            });
        }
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

    fn session_state_for_card(
        &self,
        console_session_id: &str,
        card_id: &str,
    ) -> Result<SessionState, KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct.session_state_for_card(console_session_id, card_id)
        } else {
            self.herdr.session_state_for_card(console_session_id, card_id)
        }
    }

    fn session_states_for_cards(
        &self,
        queries: &[(&str, &str)],
    ) -> HashMap<String, Result<SessionState, KanbanError>> {
        let mut direct_q = Vec::new();
        let mut herdr_q = Vec::new();
        for &(card_id, sid) in queries {
            if sid.starts_with("direct:") {
                direct_q.push((card_id, sid));
            } else {
                herdr_q.push((card_id, sid));
            }
        }
        let mut out = HashMap::with_capacity(queries.len());
        if !direct_q.is_empty() {
            out.extend(self.direct.session_states_for_cards(&direct_q));
        }
        if !herdr_q.is_empty() {
            out.extend(self.herdr.session_states_for_cards(&herdr_q));
        }
        out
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

    fn ensure_visible_in_herdr_app(
        &self,
        console_session_id: &str,
        preferred_paths: &[&Path],
    ) -> Result<bool, KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct
                .ensure_visible_in_herdr_app(console_session_id, preferred_paths)
        } else {
            self.herdr
                .ensure_visible_in_herdr_app(console_session_id, preferred_paths)
        }
    }

    fn read_output(
        &self,
        console_session_id: &str,
        lines: usize,
    ) -> Result<Option<String>, KanbanError> {
        if console_session_id.starts_with("direct:") {
            self.direct.read_output(console_session_id, lines)
        } else {
            self.herdr.read_output(console_session_id, lines)
        }
    }
}

/// Outcome of human approval (`IN_REVIEW -> DONE`) including merge, session closure, and
/// automatic conflict-resolution handoff status when merging encounters git conflicts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApproveOutcome {
    pub card: Card,
    pub merge: Option<MergeResult>,
    pub closed_session_id: Option<String>,
    pub session_close_error: Option<String>,
    /// Populated when `approve` hit a git merge conflict and automatically resumed the card's
    /// agent to merge `base_branch` into the card branch and resolve conflicts (with the human's
    /// approval queued to auto-merge to `DONE` once resolved and verified).
    #[serde(default)]
    pub conflict_resolution: Option<DispatchOutcome>,
    /// Conflicting file paths reported when conflict resolution was automatically triggered.
    #[serde(default)]
    pub conflict_files: Vec<String>,
}

impl ApproveOutcome {
    /// Returns `true` when approval hit a merge conflict and handed the card back to the agent
    /// for conflict resolution with automatic merge completion queued.
    pub fn is_resolving_conflicts(&self) -> bool {
        self.conflict_resolution.is_some()
    }
}

/// Outcome of permanently deleting a `TODO` or `IN_PROGRESS` card, including stopped agent
/// sessions and cleaned-up git worktree, branch, prompt, and log artifacts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeleteOutcome {
    pub card: Card,
    pub closed_session_ids: Vec<String>,
    pub session_close_errors: Vec<String>,
    pub worktree_removed: bool,
    pub worktree_cleanup_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_delete_error: Option<String>,
    pub removed_files: Vec<PathBuf>,
}

impl DeleteOutcome {
    /// Returns `true` if any post-delete cleanup step reported a non-fatal warning.
    pub fn has_warnings(&self) -> bool {
        !self.session_close_errors.is_empty()
            || self.worktree_cleanup_error.is_some()
            || self.branch_delete_error.is_some()
    }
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

/// Outcome of `FactoryDispatcher::submit_review`, including whether the optional automated
/// pre-human reviewer / QA / breaker stage was dispatched or whether a previously approved card
/// automatically completed merging to `DONE` after resolving conflicts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmitReviewOutcome {
    pub card: Card,
    pub pre_review_dispatched: bool,
    pub reviewer_session: Option<LaunchedSession>,
    /// True when the card was automatically approved to `DONE` (via board-level `auto_approve`
    /// or a queued `pending_approval_actor` after conflict resolution).
    #[serde(default)]
    pub auto_approved: bool,
    /// Populated when a card with a queued human approval (`pending_approval_actor`) or board-level
    /// `auto_approve` passed verification and automatically merged to `DONE`.
    #[serde(default)]
    pub auto_merged: Option<MergeResult>,
    /// Non-fatal explanation if queued/board auto-merge could not complete and the card was left in
    /// `IN_REVIEW` with `needs_human_attention = true`.
    #[serde(default)]
    pub auto_merge_deferred_reason: Option<String>,
}

/// Outcome of launching the automated pre-human reviewer / QA / breaker agent on a card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreReviewDispatchOutcome {
    pub card: Card,
    pub role: String,
    pub harness: String,
    pub prompt_file: PathBuf,
    pub session: LaunchedSession,
}

/// Outcome of launching the board Planner / Epic Decomposer agent stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannerDispatchOutcome {
    pub mode: String,
    pub harness: String,
    pub workdir: PathBuf,
    pub prompt_file: PathBuf,
    pub plan_file: PathBuf,
    pub session: LaunchedSession,
    pub run_state: PlannerRunState,
}

/// Outcome of an automated pre-human reviewer rejecting work and bouncing findings back
/// to the primary coding agent (or escalating to human review after `max_rounds`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreReviewBounceOutcome {
    pub card: Card,
    pub escalated_to_human: bool,
    pub bounced_dispatch: Option<DispatchOutcome>,
}

/// Summary of a single stateless active-session reconciliation pass across `IN_PROGRESS` cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileOutcome {
    /// Cards whose active lease was renewed on schedule.
    pub heartbeated: Vec<String>,
    /// Cards whose lease had already expired (e.g. UI down > `lease_secs` or CLI dispatch
    /// without `--wait`) but whose session was still live and had its lease recovered.
    pub leases_recovered: Vec<String>,
    /// Cards newly marked blocked from live session telemetry (`Blocked` or post-turn `Idle`).
    pub blocked: Vec<String>,
    /// Cards where a one-shot status check-in was sent because the agent stopped working while `IN_PROGRESS`.
    #[serde(default)]
    pub status_checked: Vec<String>,
    /// Cards auto-unblocked after their live session resumed `Running`.
    pub unblocked: Vec<String>,
    /// Cards recorded as failed because their session exited or vanished while still `IN_PROGRESS`.
    pub failed: Vec<String>,
    /// Cards paused with `needs_human_attention` (zero auto-retry) because a wall-clock or budget guardrail tripped.
    #[serde(default)]
    pub guardrail_tripped: Vec<String>,
    /// Cards whose token/cost usage was updated from harness transcripts, session JSONL, or CLI output.
    #[serde(default)]
    pub usage_synced: Vec<String>,
    /// Cards automatically approved and merged to `DONE` (via board `auto_approve` or queued pending approval).
    #[serde(default)]
    pub auto_approved: Vec<String>,
    /// Cards where auto-approval encountered merge conflicts and dispatched the agent to resolve them.
    #[serde(default)]
    pub auto_approve_conflicts: Vec<String>,
    /// Cards where auto-approval failed and flagged `needs_human_attention`.
    #[serde(default)]
    pub auto_approve_failed: Vec<String>,
}

impl ReconcileOutcome {
    pub fn is_empty(&self) -> bool {
        self.heartbeated.is_empty()
            && self.leases_recovered.is_empty()
            && self.blocked.is_empty()
            && self.status_checked.is_empty()
            && self.unblocked.is_empty()
            && self.failed.is_empty()
            && self.guardrail_tripped.is_empty()
            && self.usage_synced.is_empty()
            && self.auto_approved.is_empty()
            && self.auto_approve_conflicts.is_empty()
            && self.auto_approve_failed.is_empty()
    }
}

/// Evaluate wall-clock and optional token/cost guardrails for a live `IN_PROGRESS` card.
///
/// Key invariants:
/// - `max_runtime_secs` ONLY evaluates while `state == TelemetryState::Running` (idle/blocked time
///   never trips the active runtime cap).
/// - `max_idle_secs` ONLY evaluates while `state` is `Idle` or `Blocked` (and is `None` by default,
///   protecting intentionally idle agents).
/// - Optional future-ready `max_tokens` and `max_cost_usd` evaluate whenever reported usage reaches cap.
pub fn evaluate_guardrails(
    card: &Card,
    board_policy: &GuardrailPolicy,
    state: TelemetryState,
) -> Option<GuardrailTrip> {
    let effective = board_policy.resolve_for_overrides(&card.guardrails);

    if state == TelemetryState::Running
        && let Some(limit) = effective.max_runtime_secs
        && card.telemetry.run_active_secs >= limit
    {
        let obs = format_guardrail_duration(card.telemetry.run_active_secs);
        let lim = format_guardrail_duration(limit);
        return Some(GuardrailTrip {
            kind: GuardrailKind::MaxRuntime,
            limit: lim.clone(),
            observed: obs.clone(),
            reason: format!(
                "Active runtime {obs} reached guardrail cap {lim} (session terminated, paused for human attention with no auto-retry)"
            ),
        });
    }

    if matches!(state, TelemetryState::Idle | TelemetryState::Blocked)
        && let Some(limit) = effective.max_idle_secs
        && card.telemetry.run_idle_secs >= limit
    {
        let obs = format_guardrail_duration(card.telemetry.run_idle_secs);
        let lim = format_guardrail_duration(limit);
        return Some(GuardrailTrip {
            kind: GuardrailKind::MaxIdle,
            limit: lim.clone(),
            observed: obs.clone(),
            reason: format!(
                "Idle/blocked wait {obs} reached guardrail cap {lim} (session terminated, paused for human attention with no auto-retry)"
            ),
        });
    }

    if let Some(limit) = effective.max_tokens
        && let Some(total) = card.telemetry.total_tokens()
        && total >= limit
    {
        let obs = format!("{total} tokens");
        let lim = format!("{limit} tokens");
        return Some(GuardrailTrip {
            kind: GuardrailKind::MaxTokens,
            limit: lim.clone(),
            observed: obs.clone(),
            reason: format!(
                "Token usage {obs} reached budget cap {lim} (session terminated, paused for human attention with no auto-retry)"
            ),
        });
    }

    if let Some(limit) = effective.max_cost_usd
        && let Some(cost) = card.telemetry.cost_usd
        && cost >= limit
    {
        let obs = format!("${cost:.4}");
        let lim = format!("${limit:.4}");
        return Some(GuardrailTrip {
            kind: GuardrailKind::MaxCost,
            limit: lim.clone(),
            observed: obs.clone(),
            reason: format!(
                "Estimated cost {obs} reached budget cap {lim} (session terminated, paused for human attention with no auto-retry)"
            ),
        });
    }

    None
}

fn enforce_guardrail_trip(
    service: &BoardService,
    launcher: &Arc<dyn SessionLauncher>,
    card_id: &str,
    console_session_id: &str,
    trip: &GuardrailTrip,
    now: i64,
) -> Result<bool, KanbanError> {
    let sys = ActorKind::system("guardrail");
    match service.trip_guardrail_at(card_id, &sys, trip, now) {
        Ok(_) => {}
        Err(KanbanError::InvalidTransition { .. } | KanbanError::NotFound(_)) => return Ok(false),
        Err(e) => return Err(e),
    }

    match launcher.terminate_for_card(console_session_id, card_id, true) {
        Ok(_) => {
            let reason = format!("guardrail_tripped:{}", trip.kind.as_str());
            let _ = service.clear_herdr_session_id(card_id, console_session_id, &reason, &sys);
        }
        Err(e) => {
            tracing::warn!(
                "guardrail failed closing session '{}' for card {}: {}",
                console_session_id,
                card_id,
                e
            );
            let _ = service.append_event(
                card_id,
                &sys,
                "session_close_failed",
                &json!({
                    "herdr_session_id": console_session_id,
                    "reason": format!("guardrail_tripped:{}", trip.kind.as_str()),
                    "error": e.to_string(),
                }),
            );
        }
    }

    Ok(true)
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

#[derive(Debug, Clone, Copy)]
struct StatusCheckRecord {
    asked_at_turn: u64,
    asked_at: Instant,
}

/// Coordinates atomic claiming, worktree preparation, prompt generation, harness dispatch,
/// context-preserving rejection/resume, zero-token session liveness, and crash reconciliation.
pub struct FactoryDispatcher {
    service: Arc<BoardService>,
    launcher: Arc<dyn SessionLauncher>,
    usage_collector: Arc<UsageCollector>,
    idle_since: Mutex<HashMap<String, Instant>>,
    auto_blocked: Mutex<HashSet<String>>,
    status_checks: Mutex<HashMap<String, StatusCheckRecord>>,
}

impl FactoryDispatcher {
    pub fn new(service: Arc<BoardService>, launcher: Arc<dyn SessionLauncher>) -> Self {
        Self::with_usage_collector(service, launcher, Arc::new(UsageCollector::default()))
    }

    /// Construct a dispatcher with a custom `UsageCollector` (useful for isolated tests or
    /// non-standard transcript/session directories).
    pub fn with_usage_collector(
        service: Arc<BoardService>,
        launcher: Arc<dyn SessionLauncher>,
        usage_collector: Arc<UsageCollector>,
    ) -> Self {
        Self {
            service,
            launcher,
            usage_collector,
            idle_since: Mutex::new(HashMap::new()),
            auto_blocked: Mutex::new(HashSet::new()),
            status_checks: Mutex::new(HashMap::new()),
        }
    }

    pub fn usage_collector(&self) -> &Arc<UsageCollector> {
        &self.usage_collector
    }

    /// Parse and idempotently persist token & USD cost usage for a single card from its harness
    /// transcript (`agy`), session JSONL (`claude`), or rollout/log/terminal output (`codex`).
    pub fn sync_card_usage(&self, card_id: &str) -> Result<(Card, bool), KanbanError> {
        let card = self.service.get_card(card_id)?;
        let sid = card.herdr_session_id.clone();
        Ok(sync_card_usage_with_collector(
            &self.service,
            &self.launcher,
            &self.usage_collector,
            card,
            sid.as_deref(),
            None,
            true,
            now_epoch_secs(),
        ))
    }

    /// Clear the automatic status-check suppression state for `card_id` (e.g. after a human
    /// explicitly unblocks or resumes a card so a future unexpected stop can check once again).
    pub fn reset_status_check(&self, card_id: &str) {
        if let Ok(mut checks) = self.status_checks.lock() {
            checks.remove(card_id);
        }
        if let Ok(mut idle) = self.idle_since.lock() {
            idle.remove(card_id);
        }
    }

    /// Send a one-shot status check-in prompt to a live `IN_PROGRESS` card's interactive session
    /// (for example, when an operator clicks `[ASK STATUS]` or runs `mid-factory board ask-status`).
    /// Returns `Ok(true)` if delivered, or `Ok(false)` if no live interactive session is attached.
    pub fn ask_status(&self, card_id: &str, actor: &ActorKind) -> Result<bool, KanbanError> {
        let card = self.service.get_card(card_id)?;
        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "ask-status only applies to IN_PROGRESS cards".into(),
            });
        }
        let Some(sid) = card
            .herdr_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        let owner = card
            .lease_owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("factory-worker");
        let prompt = render_status_check_prompt(&card, &self.service.config().state_dir, owner);
        let sent = self.launcher.send_followup(sid, &prompt)?;
        if sent {
            let _ = self.service.append_event(
                &card.id,
                actor,
                "status_check_sent",
                &json!({
                    "auto": false,
                    "herdr_session_id": sid,
                }),
            );
        }
        Ok(sent)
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
        self.resume_primary_agent_with_feedback(
            &card,
            review_note,
            owner,
            "HUMAN REVIEW REJECTED",
            "reject_and_resume",
        )
    }

    /// Submit an `IN_PROGRESS` card for review through the full automated pipeline:
    /// 1. Runs the verification gate (clean-worktree + merge-conflict check + configured build/test/lint commands).
    ///    On failure, returns `KanbanError::VerificationFailed` with full stderr so failing
    ///    work bounces back to the agent before a human ever sees it.
    /// 2. If the card has a queued human approval (`pending_approval_actor` set from an earlier
    ///    `approve` that encountered merge conflicts), automatically completes the merge to `DONE`.
    /// 3. Otherwise, if the optional pre-human reviewer stage is enabled, launches the QA/breaker agent.
    /// 4. Otherwise moves the card directly to `IN_REVIEW` (`READY_FOR_HUMAN`).
    pub fn submit_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        summary: &str,
        diff_ref: Option<&str>,
    ) -> Result<SubmitReviewOutcome, KanbanError> {
        let card = self.service.submit_review(card_id, actor, summary, diff_ref)?;
        let sid = card.herdr_session_id.clone();
        let (card, _) = sync_card_usage_with_collector(
            &self.service,
            &self.launcher,
            &self.usage_collector,
            card,
            sid.as_deref(),
            None,
            true,
            now_epoch_secs(),
        );
        if card.status == CardStatus::InReview && card.has_pending_approval() {
            return self.complete_pending_approval(&card, actor, false);
        }
        if card.status == CardStatus::InReview
            && !card.needs_human_attention
            && !card.is_epic
            && self.service.auto_approve().unwrap_or(false)
            && let Some(human_actor) = self.service.auto_approve_actor().ok().flatten()
        {
            return self.complete_board_auto_approval(&card, &human_actor, actor, false);
        }
        if card.review_stage == ReviewStage::PendingAutoReview {
            let pre = self.dispatch_pre_review(&card.id)?;
            return Ok(SubmitReviewOutcome {
                card: pre.card,
                pre_review_dispatched: true,
                reviewer_session: Some(pre.session),
                auto_approved: false,
                auto_merged: None,
                auto_merge_deferred_reason: None,
            });
        }
        Ok(SubmitReviewOutcome {
            card,
            pre_review_dispatched: false,
            reviewer_session: None,
            auto_approved: false,
            auto_merged: None,
            auto_merge_deferred_reason: None,
        })
    }

    /// **Mandatory human-only** 1-click conflict resolution (`IN_REVIEW -> IN_PROGRESS`,
    /// without queuing auto-merge): sends the card back to its agent (resuming the live console
    /// session when available) with exact instructions to run `git merge <base_branch>`, resolve
    /// conflicts, re-verify, commit, and re-submit to `IN_REVIEW`.
    pub fn resolve_conflicts(
        &self,
        card_id: &str,
        actor: &ActorKind,
        owner: &str,
    ) -> Result<DispatchOutcome, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "resolve_conflicts (IN_REVIEW -> IN_PROGRESS)".to_string(),
            });
        }

        let card = self.service.get_card(card_id)?;
        if card.status != CardStatus::InReview {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "only IN_REVIEW cards can be sent to resolve merge conflicts".into(),
            });
        }

        let branch = card
            .branch_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                KanbanError::Validation(format!(
                    "card {} has no dedicated git branch to merge with '{}'",
                    card.id, card.base_branch
                ))
            })?
            .to_string();
        let base = {
            let b = card.base_branch.trim();
            if b.is_empty() { "main" } else { b }.to_string()
        };

        let preview = self.service.review_preview(&card.id, None)?;
        let (files, detail) = match preview.merge_readiness {
            MergeReadiness::Conflict { files, detail } => (files, detail),
            MergeReadiness::CleanMerge if preview.behind_count > 0 => (
                Vec::new(),
                format!(
                    "Branch '{branch}' is {} commit(s) behind '{base}'",
                    preview.behind_count
                ),
            ),
            MergeReadiness::AlreadyMerged => {
                return Err(KanbanError::Validation(format!(
                    "branch '{branch}' is already merged into '{base}'"
                )));
            }
            MergeReadiness::CleanMerge | MergeReadiness::FastForward => {
                return Err(KanbanError::Validation(format!(
                    "branch '{branch}' is already up to date with '{base}' (no merge conflicts)"
                )));
            }
            MergeReadiness::DirtyWorktree { files } => (
                files,
                format!("Worktree has uncommitted changes before merging '{base}'"),
            ),
            MergeReadiness::Unknown { reason } => (Vec::new(), reason),
        };

        self.trigger_conflict_resolution(
            &card.id,
            actor,
            false,
            None,
            &branch,
            &base,
            &files,
            &detail,
            owner,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn trigger_conflict_resolution(
        &self,
        card_id: &str,
        actor: &ActorKind,
        auto_merge: bool,
        approval_note: Option<&str>,
        branch_name: &str,
        base_branch: &str,
        conflicting_files: &[String],
        conflict_detail: &str,
        fallback_owner: &str,
    ) -> Result<DispatchOutcome, KanbanError> {
        let effective_owner = {
            let o = fallback_owner.trim();
            if o.is_empty() { "factory-worker" } else { o }
        };
        let updated = self.service.start_conflict_resolution(
            card_id,
            actor,
            auto_merge,
            approval_note,
            conflicting_files,
            conflict_detail,
            Some(effective_owner),
        )?;

        let feedback = format_conflict_resolution_feedback(
            &updated,
            branch_name,
            base_branch,
            conflicting_files,
            conflict_detail,
            auto_merge,
            effective_owner,
            &self.service.config().state_dir,
        );
        let heading = if auto_merge {
            "MERGE CONFLICT RESOLUTION REQUIRED (AUTO-MERGE QUEUED)"
        } else {
            "MERGE CONFLICT RESOLUTION REQUIRED"
        };

        self.resume_primary_agent_with_feedback(
            &updated,
            &feedback,
            effective_owner,
            heading,
            "resolve_conflicts",
        )
    }

    fn complete_pending_approval(
        &self,
        card: &Card,
        trigger_actor: &ActorKind,
        dispatch_agent_on_reconflict: bool,
    ) -> Result<SubmitReviewOutcome, KanbanError> {
        let sys = ActorKind::system("dispatcher");
        let Some(raw_actor) = card
            .pending_approval_actor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(SubmitReviewOutcome {
                card: card.clone(),
                pre_review_dispatched: false,
                reviewer_session: None,
                auto_approved: false,
                auto_merged: None,
                auto_merge_deferred_reason: None,
            });
        };

        let human_actor = match ActorKind::parse_actor(raw_actor) {
            Ok(a) if a.is_human() => a,
            _ => {
                let reason = format!(
                    "Invalid pending_approval_actor '{raw_actor}'; cleared auto-merge and escalated to human review"
                );
                let flagged = self
                    .service
                    .clear_pending_approval_and_flag_attention(&card.id, &sys, &reason)?;
                return Ok(SubmitReviewOutcome {
                    card: flagged,
                    pre_review_dispatched: false,
                    reviewer_session: None,
                    auto_approved: false,
                    auto_merged: None,
                    auto_merge_deferred_reason: Some(reason),
                });
            }
        };

        self.complete_approval_with_actor(
            card,
            &human_actor,
            card.pending_approval_note.as_deref(),
            trigger_actor,
            dispatch_agent_on_reconflict,
            false,
        )
    }

    fn complete_board_auto_approval(
        &self,
        card: &Card,
        human_actor: &ActorKind,
        trigger_actor: &ActorKind,
        dispatch_agent_on_reconflict: bool,
    ) -> Result<SubmitReviewOutcome, KanbanError> {
        self.complete_approval_with_actor(
            card,
            human_actor,
            Some("Auto-approved"),
            trigger_actor,
            dispatch_agent_on_reconflict,
            true,
        )
    }

    fn complete_approval_with_actor(
        &self,
        card: &Card,
        human_actor: &ActorKind,
        note: Option<&str>,
        trigger_actor: &ActorKind,
        dispatch_agent_on_reconflict: bool,
        is_board_auto_approve: bool,
    ) -> Result<SubmitReviewOutcome, KanbanError> {
        let sys = ActorKind::system("dispatcher");

        match self.service.approve_with_merge_outcome(
            &card.id,
            human_actor,
            note,
        ) {
            Ok((done_card, merge)) => {
                let event_type = if is_board_auto_approve {
                    "auto_approved"
                } else {
                    "auto_merge_completed"
                };
                let _ = self.service.append_event(
                    &done_card.id,
                    human_actor,
                    event_type,
                    &json!({
                        "approved_by": human_actor.as_db_string(),
                        "triggered_by": trigger_actor.as_db_string(),
                        "auto_approve_toggle": is_board_auto_approve,
                        "conflict_resolution_rounds": card.conflict_resolution_rounds,
                        "branch_name": merge.as_ref().map(|m| m.branch_name.as_str()),
                        "base_branch": merge.as_ref().map(|m| m.base_branch.as_str()),
                        "target_commit": merge.as_ref().map(|m| m.target_commit.as_str()),
                    }),
                );

                // Close the card's console session unless this process is running inside that
                // very terminal (e.g. the agent invoking `mid-factory board review` directly);
                // in that case `reconcile_done_sessions` reaps it after `mid-factory` exits.
                let final_card = if let Some(sid) = done_card
                    .herdr_session_id
                    .clone()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    if is_current_process_inside_session(&sid) {
                        done_card
                    } else {
                        match self.launcher.terminate_for_card(&sid, &done_card.id, false) {
                            Ok(true) => self
                                .service
                                .clear_herdr_session_id(
                                    &done_card.id,
                                    &sid,
                                    if is_board_auto_approve {
                                        "auto_approved_done"
                                    } else {
                                        "auto_merged_done"
                                    },
                                    &sys,
                                )
                                .unwrap_or(done_card),
                            Ok(false) => self
                                .service
                                .clear_herdr_session_id(
                                    &done_card.id,
                                    &sid,
                                    "session_reassigned_skipped",
                                    &sys,
                                )
                                .unwrap_or(done_card),
                            Err(e) => {
                                let _ = self.service.append_event(
                                    &done_card.id,
                                    &sys,
                                    "session_close_failed",
                                    &json!({
                                        "herdr_session_id": sid,
                                        "reason": if is_board_auto_approve {
                                            "auto_approved_done"
                                        } else {
                                            "auto_merged_done"
                                        },
                                        "error": e.to_string(),
                                    }),
                                );
                                done_card
                            }
                        }
                    }
                } else {
                    done_card
                };

                Ok(SubmitReviewOutcome {
                    card: final_card,
                    pre_review_dispatched: false,
                    reviewer_session: None,
                    auto_approved: true,
                    auto_merged: merge,
                    auto_merge_deferred_reason: None,
                })
            }
            Err(KanbanError::InvalidTransition {
                from: CardStatus::Done,
                ..
            }) => {
                // Another process already merged and approved this card concurrently.
                let latest = self.service.get_card(&card.id).unwrap_or_else(|_| card.clone());
                Ok(SubmitReviewOutcome {
                    card: latest,
                    pre_review_dispatched: false,
                    reviewer_session: None,
                    auto_approved: false,
                    auto_merged: None,
                    auto_merge_deferred_reason: None,
                })
            }
            Err(KanbanError::MergeConflict {
                branch_name,
                base_branch,
                files,
                detail,
            }) => {
                if card.conflict_resolution_rounds < MAX_CONFLICT_RESOLUTION_ROUNDS {
                    let owner = if trigger_actor.name().trim().is_empty() {
                        "factory-worker"
                    } else {
                        trigger_actor.name()
                    };
                    if dispatch_agent_on_reconflict {
                        let _ = self.trigger_conflict_resolution(
                            &card.id,
                            human_actor,
                            true,
                            note,
                            &branch_name,
                            &base_branch,
                            &files,
                            &detail,
                            owner,
                        )?;
                        let refreshed = self.service.get_card(&card.id)?;
                        return Ok(SubmitReviewOutcome {
                            card: refreshed,
                            pre_review_dispatched: false,
                            reviewer_session: None,
                            auto_approved: false,
                            auto_merged: None,
                            auto_merge_deferred_reason: Some(format!(
                                "New merge conflict against '{base_branch}' after another merge; re-dispatched agent"
                            )),
                        });
                    }

                    let _ = self.service.start_conflict_resolution(
                        &card.id,
                        human_actor,
                        true,
                        note,
                        &files,
                        &detail,
                        Some(owner),
                    )?;
                    let file_list = if files.is_empty() {
                        format!("  ({detail})")
                    } else {
                        files
                            .iter()
                            .map(|f| format!("  - {f}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    let report = VerificationReport {
                        passed: false,
                        workdir: card.effective_workdir().to_string(),
                        head_commit: None,
                        checked_at: now_epoch_secs(),
                        steps: vec![VerificationStepResult {
                            name: "auto-merge".to_string(),
                            command: format!("git merge --no-edit {branch_name}"),
                            passed: false,
                            exit_code: Some(1),
                            timed_out: false,
                            duration_ms: 0,
                            stdout: files.join("\n"),
                            stderr: format!(
                                "'{base_branch}' advanced concurrently and now conflicts with '{branch_name}':\n{file_list}\n\
                                 Run `git merge {base_branch}` in your worktree, resolve conflicts, re-verify, commit, and re-run `mid-factory board review`."
                            ),
                        }],
                        protected_paths_touched: Vec::new(),
                    };
                    return Err(KanbanError::VerificationFailed {
                        card_id: card.id.clone(),
                        summary: format!(
                            "Auto-merge hit new conflict with '{base_branch}' (round {}/{})",
                            card.conflict_resolution_rounds + 1,
                            MAX_CONFLICT_RESOLUTION_ROUNDS
                        ),
                        report: Box::new(report),
                    });
                }

                let reason = format!(
                    "Auto-merge hit repeated merge conflicts against '{base_branch}' ({}/{} rounds): {}",
                    card.conflict_resolution_rounds,
                    MAX_CONFLICT_RESOLUTION_ROUNDS,
                    if files.is_empty() {
                        detail
                    } else {
                        files.join(", ")
                    }
                );
                let flagged = self
                    .service
                    .clear_pending_approval_and_flag_attention(&card.id, &sys, &reason)?;
                Ok(SubmitReviewOutcome {
                    card: flagged,
                    pre_review_dispatched: false,
                    reviewer_session: None,
                    auto_approved: false,
                    auto_merged: None,
                    auto_merge_deferred_reason: Some(reason),
                })
            }
            Err(other) => {
                // Guard against races where another process already merged & approved the card.
                if let Ok(latest) = self.service.get_card(&card.id)
                    && latest.status == CardStatus::Done
                {
                    return Ok(SubmitReviewOutcome {
                        card: latest,
                        pre_review_dispatched: false,
                        reviewer_session: None,
                        auto_approved: false,
                        auto_merged: None,
                        auto_merge_deferred_reason: None,
                    });
                }
                let reason = if is_board_auto_approve {
                    format!("Auto-approve merge could not complete: {other}")
                } else {
                    format!("Auto-merge could not complete after conflict resolution: {other}")
                };
                let flagged = self
                    .service
                    .clear_pending_approval_and_flag_attention(&card.id, &sys, &reason)?;
                Ok(SubmitReviewOutcome {
                    card: flagged,
                    pre_review_dispatched: false,
                    reviewer_session: None,
                    auto_approved: false,
                    auto_merged: None,
                    auto_merge_deferred_reason: Some(reason),
                })
            }
        }
    }

    /// Dispatch the automated second-pass reviewer / QA / breaker agent for `card_id`.
    /// Works both automatically after verification (`PendingAutoReview`) and when manually
    /// triggered by a human operator on an `IN_REVIEW` card.
    pub fn dispatch_pre_review(
        &self,
        card_id: &str,
    ) -> Result<PreReviewDispatchOutcome, KanbanError> {
        let card = self.service.get_card(card_id)?;
        let sys = ActorKind::system("dispatcher");
        let workdir = PathBuf::from(card.effective_workdir());
        let vcfg = self.service.resolve_verification_config(&card)?;
        let pre_cfg = &vcfg.pre_review;

        let role = if pre_cfg.role.trim().is_empty() {
            crate::verify::DEFAULT_PRE_REVIEW_ROLE.to_string()
        } else {
            pre_cfg.role.trim().to_string()
        };
        let reviewer_harness_name = pre_cfg
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(card.harness.as_str())
            .to_string();

        let events = self.service.list_card_events(&card.id)?;
        let preview = self.service.review_preview(&card.id, None)?;
        let prompt_text = render_pre_review_prompt(
            &card,
            &workdir,
            &self.service.config().state_dir,
            pre_cfg,
            &preview,
            &events,
        );
        let round = card.pre_review_rounds + 1;
        let prompt_file =
            self.write_named_prompt_file(&format!("{}-qa-r{round}.md", card.id), &prompt_text)?;

        let harness = self.resolve_harness(&reviewer_harness_name)?;
        let mut cmd = harness.build_start_command(&card, &workdir, &prompt_file, &prompt_text)?;
        self.inject_repo_env(&card, &workdir, &mut cmd);
        cmd.env
            .insert("MID_REVIEWER_ROLE".to_string(), role.clone());
        cmd.env
            .insert("MID_REVIEW_ROUND".to_string(), round.to_string());

        let log_path = self
            .service
            .config()
            .logs_dir()
            .join(format!("{}-qa-r{round}.log", card.id));
        let session_name = make_reviewer_session_name(&card.id);

        let launched = self
            .launcher
            .launch(&session_name, &card.id, &cmd, &log_path)?;
        let fallback_owner = card
            .lease_owner
            .as_deref()
            .unwrap_or("midmngmnt-qa")
            .to_string();
        let updated = self.service.store().start_pre_review(
            &card.id,
            launched.herdr_session_id.as_deref(),
            &role,
            &reviewer_harness_name,
            Some(&fallback_owner),
            self.service.config().lease_secs,
            &sys,
            now_epoch_secs(),
        )?;

        Ok(PreReviewDispatchOutcome {
            card: updated,
            role,
            harness: reviewer_harness_name,
            prompt_file,
            session: launched,
        })
    }

    /// Launch the Board Backlog Planner / Triage agent to inspect `TODO`, `IN_PROGRESS`, and
    /// `IN_REVIEW` tickets, assign `depends_on` & `scope_hints`, prioritize `TODO`, and decompose
    /// any epics/PRDs via `mid-factory board apply-plan`.
    pub fn dispatch_planner(
        &self,
        target_card_ids: &[String],
        harness_override: Option<&str>,
    ) -> Result<PlannerDispatchOutcome, KanbanError> {
        let now = now_epoch_secs();
        self.ensure_no_live_planner_session(now)?;

        let cards = self.service.list_cards(None)?;
        let primary_repo = resolve_planner_repo(&cards, target_card_ids)?;
        let planner_cfg = self.service.planner_config()?;
        let harness_name = resolve_planner_harness(
            harness_override,
            planner_cfg.harness.as_deref(),
            &self.service.config().default_harness,
        );

        let prompts_dir = self.service.config().prompts_dir();
        std::fs::create_dir_all(&prompts_dir)?;
        let plan_file = prompts_dir.join(format!("plan-{now}.json"));
        let prompt_text = render_planner_prompt(
            &self.service.config().host_id,
            &self.service.config().state_dir,
            &primary_repo,
            &cards,
            &planner_cfg,
            target_card_ids,
            &plan_file,
        );
        let prompt_file =
            self.write_named_prompt_file(&format!("planner-{now}.md"), &prompt_text)?;

        let target_ids: Vec<String> = if !target_card_ids.is_empty() {
            target_card_ids.to_vec()
        } else {
            cards
                .iter()
                .filter(|c| c.status == CardStatus::Todo && !c.needs_human_attention)
                .map(|c| c.id.clone())
                .collect()
        };

        self.launch_planner_session(
            "backlog",
            &harness_name,
            &primary_repo,
            &prompt_file,
            &prompt_text,
            &plan_file,
            target_ids,
            now,
        )
    }

    /// Promote `card_id` to a parent Epic (if not already) and dispatch the Epic / PRD Decomposer
    /// agent to break it into a verifiable DAG of child cards with explicit `scope_hints`.
    pub fn dispatch_decompose_epic(
        &self,
        card_id: &str,
        harness_override: Option<&str>,
    ) -> Result<PlannerDispatchOutcome, KanbanError> {
        let now = now_epoch_secs();
        self.ensure_no_live_planner_session(now)?;

        let mut epic = self.service.get_card(card_id)?;
        if !epic.is_epic {
            epic = self.service.patch_card_plan(
                card_id,
                CardPlanPatch {
                    is_epic: Some(true),
                    ..CardPlanPatch::default()
                },
                &ActorKind::system("planner"),
            )?;
        }

        let cards = self.service.list_cards(None)?;
        let workdir = PathBuf::from(&epic.repo_path);
        if !workdir.exists() {
            return Err(KanbanError::Worktree(format!(
                "epic repository path does not exist: {}",
                workdir.display()
            )));
        }

        let planner_cfg = self.service.planner_config()?;
        let harness_name = resolve_planner_harness(
            harness_override,
            planner_cfg.harness.as_deref(),
            &self.service.config().default_harness,
        );

        let prompts_dir = self.service.config().prompts_dir();
        std::fs::create_dir_all(&prompts_dir)?;
        let plan_file = prompts_dir.join(format!("plan-{}-{now}.json", epic.id));
        let prompt_text = render_decompose_epic_prompt(
            &self.service.config().host_id,
            &self.service.config().state_dir,
            &epic,
            &cards,
            &planner_cfg,
            &plan_file,
        );
        let prompt_file = self.write_named_prompt_file(
            &format!("decompose-{}-{now}.md", epic.id),
            &prompt_text,
        )?;

        self.launch_planner_session(
            &format!("decompose:{}", epic.id),
            &harness_name,
            &workdir,
            &prompt_file,
            &prompt_text,
            &plan_file,
            vec![epic.id.clone()],
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_planner_session(
        &self,
        mode: &str,
        harness_name: &str,
        workdir: &Path,
        prompt_file: &Path,
        prompt_text: &str,
        plan_file: &Path,
        target_card_ids: Vec<String>,
        now: i64,
    ) -> Result<PlannerDispatchOutcome, KanbanError> {
        let synthetic = synthetic_planner_card(
            &self.service.config().host_id,
            workdir,
            harness_name,
            now,
        );
        let harness = self.resolve_harness(harness_name)?;
        let mut cmd =
            harness.build_start_command(&synthetic, workdir, prompt_file, prompt_text)?;
        cmd.env.insert("MID_PLANNER_MODE".to_string(), mode.to_string());
        cmd.env.insert(
            "MID_PLAN_FILE".to_string(),
            plan_file.to_string_lossy().to_string(),
        );

        let log_path = self
            .service
            .config()
            .logs_dir()
            .join(format!("planner-{now}.log"));
        let session_name = format!("mid-planner-{}", self.service.config().host_id);
        let launched = self
            .launcher
            .launch(&session_name, "planner", &cmd, &log_path)?;

        let prev = self.service.planner_run_state().unwrap_or_default();
        let run_state = PlannerRunState {
            active: true,
            session_id: launched.herdr_session_id.clone(),
            mode: mode.to_string(),
            target_card_ids,
            started_at: Some(now),
            last_completed_at: prev.last_completed_at,
            last_summary: prev.last_summary,
            last_error: None,
        };
        let saved = self.service.set_planner_run_state(&run_state)?;

        Ok(PlannerDispatchOutcome {
            mode: mode.to_string(),
            harness: harness_name.to_string(),
            workdir: workdir.to_path_buf(),
            prompt_file: prompt_file.to_path_buf(),
            plan_file: plan_file.to_path_buf(),
            session: launched,
            run_state: saved,
        })
    }

    fn ensure_no_live_planner_session(&self, now: i64) -> Result<(), KanbanError> {
        let mut state = self.service.planner_run_state()?;
        if !state.active {
            return Ok(());
        }
        if let Some(sid) = state
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && self
                .launcher
                .session_state_for_card(sid, "planner")
                .is_ok_and(|st| st.is_live())
        {
            return Err(KanbanError::Validation(format!(
                "planner agent is already running (mode={}, session={sid})",
                state.mode
            )));
        }
        state.active = false;
        state.session_id = None;
        state.last_error = Some("Previous planner session ended before completion".to_string());
        let _ = self.service.store().set_planner_run_state(&state, now);
        Ok(())
    }

    /// Atomically apply a `PlanSpec` (creating child cards, updating DAG/scopes/order) and close
    /// the active planner session if we are not executing inside it.
    pub fn apply_plan(
        &self,
        plan: &PlanSpec,
        fallback_repo: Option<&str>,
        actor: &ActorKind,
    ) -> Result<ApplyPlanOutcome, KanbanError> {
        let prev_sid = self
            .service
            .planner_run_state()
            .ok()
            .and_then(|st| st.session_id);
        let outcome = self.service.apply_plan(plan, fallback_repo, actor)?;
        if let Some(sid) = prev_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !is_current_process_inside_session(sid)
        {
            let _ = self.launcher.terminate_for_card(sid, "planner", false);
        }
        Ok(outcome)
    }

    /// Mark an active planner run completed without applying additional mutations (e.g. when the
    /// planner used individual commands or found the backlog already well-organized).
    pub fn complete_planner_run(
        &self,
        actor: &ActorKind,
        summary: &str,
    ) -> Result<PlannerRunState, KanbanError> {
        let now = now_epoch_secs();
        let mut state = self.service.planner_run_state()?;
        let prev_sid = state.session_id.clone();
        let clean_summary = {
            let trimmed = summary.trim();
            if trimmed.is_empty() {
                format!("Planner run completed by {}", actor.as_db_string())
            } else {
                trimmed.to_string()
            }
        };
        state.active = false;
        state.session_id = None;
        state.last_completed_at = Some(now);
        state.last_summary = Some(clean_summary);
        state.last_error = None;
        let saved = self.service.store().set_planner_run_state(&state, now)?;
        if let Some(sid) = prev_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !is_current_process_inside_session(sid)
        {
            let _ = self.launcher.terminate_for_card(sid, "planner", false);
        }
        Ok(saved)
    }

    /// Cancel an active planner run, terminating its session if still live.
    pub fn cancel_planner_run(
        &self,
        actor: &ActorKind,
        reason: &str,
    ) -> Result<PlannerRunState, KanbanError> {
        let now = now_epoch_secs();
        let mut state = self.service.planner_run_state()?;
        if let Some(sid) = state
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = self.launcher.terminate_for_card(sid, "planner", false);
        }
        let msg = {
            let trimmed = reason.trim();
            if trimmed.is_empty() {
                format!("Planner run cancelled by {}", actor.as_db_string())
            } else {
                trimmed.to_string()
            }
        };
        state.active = false;
        state.session_id = None;
        state.last_error = Some(msg);
        self.service.store().set_planner_run_state(&state, now)
    }

    /// Reconcile the live state of any active planner agent session.
    /// Returns `Ok(true)` if the planner is currently alive and running, `Ok(false)` otherwise.
    pub fn reconcile_planner_session(&self, now: i64) -> Result<bool, KanbanError> {
        let mut state = self.service.planner_run_state()?;
        if !state.active {
            return Ok(false);
        }
        let Some(sid) = state
            .session_id
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            state.active = false;
            state.last_error = Some("Planner run had no session ID".to_string());
            let _ = self.service.store().set_planner_run_state(&state, now);
            return Ok(false);
        };

        match self.launcher.session_state_for_card(&sid, "planner") {
            Ok(st) if st.is_live() => {
                if !sid.starts_with("direct:") {
                    let _ = self.launcher.ensure_visible_in_herdr_app(&sid, &[]);
                }
                Ok(true)
            }
            Ok(SessionState::Exited { code }) => {
                state.active = false;
                state.session_id = None;
                state.last_error = Some(match code {
                    Some(0) => {
                        "Planner session exited (code 0) without calling apply-plan or planner-complete"
                            .to_string()
                    }
                    Some(c) => format!("Planner session crashed with exit code {c}"),
                    None => "Planner session terminated by signal before completing".to_string(),
                });
                let _ = self.service.store().set_planner_run_state(&state, now);
                Ok(false)
            }
            Ok(SessionState::NotFound) => {
                state.active = false;
                state.session_id = None;
                state.last_error =
                    Some(format!("Planner session '{sid}' vanished before completing"));
                let _ = self.service.store().set_planner_run_state(&state, now);
                Ok(false)
            }
            Err(e) => {
                tracing::debug!("reconcile_planner_session skipped '{sid}': {e}");
                Ok(true)
            }
            Ok(_) => Ok(true),
        }
    }

    /// Record an automated pre-human reviewer PASS verdict, escalate the card to `IN_REVIEW`
    /// (`READY_FOR_HUMAN`), and close the reviewer's console session (leaving the primary
    /// agent's session intact).
    pub fn pre_review_pass(
        &self,
        card_id: &str,
        actor: &ActorKind,
        qa_summary: &str,
    ) -> Result<Card, KanbanError> {
        let before = self.service.get_card(card_id)?;
        let reviewer_sid = before.reviewer_session_id.clone();
        let reviewer_harness = self
            .service
            .resolve_verification_config(&before)
            .ok()
            .and_then(|v| v.pre_review.harness);
        let _ = sync_card_usage_with_collector(
            &self.service,
            &self.launcher,
            &self.usage_collector,
            before,
            reviewer_sid.as_deref(),
            reviewer_harness.as_deref(),
            false,
            now_epoch_secs(),
        );
        let mut updated = self.service.pre_review_pass(card_id, actor, qa_summary)?;
        if updated.status == CardStatus::InReview
            && !updated.needs_human_attention
            && !updated.is_epic
            && self.service.auto_approve().unwrap_or(false)
            && let Some(human_actor) = self.service.auto_approve_actor().ok().flatten()
        {
            updated = self
                .complete_board_auto_approval(&updated, &human_actor, actor, true)?
                .card;
        }
        if let Some(rsid) = reviewer_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = self.launcher.terminate_for_card(rsid, card_id, false);
        }
        Ok(updated)
    }

    /// Record an automated pre-human reviewer REJECT verdict with findings, close the reviewer
    /// session, and either:
    /// - bounce the findings back to the primary agent via context-preserving resume (when under
    ///   `max_rounds`), OR
    /// - escalate to human review with `needs_human_attention = true` once `max_rounds` is reached.
    pub fn pre_review_reject_and_bounce(
        &self,
        card_id: &str,
        actor: &ActorKind,
        findings: &str,
        fallback_owner: &str,
    ) -> Result<PreReviewBounceOutcome, KanbanError> {
        let before = self.service.get_card(card_id)?;
        let reviewer_sid = before.reviewer_session_id.clone();
        let reviewer_harness = self
            .service
            .resolve_verification_config(&before)
            .ok()
            .and_then(|v| v.pre_review.harness);
        let _ = sync_card_usage_with_collector(
            &self.service,
            &self.launcher,
            &self.usage_collector,
            before.clone(),
            reviewer_sid.as_deref(),
            reviewer_harness.as_deref(),
            false,
            now_epoch_secs(),
        );
        let owner = before
            .lease_owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_owner)
            .to_string();

        let (card, escalated) = self.service.pre_review_reject(card_id, actor, findings)?;
        if let Some(rsid) = reviewer_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = self.launcher.terminate_for_card(rsid, card_id, false);
        }

        if escalated {
            return Ok(PreReviewBounceOutcome {
                card,
                escalated_to_human: true,
                bounced_dispatch: None,
            });
        }

        if card.lease_owner.as_deref() == Some(owner.as_str()) {
            let _ = self.service.heartbeat(&card.id, &owner);
        }
        let bounced = self.resume_primary_agent_with_feedback(
            &card,
            findings,
            &owner,
            "AUTOMATED PRE-HUMAN QA/BREAKER REVIEW REJECTED",
            "pre_review_bounce",
        )?;
        Ok(PreReviewBounceOutcome {
            card: bounced.card.clone(),
            escalated_to_human: false,
            bounced_dispatch: Some(bounced),
        })
    }

    /// Escalate an active automated pre-human review straight to `IN_REVIEW` (closing any live
    /// reviewer session cleanly).
    pub fn escalate_pre_review_to_human(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        needs_attention: bool,
    ) -> Result<Card, KanbanError> {
        let before = self.service.get_card(card_id)?;
        let reviewer_sid = before.reviewer_session_id.clone();
        let updated = self
            .service
            .escalate_pre_review(card_id, actor, reason, needs_attention)?;
        if let Some(rsid) = reviewer_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = self.launcher.terminate_for_card(rsid, card_id, false);
        }
        Ok(updated)
    }

    fn resume_primary_agent_with_feedback(
        &self,
        card: &Card,
        feedback: &str,
        owner: &str,
        followup_heading: &str,
        err_context: &str,
    ) -> Result<DispatchOutcome, KanbanError> {
        let sys = ActorKind::system("dispatcher");
        self.reset_status_check(&card.id);
        let workdir = match self.service.prepare_workdir(&card.id, &sys) {
            Ok(w) => w,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    &format!("{err_context} worktree preparation failed"),
                    e,
                );
            }
        };
        let events = match self.service.list_card_events(&card.id) {
            Ok(evs) => evs,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    &format!("{err_context} failed loading card events"),
                    e,
                );
            }
        };
        let prompt_text = render_card_prompt(
            card,
            &workdir,
            owner,
            &self.service.config().state_dir,
            &events,
            Some(feedback),
        );
        let prompt_file = match self.write_prompt_file(&card.id, &prompt_text) {
            Ok(p) => p,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    &format!("{err_context} failed writing prompt file"),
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
                "{followup_heading} card {}: {}\nPlease address this feedback, commit your fixes, re-verify, and re-submit via `mid-factory board review {}`.",
                card.id,
                feedback.trim(),
                card.id
            );
            if matches!(self.launcher.send_followup(&console_id, &followup), Ok(true)) {
                let repo_path = Path::new(&card.repo_path);
                let _ = self
                    .launcher
                    .ensure_visible_in_herdr_app(&console_id, &[repo_path, workdir.as_path()]);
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
                    &format!("{err_context} failed resolving harness"),
                    e,
                );
            }
        };

        // Strategy 2: Resume via persisted harness_session_id (e.g. `agy --resume <id>`).
        if let Some(hsid) = card.harness_session_id.clone() {
            let resume_cmd_opt = match harness.build_resume_command(
                card,
                &workdir,
                &hsid,
                &prompt_file,
                &prompt_text,
            ) {
                Ok(cmd) => cmd,
                Err(e) => {
                    return self.fail_after_in_progress(
                        &card.id,
                        &format!("{err_context} failed building resume command"),
                        e,
                    );
                }
            };
            if let Some(mut resume_cmd) = resume_cmd_opt {
                self.inject_repo_env(card, &workdir, &mut resume_cmd);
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

        let mut start_cmd =
            match harness.build_start_command(card, &workdir, &prompt_file, &prompt_text) {
                Ok(cmd) => cmd,
                Err(e) => {
                    return self.fail_after_in_progress(
                        &card.id,
                        &format!("{err_context} failed building fallback command"),
                        e,
                    );
                }
            };
        self.inject_repo_env(card, &workdir, &mut start_cmd);
        let launched = match self
            .launcher
            .launch(&session_name, &card.id, &start_cmd, &log_path)
        {
            Ok(s) => s,
            Err(e) => {
                return self.fail_after_in_progress(
                    &card.id,
                    &format!("{err_context} fallback session launch failed"),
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
        let usage_collector = Arc::clone(&self.usage_collector);
        let hb_interval = heartbeat_interval
            .unwrap_or_else(|| Duration::from_secs(service.config().heartbeat_secs.max(1)));

        let join = thread::spawn(move || {
            monitor_loop(
                &service,
                &launcher,
                &usage_collector,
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

    /// **Mandatory human-only** permanent deletion of a `TODO` or `IN_PROGRESS` card:
    /// 1. Atomically deletes the card (and cascaded `card_events`) from SQLite and densifies
    ///    remaining column `sort_order` so no concurrent reconcile/monitor/heartbeat can revive it.
    /// 2. Terminates any active primary agent session (`herdr_session_id`) and/or automated QA
    ///    reviewer session (`reviewer_session_id`) before touching the worktree.
    /// 3. Removes the card's git worktree, deletes its `factory/<card_id>` branch, and removes
    ///    per-card prompt and log files.
    ///
    /// Cleanup failures after the database row has been deleted are recorded in `DeleteOutcome`
    /// warnings rather than failing the already-committed deletion.
    pub fn delete_card(
        &self,
        card_id: &str,
        actor: &ActorKind,
    ) -> Result<DeleteOutcome, KanbanError> {
        let deleted = self.service.store().delete_card(card_id, actor)?;

        if let Ok(mut idle) = self.idle_since.lock() {
            idle.remove(&deleted.id);
        }
        if let Ok(mut auto) = self.auto_blocked.lock() {
            auto.remove(&deleted.id);
        }
        if let Ok(mut checks) = self.status_checks.lock() {
            checks.remove(&deleted.id);
        }

        // Stop active agent sessions (primary + optional pre-human QA reviewer) before removing worktree.
        let mut session_ids: Vec<String> = Vec::new();
        for sid_opt in [
            deleted.herdr_session_id.as_deref(),
            deleted.reviewer_session_id.as_deref(),
        ] {
            if let Some(sid) = sid_opt.map(str::trim).filter(|s| !s.is_empty())
                && !session_ids.iter().any(|existing| existing == sid)
            {
                session_ids.push(sid.to_string());
            }
        }

        let mut closed_session_ids = Vec::new();
        let mut session_close_errors = Vec::new();
        for sid in session_ids {
            match self.launcher.terminate_for_card(&sid, &deleted.id, false) {
                Ok(true) => closed_session_ids.push(sid),
                Ok(false) => {
                    // Session address already belonged to a different card; leave untouched.
                }
                Err(e) => {
                    let msg = format!("{sid}: {e}");
                    tracing::warn!(
                        "card {} deleted, but failed stopping session '{}': {}",
                        deleted.id,
                        sid,
                        e
                    );
                    session_close_errors.push(msg);
                }
            }
        }

        let cleanup = self.service.cleanup_deleted_card_artifacts(&deleted);

        Ok(DeleteOutcome {
            card: deleted,
            closed_session_ids,
            session_close_errors,
            worktree_removed: cleanup.worktree_removed,
            worktree_cleanup_error: cleanup.worktree_cleanup_error,
            branch_deleted: cleanup.branch_deleted,
            branch_delete_error: cleanup.branch_delete_error,
            removed_files: cleanup.removed_files,
        })
    }

    /// **Mandatory human-only** approval (`IN_REVIEW -> DONE`):
    /// 1. Attempts to merge the card's worktree branch into `base_branch`.
    ///    - If merging hits a git merge conflict (`KanbanError::MergeConflict`), automatically
    ///      queues the human's approval (`pending_approval_actor/note`), moves the card back to
    ///      `IN_PROGRESS` (`ReviewStage::ResolvingConflicts`), and resumes the card's agent to
    ///      merge `base_branch` into the worktree branch, resolve conflicts, verify, and submit
    ///      (which then automatically completes the merge to `DONE`).
    ///    - For non-conflict errors (e.g. dirty main repo or dirty worktree), fails cleanly and
    ///      leaves the card in `IN_REVIEW`.
    /// 2. When merging succeeds immediately, transitions the card to `DONE` and closes the agent session.
    pub fn approve(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<ApproveOutcome, KanbanError> {
        self.approve_with_owner(card_id, actor, note, "factory-worker")
    }

    /// Variant of [`Self::approve`] allowing callers (e.g. `midmngmnt-ui`) to specify the lease
    /// owner assigned if a merge conflict automatically triggers agent conflict resolution.
    pub fn approve_with_owner(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        conflict_owner: &str,
    ) -> Result<ApproveOutcome, KanbanError> {
        let (card, merge) = match self.service.approve_with_merge_outcome(card_id, actor, note) {
            Ok(res) => res,
            Err(KanbanError::MergeConflict {
                branch_name,
                base_branch,
                files,
                detail,
            }) => {
                let dispatch = self.trigger_conflict_resolution(
                    card_id,
                    actor,
                    true,
                    note,
                    &branch_name,
                    &base_branch,
                    &files,
                    &detail,
                    conflict_owner,
                )?;
                return Ok(ApproveOutcome {
                    card: dispatch.card.clone(),
                    merge: None,
                    closed_session_id: None,
                    session_close_error: None,
                    conflict_resolution: Some(dispatch),
                    conflict_files: files,
                });
            }
            Err(e) => return Err(e),
        };

        // Final usage sync before closing the console session so DONE cards have exact final cost.
        let pre_close_sid = card.herdr_session_id.clone();
        let (card, _) = sync_card_usage_with_collector(
            &self.service,
            &self.launcher,
            &self.usage_collector,
            card,
            pre_close_sid.as_deref(),
            None,
            true,
            now_epoch_secs(),
        );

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
                conflict_resolution: None,
                conflict_files: Vec::new(),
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
                    conflict_resolution: None,
                    conflict_files: Vec::new(),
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
                    conflict_resolution: None,
                    conflict_files: Vec::new(),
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
                    conflict_resolution: None,
                    conflict_files: Vec::new(),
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

    /// Ensure live console sessions for active (`IN_PROGRESS` / `IN_REVIEW`) cards are enrolled
    /// with a `herdr.space` label so they appear and can be controlled in the official `herdr-app`.
    /// Respects sessions that were already enrolled (e.g. if the user explicitly parked them).
    /// Returns `(card_id, session_id)` pairs for newly enrolled sessions.
    pub fn reconcile_visible_sessions(&self) -> Result<Vec<(String, String)>, KanbanError> {
        let mut enrolled = Vec::new();
        for status in [CardStatus::InProgress, CardStatus::InReview] {
            for card in self.service.list_cards(Some(status))? {
                let Some(sid) = card
                    .herdr_session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with("direct:"))
                else {
                    continue;
                };
                let mut paths: Vec<&Path> = Vec::with_capacity(2);
                if !card.repo_path.trim().is_empty() {
                    paths.push(Path::new(&card.repo_path));
                }
                if let Some(wt) = card
                    .worktree_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    paths.push(Path::new(wt));
                }
                match self.launcher.ensure_visible_in_herdr_app(sid, &paths) {
                    Ok(true) => enrolled.push((card.id.clone(), sid.to_string())),
                    Ok(false) => {}
                    Err(e) => {
                        tracing::debug!(
                            "reconcile_visible_sessions skipped session '{}' for card {}: {}",
                            sid,
                            card.id,
                            e
                        );
                    }
                }
            }
        }
        Ok(enrolled)
    }

    /// Stateless single-pass reconciliation of all `IN_PROGRESS` cards that have a console session.
    ///
    /// For every `IN_PROGRESS` card with a `herdr_session_id`:
    /// - Batch-queries live session state (verifying card ownership via `mid_card_id` / `MID_CARD_ID`).
    /// - Renews due leases (and recovers already-expired leases when the session is still live!)
    ///   while preserving the card's existing `lease_owner`.
    /// - Syncs blocked / post-turn idle / resumed-running states idempotently.
    /// - Records a failure if the session exited or vanished while the card remained `IN_PROGRESS`.
    ///
    /// Safe to invoke across UI restarts, after CLI dispatches without `--wait`, or from
    /// `mid-factory board watch` / `sweep` without maintaining per-card monitor threads.
    pub fn reconcile_active_sessions(&self) -> Result<ReconcileOutcome, KanbanError> {
        self.reconcile_active_sessions_at(now_epoch_secs(), DEFAULT_IDLE_BLOCK_GRACE)
    }

    /// Deterministic variant of [`Self::reconcile_active_sessions`] with explicit epoch timestamp
    /// and post-turn idle grace duration.
    pub fn reconcile_active_sessions_at(
        &self,
        now: i64,
        idle_block_grace: Duration,
    ) -> Result<ReconcileOutcome, KanbanError> {
        let mut in_progress = self.service.list_cards(Some(CardStatus::InProgress))?;
        let sys = ActorKind::system("dispatcher");
        let mut outcome = ReconcileOutcome::default();

        // Reconcile any active planner/decomposer agent session so dead sessions never stall auto-plan.
        let _ = self.reconcile_planner_session(now);

        // Auto-complete any IN_REVIEW card with a pending human approval (safety net if
        // `BoardService::submit_review` was called directly without `FactoryDispatcher`),
        // and when board-level `auto_approve` is enabled, automatically approve & merge eligible
        // `IN_REVIEW` cards (skipping any flagged with `needs_human_attention`).
        let board_auto_approve_actor = if self.service.auto_approve().unwrap_or(false) {
            self.service.auto_approve_actor().ok().flatten()
        } else {
            None
        };
        if let Ok(in_review_cards) = self.service.list_cards(Some(CardStatus::InReview)) {
            for card in in_review_cards {
                if card.has_pending_approval() {
                    match self.complete_pending_approval(&card, &sys, true) {
                        Ok(res) if res.auto_approved && res.card.status == CardStatus::Done => {
                            outcome.auto_approved.push(res.card.id);
                        }
                        Ok(res) if res.card.review_stage == ReviewStage::ResolvingConflicts => {
                            outcome.auto_approve_conflicts.push(res.card.id);
                        }
                        Ok(res) if res.auto_merge_deferred_reason.is_some() => {
                            outcome.auto_approve_failed.push(res.card.id);
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!(
                                "reconcile_active_sessions failed completing pending approval for {}: {}",
                                card.id,
                                e
                            );
                        }
                    }
                } else if let Some(ref human_actor) = board_auto_approve_actor
                    && !card.needs_human_attention
                    && !card.is_epic
                    && matches!(card.review_stage, ReviewStage::None | ReviewStage::ReadyForHuman)
                {
                    match self.complete_board_auto_approval(&card, human_actor, &sys, true) {
                        Ok(res) if res.auto_approved && res.card.status == CardStatus::Done => {
                            outcome.auto_approved.push(res.card.id);
                        }
                        Ok(res) if res.card.review_stage == ReviewStage::ResolvingConflicts => {
                            outcome.auto_approve_conflicts.push(res.card.id);
                        }
                        Ok(res) if res.auto_merge_deferred_reason.is_some() => {
                            outcome.auto_approve_failed.push(res.card.id);
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!(
                                "reconcile_active_sessions failed auto-approving {}: {}",
                                card.id,
                                e
                            );
                        }
                    }
                }
            }
        }

        // Auto-dispatch any cards queued in PendingAutoReview (e.g. submitted via BoardService directly).
        let pending_qa_ids: Vec<String> = in_progress
            .iter()
            .filter(|c| c.review_stage == ReviewStage::PendingAutoReview)
            .map(|c| c.id.clone())
            .collect();
        if !pending_qa_ids.is_empty() {
            for cid in pending_qa_ids {
                if let Err(e) = self.dispatch_pre_review(&cid) {
                    tracing::warn!(
                        "reconcile_active_sessions failed dispatching pre-review for {cid}: {e}"
                    );
                }
            }
            in_progress = self.service.list_cards(Some(CardStatus::InProgress))?;
        }

        let active_ids: HashSet<&str> = in_progress.iter().map(|c| c.id.as_str()).collect();
        if let Ok(mut idle) = self.idle_since.lock() {
            idle.retain(|id, _| active_ids.contains(id.as_str()));
        }
        if let Ok(mut auto) = self.auto_blocked.lock() {
            auto.retain(|id| active_ids.contains(id.as_str()));
        }
        if let Ok(mut checks) = self.status_checks.lock() {
            checks.retain(|id, _| active_ids.contains(id.as_str()));
        }

        // For cards actively in automated pre-review (`AutoReviewing`), monitor the reviewer's
        // session instead of the primary agent's session so we keep the lease alive during QA
        // and never falsely mark the primary agent blocked while QA runs.
        let monitored: Vec<(&Card, &str, bool)> = in_progress
            .iter()
            .filter_map(|card| {
                if card.review_stage == ReviewStage::AutoReviewing {
                    let rsid = card
                        .reviewer_session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?;
                    Some((card, rsid, true))
                } else {
                    let sid = card
                        .herdr_session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?;
                    Some((card, sid, false))
                }
            })
            .collect();

        if monitored.is_empty() {
            return Ok(outcome);
        }

        let queries: Vec<(&str, &str)> = monitored
            .iter()
            .map(|(card, sid, _)| (card.id.as_str(), *sid))
            .collect();
        let states = self.launcher.session_states_for_cards(&queries);
        let heartbeat_secs = self.service.config().heartbeat_secs.max(1) as i64;
        let board_policy = self
            .service
            .guardrails()
            .unwrap_or_else(|_| self.service.config().default_guardrails());

        for (card, sid, is_reviewer) in monitored {
            let state = match states.get(&card.id) {
                Some(Ok(st)) => st.clone(),
                Some(Err(e)) => {
                    tracing::warn!(
                        "reconcile_active_sessions skipped card {} session '{}': {}",
                        card.id,
                        sid,
                        e
                    );
                    continue;
                }
                None => continue,
            };

            match state {
                SessionState::Running
                | SessionState::Blocked { .. }
                | SessionState::Idle { .. } => {
                    // 0. Accumulate duration telemetry (primary), ingest live token/cost usage
                    //    from harness transcripts/JSONL/output, & enforce guardrails BEFORE
                    //    extending the lease so runaway/budget-capped sessions are never renewed.
                    let card = if !is_reviewer {
                        let tel_state = match &state {
                            SessionState::Running => TelemetryState::Running,
                            SessionState::Idle { .. } => TelemetryState::Idle,
                            SessionState::Blocked { .. } => TelemetryState::Blocked,
                            _ => unreachable!(),
                        };
                        let updated = match self
                            .service
                            .tick_card_telemetry_at(&card.id, tel_state, now)
                        {
                            Ok(u) => u,
                            Err(KanbanError::NotFound(_)) => continue,
                            Err(e) => {
                                tracing::warn!(
                                    "reconcile_active_sessions telemetry tick failed for {}: {}",
                                    card.id,
                                    e
                                );
                                card.clone()
                            }
                        };
                        if updated.status != CardStatus::InProgress {
                            continue;
                        }
                        let (updated, usage_changed) = sync_card_usage_with_collector(
                            &self.service,
                            &self.launcher,
                            &self.usage_collector,
                            updated,
                            Some(sid),
                            None,
                            true,
                            now,
                        );
                        if usage_changed {
                            outcome.usage_synced.push(updated.id.clone());
                        }
                        if let Some(trip) = evaluate_guardrails(&updated, &board_policy, tel_state)
                        {
                            if let Ok(mut idle) = self.idle_since.lock() {
                                idle.remove(&updated.id);
                            }
                            if let Ok(mut auto) = self.auto_blocked.lock() {
                                auto.remove(&updated.id);
                            }
                            if matches!(
                                enforce_guardrail_trip(
                                    &self.service,
                                    &self.launcher,
                                    &updated.id,
                                    sid,
                                    &trip,
                                    now
                                ),
                                Ok(true)
                            ) {
                                outcome.guardrail_tripped.push(updated.id.clone());
                            }
                            continue;
                        }
                        updated
                    } else {
                        let reviewer_harness = self
                            .service
                            .resolve_verification_config(card)
                            .ok()
                            .and_then(|v| v.pre_review.harness);
                        let (updated, usage_changed) = sync_card_usage_with_collector(
                            &self.service,
                            &self.launcher,
                            &self.usage_collector,
                            card.clone(),
                            Some(sid),
                            reviewer_harness.as_deref(),
                            false,
                            now,
                        );
                        if usage_changed {
                            outcome.usage_synced.push(updated.id.clone());
                        }
                        if let Some(trip) = evaluate_guardrails(
                            &updated,
                            &board_policy,
                            TelemetryState::Running,
                        )
                        .filter(|t| matches!(t.kind, GuardrailKind::MaxTokens | GuardrailKind::MaxCost))
                        {
                            if matches!(
                                enforce_guardrail_trip(
                                    &self.service,
                                    &self.launcher,
                                    &updated.id,
                                    sid,
                                    &trip,
                                    now
                                ),
                                Ok(true)
                            ) {
                                outcome.guardrail_tripped.push(updated.id.clone());
                            }
                            continue;
                        }
                        updated
                    };

                    // 1. Renew lease on schedule, or recover an already-expired lease because the
                    //    underlying session is still alive (preserving existing lease_owner).
                    if let Some(owner) = card
                        .lease_owner
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let lease_expired = card.lease_expires_at.is_some_and(|exp| exp <= now);
                        let heartbeat_due = card
                            .heartbeat_at
                            .is_none_or(|hb| now.saturating_sub(hb) >= heartbeat_secs);
                        let near_expiry = card
                            .lease_expires_at
                            .is_some_and(|exp| exp.saturating_sub(now) <= heartbeat_secs);

                        if lease_expired || heartbeat_due || near_expiry {
                            match self.service.heartbeat_at(&card.id, owner, now) {
                                Ok(_) => {
                                    if lease_expired {
                                        let _ = self.service.append_event(
                                            &card.id,
                                            &sys,
                                            "lease_recovered",
                                            &json!({
                                                "owner": owner,
                                                "herdr_session_id": sid,
                                                "previous_lease_expires_at": card.lease_expires_at,
                                            }),
                                        );
                                        outcome.leases_recovered.push(card.id.clone());
                                    } else {
                                        outcome.heartbeated.push(card.id.clone());
                                    }
                                }
                                Err(
                                    KanbanError::InvalidTransition { .. }
                                    | KanbanError::LeaseConflict { .. }
                                    | KanbanError::NotFound(_),
                                ) => {
                                    // Card transitioned or was deleted concurrently.
                                    continue;
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "reconcile_active_sessions heartbeat failed for {}: {}",
                                        card.id,
                                        e
                                    );
                                }
                            }
                        }
                    }

                    // 2. Synchronize blocked / post-turn idle / resumed-running state.
                    match state {
                        SessionState::Running => {
                            if let Ok(mut idle) = self.idle_since.lock() {
                                idle.remove(&card.id);
                            }
                            let was_auto_blocked = self
                                .auto_blocked
                                .lock()
                                .ok()
                                .is_some_and(|auto| auto.contains(&card.id));
                            let stale_auto_block = card.is_blocked
                                && card.blocked_kind.as_deref() != Some("manual")
                                && card
                                    .blocked_at
                                    .is_some_and(|ts| now.saturating_sub(ts) >= 5);
                            if card.is_blocked && (was_auto_blocked || stale_auto_block)
                                && self
                                    .service
                                    .unblock_card_at(
                                        &card.id,
                                        &sys,
                                        Some("Agent resumed working"),
                                        now,
                                    )
                                    .is_ok()
                            {
                                if let Ok(mut auto) = self.auto_blocked.lock() {
                                    auto.remove(&card.id);
                                }
                                outcome.unblocked.push(card.id.clone());
                            }
                        }
                        SessionState::Blocked { kind, reason } => {
                            if let Ok(mut idle) = self.idle_since.lock() {
                                idle.remove(&card.id);
                            }
                            let msg = reason
                                .unwrap_or_else(|| format_blocked_reason(kind.as_deref(), None));
                            if let Ok(updated) = self.service.block_card_at(
                                &card.id,
                                &sys,
                                &msg,
                                kind.as_deref(),
                                now,
                            ) {
                                if let Ok(mut auto) = self.auto_blocked.lock() {
                                    auto.insert(card.id.clone());
                                }
                                if !card.is_blocked
                                    || card.blocked_reason != updated.blocked_reason
                                    || card.blocked_kind != updated.blocked_kind
                                {
                                    outcome.blocked.push(card.id.clone());
                                }
                            }
                        }
                        SessionState::Idle { turn, reason } => {
                            let elapsed = self
                                .idle_since
                                .lock()
                                .ok()
                                .map(|mut idle| {
                                    idle.entry(card.id.clone())
                                        .or_insert_with(Instant::now)
                                        .elapsed()
                                })
                                .unwrap_or(Duration::ZERO);
                            if elapsed >= idle_block_grace {
                                let mut asked_now = false;
                                if !is_reviewer && !card.is_blocked {
                                    let should_ask = self
                                        .status_checks
                                        .lock()
                                        .ok()
                                        .is_some_and(|map| match map.get(&card.id) {
                                            None => true,
                                            Some(prev) => {
                                                turn > prev.asked_at_turn.saturating_add(1)
                                                    && prev.asked_at.elapsed()
                                                        >= DEFAULT_STATUS_CHECK_COOLDOWN
                                            }
                                        });
                                    if should_ask {
                                        let owner = card
                                            .lease_owner
                                            .as_deref()
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or("factory-worker");
                                        let prompt = render_status_check_prompt(
                                            &card,
                                            &self.service.config().state_dir,
                                            owner,
                                        );
                                        if matches!(self.launcher.send_followup(sid, &prompt), Ok(true))
                                        {
                                            if let Ok(mut map) = self.status_checks.lock() {
                                                map.insert(
                                                    card.id.clone(),
                                                    StatusCheckRecord {
                                                        asked_at_turn: turn,
                                                        asked_at: Instant::now(),
                                                    },
                                                );
                                            }
                                            let _ = self.service.append_event(
                                                &card.id,
                                                &sys,
                                                "status_check_sent",
                                                &json!({
                                                    "auto": true,
                                                    "turn": turn,
                                                    "herdr_session_id": sid,
                                                }),
                                            );
                                            outcome.status_checked.push(card.id.clone());
                                            asked_now = true;
                                        }
                                    }
                                }
                                let msg = if asked_now {
                                    format!(
                                        "Status check sent — waiting for agent response or user input (idle after turn {turn})"
                                    )
                                } else {
                                    reason.unwrap_or_else(|| {
                                        format!(
                                            "Waiting for user input (agent idle after turn {turn})"
                                        )
                                    })
                                };
                                if let Ok(updated) = self.service.block_card_at(
                                    &card.id,
                                    &sys,
                                    &msg,
                                    Some("waiting_input"),
                                    now,
                                ) {
                                    if let Ok(mut auto) = self.auto_blocked.lock() {
                                        auto.insert(card.id.clone());
                                    }
                                    if !card.is_blocked
                                        || card.blocked_reason != updated.blocked_reason
                                        || card.blocked_kind != updated.blocked_kind
                                    {
                                        outcome.blocked.push(card.id.clone());
                                    }
                                }
                            }
                        }
                        SessionState::Exited { .. } | SessionState::NotFound => unreachable!(),
                    }
                }
                SessionState::Exited { code } => {
                    if let Ok(mut idle) = self.idle_since.lock() {
                        idle.remove(&card.id);
                    }
                    if let Ok(mut auto) = self.auto_blocked.lock() {
                        auto.remove(&card.id);
                    }
                    // Re-read card in case the process transitioned out of IN_PROGRESS or was deleted right before exit.
                    let latest = match self.service.get_card(&card.id) {
                        Ok(c) => c,
                        Err(KanbanError::NotFound(_)) => continue,
                        Err(e) => return Err(e),
                    };
                    // Capture final token/cost usage even if the session exited or crashed.
                    let rev_harness = if is_reviewer {
                        self.service
                            .resolve_verification_config(&latest)
                            .ok()
                            .and_then(|v| v.pre_review.harness)
                    } else {
                        None
                    };
                    let (latest, usage_changed) = sync_card_usage_with_collector(
                        &self.service,
                        &self.launcher,
                        &self.usage_collector,
                        latest,
                        Some(sid),
                        rev_harness.as_deref(),
                        !is_reviewer,
                        now,
                    );
                    if usage_changed {
                        outcome.usage_synced.push(latest.id.clone());
                    }
                    if is_reviewer {
                        if latest.status == CardStatus::InProgress
                            && latest.review_stage == ReviewStage::AutoReviewing
                            && latest.reviewer_session_id.as_deref() == Some(sid)
                        {
                            let reason = match code {
                                Some(0) => {
                                    "automated pre-review agent exited (code 0) without calling pre-review-pass or pre-review-reject"
                                        .to_string()
                                }
                                Some(c) => {
                                    format!("automated pre-review agent crashed with exit code {c}")
                                }
                                None => {
                                    "automated pre-review agent terminated by signal without verdict"
                                        .to_string()
                                }
                            };
                            let _ = self
                                .service
                                .escalate_pre_review(&card.id, &sys, &reason, true);
                        }
                    } else if latest.status == CardStatus::InProgress
                        && latest.herdr_session_id.as_deref() == Some(sid)
                    {
                        let reason = match code {
                            Some(0) => {
                                "harness process exited with code 0 without transitioning card out of IN_PROGRESS"
                                    .to_string()
                            }
                            Some(c) => format!("harness process crashed with exit code {c}"),
                            None => {
                                "harness process terminated by signal without transitioning card"
                                    .to_string()
                            }
                        };
                        if self.service.record_failure(&card.id, &sys, &reason).is_ok() {
                            outcome.failed.push(card.id.clone());
                        }
                    }
                }
                SessionState::NotFound => {
                    if let Ok(mut idle) = self.idle_since.lock() {
                        idle.remove(&card.id);
                    }
                    if let Ok(mut auto) = self.auto_blocked.lock() {
                        auto.remove(&card.id);
                    }
                    let latest = match self.service.get_card(&card.id) {
                        Ok(c) => c,
                        Err(KanbanError::NotFound(_)) => continue,
                        Err(e) => return Err(e),
                    };
                    let rev_harness = if is_reviewer {
                        self.service
                            .resolve_verification_config(&latest)
                            .ok()
                            .and_then(|v| v.pre_review.harness)
                    } else {
                        None
                    };
                    let (latest, usage_changed) = sync_card_usage_with_collector(
                        &self.service,
                        &self.launcher,
                        &self.usage_collector,
                        latest,
                        Some(sid),
                        rev_harness.as_deref(),
                        !is_reviewer,
                        now,
                    );
                    if usage_changed {
                        outcome.usage_synced.push(latest.id.clone());
                    }
                    if is_reviewer {
                        if latest.status == CardStatus::InProgress
                            && latest.review_stage == ReviewStage::AutoReviewing
                            && latest.reviewer_session_id.as_deref() == Some(sid)
                        {
                            let reason = format!(
                                "automated pre-review session '{sid}' vanished without emitting verdict"
                            );
                            let _ = self
                                .service
                                .escalate_pre_review(&card.id, &sys, &reason, true);
                        }
                    } else if latest.status == CardStatus::InProgress
                        && latest.herdr_session_id.as_deref() == Some(sid)
                    {
                        let reason = format!(
                            "session '{sid}' vanished while card was IN_PROGRESS"
                        );
                        if self.service.record_failure(&card.id, &sys, &reason).is_ok() {
                            outcome.failed.push(card.id.clone());
                        }
                    }
                }
            }
        }

        Ok(outcome)
    }

    /// Reconcile active sessions first (recovering leases for live sessions and recording failures
    /// for exited/vanished sessions), then sweep any remaining expired leases, terminate orphaned
    /// sessions for swept cards, close lingering `DONE` sessions, and enroll unlabeled sessions
    /// for `herdr-app` visibility.
    pub fn sweep_and_reconcile(&self) -> Result<Vec<SweepOutcome>, KanbanError> {
        self.sweep_and_reconcile_detailed()
            .map(|(_, outcomes)| outcomes)
    }

    /// Variant of [`Self::sweep_and_reconcile`] returning both the active-session reconciliation
    /// summary and any expired-lease sweep outcomes.
    pub fn sweep_and_reconcile_detailed(
        &self,
    ) -> Result<(ReconcileOutcome, Vec<SweepOutcome>), KanbanError> {
        self.sweep_and_reconcile_detailed_at(now_epoch_secs(), DEFAULT_IDLE_BLOCK_GRACE)
    }

    /// Deterministic timestamp variant of [`Self::sweep_and_reconcile_detailed`] for testing.
    pub fn sweep_and_reconcile_detailed_at(
        &self,
        now: i64,
        idle_block_grace: Duration,
    ) -> Result<(ReconcileOutcome, Vec<SweepOutcome>), KanbanError> {
        let reconciled = self
            .reconcile_active_sessions_at(now, idle_block_grace)
            .unwrap_or_default();
        let outcomes = self.service.sweep_expired_leases_at(now)?;
        for outcome in &outcomes {
            if let Some(sid) = &outcome.previous_herdr_session_id
                && self
                    .launcher
                    .session_state_for_card(sid, &outcome.card_id)
                    .is_ok_and(|st| st.is_live())
            {
                let _ = self
                    .launcher
                    .terminate_for_card(sid, &outcome.card_id, true);
            }
        }
        let _ = self.reconcile_done_sessions();
        let _ = self.reconcile_visible_sessions();
        Ok((reconciled, outcomes))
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
        let mut cmd = match harness.build_start_command(&refreshed, &workdir, &prompt_file, &prompt_text) {
            Ok(c) => c,
            Err(e) => {
                return self.fail_after_in_progress(
                    &refreshed.id,
                    "failed building start command",
                    e,
                );
            }
        };
        self.inject_repo_env(&refreshed, &workdir, &mut cmd);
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

    fn inject_repo_env(&self, card: &Card, workdir: &Path, cmd: &mut DispatchCommand) {
        let repo_env = self.service.resolve_card_env(card, workdir);
        for (k, v) in repo_env {
            // Preserve reserved MID_* keys already populated by the harness/dispatcher.
            cmd.env.entry(k).or_insert(v);
        }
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
        self.write_named_prompt_file(&format!("{card_id}.md"), text)
    }

    fn write_named_prompt_file(&self, file_name: &str, text: &str) -> Result<PathBuf, KanbanError> {
        let dir = self.service.config().prompts_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(file_name);
        std::fs::write(&path, text)?;
        Ok(path)
    }
}

fn resolve_planner_harness(
    explicit_override: Option<&str>,
    cfg_harness: Option<&str>,
    default_harness: &str,
) -> String {
    explicit_override
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("inherit"))
        .or_else(|| {
            cfg_harness
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("inherit"))
        })
        .unwrap_or(default_harness)
        .to_string()
}

fn resolve_planner_repo(
    cards: &[Card],
    target_card_ids: &[String],
) -> Result<PathBuf, KanbanError> {
    if !target_card_ids.is_empty() {
        for tid in target_card_ids {
            if let Some(c) = cards.iter().find(|c| &c.id == tid) {
                let p = PathBuf::from(&c.repo_path);
                if p.exists() {
                    return Ok(p);
                }
            }
        }
    }
    for c in cards.iter().filter(|c| c.status == CardStatus::Todo) {
        let p = PathBuf::from(&c.repo_path);
        if p.exists() {
            return Ok(p);
        }
    }
    for c in cards {
        let p = PathBuf::from(&c.repo_path);
        if p.exists() {
            return Ok(p);
        }
    }
    std::env::current_dir()
        .map_err(|e| KanbanError::Worktree(format!("could not determine planner workdir: {e}")))
}

fn synthetic_planner_card(host_id: &str, workdir: &Path, harness: &str, now: i64) -> Card {
    Card {
        id: "planner".to_string(),
        host_id: host_id.to_string(),
        title: "Factory Backlog Planner".to_string(),
        spec: String::new(),
        repo_path: workdir.to_string_lossy().to_string(),
        base_branch: "main".to_string(),
        status: CardStatus::InProgress,
        harness: harness.to_string(),
        use_worktree: false,
        worktree_path: None,
        branch_name: None,
        resource_profile: crate::model::ResourceProfile::default(),
        herdr_session_id: None,
        harness_session_id: None,
        lease_owner: Some("planner".to_string()),
        lease_expires_at: None,
        heartbeat_at: None,
        retry_count: 0,
        max_retries: 0,
        needs_human_attention: false,
        is_blocked: false,
        blocked_reason: None,
        blocked_kind: None,
        blocked_at: None,
        guardrails: crate::model::GuardrailOverrides::default(),
        telemetry: crate::model::CardTelemetry::default(),
        guardrail_kind: None,
        guardrail_reason: None,
        sort_order: 0,
        review_stage: ReviewStage::None,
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
        created_at: now,
        updated_at: now,
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_card_usage_with_collector(
    service: &BoardService,
    launcher: &Arc<dyn SessionLauncher>,
    usage_collector: &UsageCollector,
    mut card: Card,
    console_session_id: Option<&str>,
    harness_override: Option<&str>,
    link_harness_session_id: bool,
    now: i64,
) -> (Card, bool) {
    let harness_name = harness_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(card.harness.as_str());
    let executable = service
        .config()
        .harness_config(harness_name)
        .map(|h| h.executable.as_str());
    let family = UsageHarnessFamily::detect(harness_name, executable);

    let captured_console: Option<(String, String)> = if family == Some(UsageHarnessFamily::Codex)
        && let Some(sid) = console_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("direct:"))
    {
        launcher
            .read_output(sid, 400)
            .ok()
            .flatten()
            .filter(|t| !t.trim().is_empty())
            .map(|text| (sid.to_string(), text))
    } else {
        None
    };

    let console_ref = captured_console
        .as_ref()
        .map(|(sid, text)| (sid.as_str(), text.as_str()));
    let snapshots =
        usage_collector.collect_for_card(&card, service.config(), harness_override, console_ref);
    let mut any_changed = false;
    let actor = ActorKind::system("usage");
    for snap in &snapshots {
        match service.sync_usage_source_at(&card.id, snap, link_harness_session_id, &actor, now) {
            Ok((updated, changed)) => {
                card = updated;
                if changed {
                    any_changed = true;
                }
            }
            Err(KanbanError::NotFound(_)) => break,
            Err(e) => {
                tracing::debug!(
                    "usage sync skipped for card {} source {}: {}",
                    card.id,
                    snap.source_key,
                    e
                );
            }
        }
    }
    (card, any_changed)
}

#[allow(clippy::too_many_arguments)]
fn monitor_loop(
    service: &BoardService,
    launcher: &Arc<dyn SessionLauncher>,
    usage_collector: &Arc<UsageCollector>,
    card_id: &str,
    owner: &str,
    console_session_id: &str,
    hb_interval: Duration,
    idle_block_grace: Duration,
    stop: &AtomicBool,
) -> Result<(), KanbanError> {
    let poll_step = hb_interval.min(Duration::from_secs(1));
    let mut last_hb = Instant::now();
    let mut idle_since: Option<Instant> = None;
    let mut auto_blocked = false;
    let mut last_status_check: Option<StatusCheckRecord> = None;
    let sys = ActorKind::system("dispatcher");

    while !stop.load(Ordering::Relaxed) {
        let card = match service.get_card(card_id) {
            Ok(c) => c,
            Err(KanbanError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        if card.status != CardStatus::InProgress || card.lease_owner.as_deref() != Some(owner) {
            return Ok(());
        }

        match launcher.session_state_for_card(console_session_id, card_id)? {
            SessionState::Running => {
                let now = now_epoch_secs();
                let card = service
                    .tick_card_telemetry_at(card_id, TelemetryState::Running, now)
                    .unwrap_or(card);
                let (card, _) = sync_card_usage_with_collector(
                    service,
                    launcher,
                    usage_collector,
                    card,
                    Some(console_session_id),
                    None,
                    true,
                    now,
                );
                let board_policy = service
                    .guardrails()
                    .unwrap_or_else(|_| service.config().default_guardrails());
                if let Some(trip) =
                    evaluate_guardrails(&card, &board_policy, TelemetryState::Running)
                {
                    let _ = enforce_guardrail_trip(
                        service,
                        launcher,
                        card_id,
                        console_session_id,
                        &trip,
                        now,
                    );
                    return Ok(());
                }

                idle_since = None;
                let stale_auto_block = card.is_blocked
                    && card.blocked_kind.as_deref() != Some("manual")
                    && card
                        .blocked_at
                        .is_some_and(|ts| now.saturating_sub(ts) >= 5);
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
                let now = now_epoch_secs();
                let card = service
                    .tick_card_telemetry_at(card_id, TelemetryState::Blocked, now)
                    .unwrap_or(card);
                let (card, _) = sync_card_usage_with_collector(
                    service,
                    launcher,
                    usage_collector,
                    card,
                    Some(console_session_id),
                    None,
                    true,
                    now,
                );
                let board_policy = service
                    .guardrails()
                    .unwrap_or_else(|_| service.config().default_guardrails());
                if let Some(trip) =
                    evaluate_guardrails(&card, &board_policy, TelemetryState::Blocked)
                {
                    let _ = enforce_guardrail_trip(
                        service,
                        launcher,
                        card_id,
                        console_session_id,
                        &trip,
                        now,
                    );
                    return Ok(());
                }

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
                let now = now_epoch_secs();
                let card = service
                    .tick_card_telemetry_at(card_id, TelemetryState::Idle, now)
                    .unwrap_or(card);
                let (card, _) = sync_card_usage_with_collector(
                    service,
                    launcher,
                    usage_collector,
                    card,
                    Some(console_session_id),
                    None,
                    true,
                    now,
                );
                let board_policy = service
                    .guardrails()
                    .unwrap_or_else(|_| service.config().default_guardrails());
                if let Some(trip) = evaluate_guardrails(&card, &board_policy, TelemetryState::Idle)
                {
                    let _ = enforce_guardrail_trip(
                        service,
                        launcher,
                        card_id,
                        console_session_id,
                        &trip,
                        now,
                    );
                    return Ok(());
                }

                let started = *idle_since.get_or_insert_with(Instant::now);
                if started.elapsed() >= idle_block_grace {
                    let mut asked_now = false;
                    if !card.is_blocked {
                        let should_ask = match last_status_check {
                            None => true,
                            Some(prev) => {
                                turn > prev.asked_at_turn.saturating_add(1)
                                    && prev.asked_at.elapsed() >= DEFAULT_STATUS_CHECK_COOLDOWN
                            }
                        };
                        if should_ask {
                            let prompt = render_status_check_prompt(
                                &card,
                                &service.config().state_dir,
                                owner,
                            );
                            if matches!(launcher.send_followup(console_session_id, &prompt), Ok(true))
                            {
                                last_status_check = Some(StatusCheckRecord {
                                    asked_at_turn: turn,
                                    asked_at: Instant::now(),
                                });
                                let _ = service.append_event(
                                    card_id,
                                    &sys,
                                    "status_check_sent",
                                    &json!({
                                        "auto": true,
                                        "turn": turn,
                                        "herdr_session_id": console_session_id,
                                    }),
                                );
                                asked_now = true;
                            }
                        }
                    }
                    let msg = if asked_now {
                        format!(
                            "Status check sent — waiting for agent response or user input (idle after turn {turn})"
                        )
                    } else {
                        reason.unwrap_or_else(|| {
                            format!("Waiting for user input (agent idle after turn {turn})")
                        })
                    };
                    let _ = service.block_card(card_id, &sys, &msg, Some("waiting_input"));
                    auto_blocked = true;
                }
                if last_hb.elapsed() >= hb_interval {
                    let _ = service.heartbeat(card_id, owner);
                    last_hb = Instant::now();
                }
            }
            SessionState::Exited { code } => {
                // Re-read card state in case the process transitioned or deleted the card right before exiting.
                let latest = match service.get_card(card_id) {
                    Ok(c) => c,
                    Err(KanbanError::NotFound(_)) => return Ok(()),
                    Err(e) => return Err(e),
                };
                let (latest, _) = sync_card_usage_with_collector(
                    service,
                    launcher,
                    usage_collector,
                    latest,
                    Some(console_session_id),
                    None,
                    true,
                    now_epoch_secs(),
                );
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
                let latest = match service.get_card(card_id) {
                    Ok(c) => c,
                    Err(KanbanError::NotFound(_)) => return Ok(()),
                    Err(e) => return Err(e),
                };
                let (latest, _) = sync_card_usage_with_collector(
                    service,
                    launcher,
                    usage_collector,
                    latest,
                    Some(console_session_id),
                    None,
                    true,
                    now_epoch_secs(),
                );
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

        // Sleep in small slices so MonitorHandle::stop/Drop exits promptly even with a 1s poll_step.
        let sleep_deadline = Instant::now() + poll_step;
        while !stop.load(Ordering::Relaxed) {
            let remaining = sleep_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }

    Ok(())
}

fn parse_direct_pid(console_session_id: &str) -> Option<u32> {
    console_session_id
        .strip_prefix("direct:")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| pid > 0)
}

#[cfg(target_os = "linux")]
fn linux_pid_is_alive_non_zombie(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close_paren) = stat.rfind(')') else {
        return false;
    };
    let state = stat[close_paren + 1..]
        .chars()
        .find(|c| !c.is_ascii_whitespace());
    !matches!(state, Some('Z' | 'X' | 'x') | None)
}

#[cfg(target_os = "linux")]
fn linux_pid_card_id(pid: u32) -> Option<String> {
    // During an in-place `execve` (e.g. `sh -c "sleep 30"` exec'ing `sleep`), Linux can
    // momentarily expose an empty `/proc/<pid>/environ` while the new address space is set up.
    let path = format!("/proc/{pid}/environ");
    for attempt in 0..4 {
        let bytes = std::fs::read(&path).ok()?;
        if !bytes.is_empty() {
            for entry in bytes.split(|&b| b == 0) {
                if let Some(val) = entry.strip_prefix(b"MID_CARD_ID=") {
                    let s = String::from_utf8_lossy(val).trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
            return None;
        }
        if attempt < 3 {
            thread::sleep(Duration::from_millis(5));
        }
    }
    None
}

fn probe_external_direct_session(
    console_session_id: &str,
    expected_card_id: Option<&str>,
) -> SessionState {
    #[cfg(target_os = "linux")]
    {
        let Some(pid) = parse_direct_pid(console_session_id) else {
            return SessionState::NotFound;
        };
        if !linux_pid_is_alive_non_zombie(pid) {
            return SessionState::NotFound;
        }
        let Some(found_card_id) = linux_pid_card_id(pid) else {
            return SessionState::NotFound;
        };
        match expected_card_id {
            Some(expected) if found_card_id == expected => SessionState::Running,
            Some(_) => SessionState::NotFound,
            None => SessionState::Running,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (console_session_id, expected_card_id);
        SessionState::NotFound
    }
}

fn terminate_external_direct_session(
    console_session_id: &str,
    expected_card_id: Option<&str>,
) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Some(pid) = parse_direct_pid(console_session_id) else {
            return true;
        };
        if !linux_pid_is_alive_non_zombie(pid) {
            return true;
        }
        let Some(found_card_id) = linux_pid_card_id(pid) else {
            return false;
        };
        if let Some(expected) = expected_card_id
            && found_card_id != expected
        {
            return false;
        }
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for _ in 0..25 {
            if !linux_pid_is_alive_non_zombie(pid) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // Escalate to SIGKILL if the process ignored SIGTERM and still belongs to this card.
        if linux_pid_is_alive_non_zombie(pid)
            && linux_pid_card_id(pid).is_some_and(|cid| {
                expected_card_id.is_none_or(|expected| cid == expected)
            })
        {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            for _ in 0..10 {
                if !linux_pid_is_alive_non_zombie(pid) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (console_session_id, expected_card_id);
        true
    }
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

fn make_reviewer_session_name(card_id: &str) -> String {
    let short: String = card_id
        .trim_start_matches("card-")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(17)
        .collect();
    sanitize_herdr_name(&format!("factory-qa-{short}"))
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

fn strip_machine_prefix(id: &str) -> &str {
    id.trim().rsplit('/').next().unwrap_or(id.trim())
}

fn is_current_process_inside_session(console_session_id: &str) -> bool {
    let Ok(self_tid) = std::env::var("HC_TERMINAL_ID") else {
        return false;
    };
    let self_tid = self_tid.trim();
    if self_tid.is_empty() {
        return false;
    }
    strip_machine_prefix(self_tid) == strip_machine_prefix(console_session_id)
}

#[allow(clippy::too_many_arguments)]
fn format_conflict_resolution_feedback(
    card: &Card,
    branch_name: &str,
    base_branch: &str,
    conflicting_files: &[String],
    conflict_detail: &str,
    auto_merge: bool,
    owner: &str,
    state_dir: &Path,
) -> String {
    let files_section = if conflicting_files.is_empty() {
        format!("Details: {conflict_detail}")
    } else {
        format!("Conflicting files: {}", conflicting_files.join(", "))
    };
    let post_submit_note = if auto_merge {
        format!(
            "Human approval is ALREADY queued — once your merge resolution passes verification, MidMngmnt will automatically merge `{branch_name}` into `{base_branch}` and mark this card DONE."
        )
    } else {
        "Once your merge resolution passes verification, this card will return to IN_REVIEW for human approval.".to_string()
    };
    let state_arg = state_dir.to_string_lossy();
    format!(
        "Target base branch `{base_branch}` has advanced and now conflicts with `{branch_name}`.\n\
         {files_section}\n\
         {post_submit_note}\n\n\
         Steps to resolve inside your worktree (`{}`):\n\
         1. Stay on branch `{branch_name}` (do NOT check out `{base_branch}` in the main repo).\n\
         2. Run `git merge {base_branch}`.\n\
         3. Resolve all merge conflicts carefully, preserving BOTH the new changes on `{base_branch}` AND this ticket's changes.\n\
         4. Run the project's build/test checks to verify everything compiles and passes.\n\
         5. Commit the merge resolution (`git add ... && git commit --no-edit`).\n\
         6. Re-submit via:\n\
            `mid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board review {} --actor \"agent:{owner}\" --summary \"Merged {base_branch} into {branch_name} and resolved conflicts\"`",
        card.effective_workdir(),
        card.host_id,
        card.id,
    )
}

fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        return "/".to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

fn path_component_count(normalized: &str) -> usize {
    normalized.split('/').filter(|c| !c.is_empty()).count()
}

fn path_basename(normalized: &str) -> Option<&str> {
    normalized
        .rsplit('/')
        .find(|seg| !seg.is_empty())
}

fn path_match_score(candidate: &str, target: &str) -> Option<usize> {
    let c = normalize_path_str(candidate);
    let t = normalize_path_str(target);
    if c.is_empty() || t.is_empty() {
        return None;
    }
    if c == t {
        return Some(10_000 + c.len());
    }
    let (shorter, longer) = if c.len() <= t.len() { (&c, &t) } else { (&t, &c) };
    if longer.starts_with(shorter.as_str())
        && longer.as_bytes().get(shorter.len()) == Some(&b'/')
        && path_component_count(shorter) >= 3
    {
        return Some(1_000 + shorter.len());
    }
    None
}

fn collect_pane_terminal_ids(node: &Value, out: &mut Vec<String>) {
    if let Some(tid) = node
        .get("content")
        .and_then(|c| c.get("terminal"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(strip_machine_prefix(tid).to_string());
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            collect_pane_terminal_ids(child, out);
        }
    }
}

/// Resolve the local `herdr.space` ID on `target_machine` (`None` = local core) from the
/// `herdr-app` core document (`doc.get { name: "herdr-app", on? }`) and live `terminal.list`
/// entries.
///
/// Preference order:
/// 1. Existing `herdr-app` space whose live terminal `cwd` or `folder` matches `preferred_paths`.
/// 2. Existing `herdr-app` space whose name (or live terminal `where` prefix) matches a preferred path basename.
/// 3. For the local machine, the space carrying MidMngmnt's own hosting terminal (`self_terminal_id`).
/// 4. First existing space in `herdr-app` on that machine.
/// 5. Any live terminal's `herdr.space` label on that machine.
/// 6. Deterministic fallback [`DEFAULT_HERDR_SPACE_ID`] (causes `herdr-app` to auto-create a space).
pub fn resolve_herdr_space_id_from_snapshot(
    doc_value: Option<&Value>,
    terminals: &[Value],
    target_machine: Option<&str>,
    preferred_paths: &[&str],
    self_terminal_id: Option<&str>,
) -> String {
    let target_machine = target_machine.map(str::trim).filter(|m| !m.is_empty());

    struct LiveTermInfo {
        local_id: String,
        cwd: String,
        space_label: Option<String>,
        where_space_name: Option<String>,
    }

    let mut live_terms: Vec<LiveTermInfo> = Vec::new();
    for t in terminals {
        if t.get("state").and_then(|v| v.as_str()).unwrap_or("live") != "live" {
            continue;
        }
        let Some(addr) = t.get("address").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let local_id = match target_machine {
            None => {
                if addr.contains('/') {
                    continue;
                }
                addr.to_string()
            }
            Some(m) => {
                let Some((prefix, rest)) = addr.split_once('/') else {
                    continue;
                };
                if prefix != m || rest.is_empty() {
                    continue;
                }
                rest.to_string()
            }
        };
        let cwd = t
            .get("foreground")
            .and_then(|f| f.get("cwd"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                t.get("cwd")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("")
            .to_string();
        let labels = t.get("labels").and_then(|v| v.as_object());
        let space_label = labels
            .and_then(|m| m.get(HERDR_SPACE_LABEL))
            .and_then(|v| v.as_str())
            .map(strip_machine_prefix)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let where_space_name = labels
            .and_then(|m| m.get("where"))
            .and_then(|v| v.as_str())
            .and_then(|w| w.split(" / ").next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        live_terms.push(LiveTermInfo {
            local_id,
            cwd,
            space_label,
            where_space_name,
        });
    }

    struct SpaceCandidate {
        id: String,
        name: String,
        folder: String,
        terminal_ids: Vec<String>,
    }

    let mut spaces: Vec<SpaceCandidate> = Vec::new();
    if let Some(arr) = doc_value
        .and_then(|v| v.get("spaces"))
        .and_then(|s| s.as_array())
    {
        for sp in arr {
            let Some(id) = sp
                .get("id")
                .and_then(|v| v.as_str())
                .map(strip_machine_prefix)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = sp
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let folder = sp
                .get("folder")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut terminal_ids = Vec::new();
            if let Some(tabs) = sp.get("tabs").and_then(|v| v.as_array()) {
                for tab in tabs {
                    if let Some(root) = tab.get("root") {
                        collect_pane_terminal_ids(root, &mut terminal_ids);
                    }
                }
            }
            spaces.push(SpaceCandidate {
                id: id.to_string(),
                name,
                folder,
                terminal_ids,
            });
        }
    }

    let cleaned_paths: Vec<String> = preferred_paths
        .iter()
        .map(|p| normalize_path_str(p))
        .filter(|p| !p.is_empty())
        .collect();

    if !spaces.is_empty() {
        // 1. Best path match against live terminals in each space or space.folder.
        let mut best_match: Option<(usize, usize, &str)> = None; // (path_priority_inv, score, space_id)
        for (path_idx, target) in cleaned_paths.iter().enumerate() {
            let prio = cleaned_paths.len().saturating_sub(path_idx);
            for sp in &spaces {
                let mut sp_best: Option<usize> = path_match_score(&sp.folder, target);
                for lt in &live_terms {
                    let in_space = lt.space_label.as_deref() == Some(sp.id.as_str())
                        || sp.terminal_ids.iter().any(|tid| tid == &lt.local_id);
                    if in_space && let Some(sc) = path_match_score(&lt.cwd, target) {
                        sp_best = Some(sp_best.map_or(sc, |prev| prev.max(sc)));
                    }
                }
                if let Some(sc) = sp_best {
                    let candidate = (prio, sc, sp.id.as_str());
                    if best_match.is_none_or(|b| (candidate.0, candidate.1) > (b.0, b.1)) {
                        best_match = Some(candidate);
                    }
                }
            }
        }
        if let Some((_, _, sid)) = best_match {
            return sid.to_string();
        }

        // 2. Match space display name or live terminal `where` prefix against preferred path basename.
        for target in &cleaned_paths {
            let Some(base) = path_basename(target) else {
                continue;
            };
            for sp in &spaces {
                if !sp.name.is_empty() && sp.name.eq_ignore_ascii_case(base) {
                    return sp.id.clone();
                }
                for lt in &live_terms {
                    let in_space = lt.space_label.as_deref() == Some(sp.id.as_str())
                        || sp.terminal_ids.iter().any(|tid| tid == &lt.local_id);
                    if in_space
                        && lt
                            .where_space_name
                            .as_deref()
                            .is_some_and(|w| w.eq_ignore_ascii_case(base))
                    {
                        return sp.id.clone();
                    }
                }
            }
        }

        // 3. On the local machine, prefer MidMngmnt's own hosting terminal's space if known.
        if target_machine.is_none()
            && let Some(self_tid) = self_terminal_id
                .map(strip_machine_prefix)
                .filter(|s| !s.is_empty())
            && let Some(lt) = live_terms.iter().find(|t| t.local_id == self_tid)
            && let Some(sid) = lt.space_label.as_deref()
            && spaces.iter().any(|sp| sp.id == sid)
        {
            return sid.to_string();
        }

        // 4. First existing space on the target machine.
        return spaces[0].id.clone();
    }

    // 5. Fallback when `doc.get` had no spaces: reuse any live terminal's `herdr.space` label.
    let mut best_term_space: Option<(usize, &str)> = None;
    for lt in &live_terms {
        let Some(sid) = lt.space_label.as_deref() else {
            continue;
        };
        let score = cleaned_paths
            .iter()
            .filter_map(|p| path_match_score(&lt.cwd, p))
            .max()
            .unwrap_or(0);
        if best_term_space.is_none_or(|(best_sc, _)| score > best_sc) {
            best_term_space = Some((score, sid));
        }
    }
    if let Some((_, sid)) = best_term_space {
        return sid.to_string();
    }

    // 6. Deterministic fallback ID so herdr-app auto-creates one clean shared space.
    DEFAULT_HERDR_SPACE_ID.to_string()
}
