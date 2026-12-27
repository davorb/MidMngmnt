use crate::model::{AgentSession, AgentSource, AgentState, HostInfo, SendOutcome, TerminalSnapshot};
use anyhow::{Result, anyhow};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use tracing::debug;

/// Stable ID prefix for all Antigravity swarm worker sessions.
pub const SWARM_ID_PREFIX: &str = "ag-swarm/";

/// Environment variable overriding/prepending Antigravity brain directories
/// (supports platform path list separator, e.g. `:` on Unix).
pub const ENV_AG_BRAIN_DIR: &str = "MID_AG_BRAIN_DIR";

/// Environment variable allowing stale (> 6h) swarms to remain visible when set to `1`/`true`.
pub const ENV_AG_INCLUDE_STALE: &str = "MID_AG_INCLUDE_STALE";

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const DEFAULT_STALE_AFTER: Duration = Duration::from_secs(6 * 60 * 60);
const TRANSCRIPT_TAIL_MAX_BYTES: u64 = 96 * 1024;
const FEED_MAX_COLS: usize = 88;
const FEED_BOX_INNER_WIDTH: usize = 84;
const FEED_VIEWPORT_ROWS: usize = 24;

const READ_ONLY_SEND_MSG: &str =
    "Antigravity swarm workers are observed read-only from MidMngmnt; steer via coordinator chat.";
const READ_ONLY_INTERRUPT_MSG: &str =
    "Antigravity swarm workers are observed read-only from MidMngmnt; manage lifecycle via coordinator chat.";

/// Returns `true` if `terminal_id` belongs to an Antigravity swarm worker.
pub fn is_swarm_agent_id(terminal_id: &str) -> bool {
    terminal_id.starts_with(SWARM_ID_PREFIX)
}

/// Returns `true` if `host_name` identifies an Antigravity swarm pod.
pub fn is_swarm_host_name(host_name: &str) -> bool {
    host_name.starts_with("swarm:") || host_name == "ag-swarm"
}

/// Configuration for read-only discovery of local Antigravity swarms.
#[derive(Debug, Clone)]
pub struct AntigravitySwarmConfig {
    /// Brain directories to scan for `<conv-id>/.system_generated/swarm/`.
    pub brain_dirs: Vec<PathBuf>,
    /// Minimum time between disk re-scans (default: 1.0s).
    pub poll_interval: Duration,
    /// Swarms whose files have not been modified within this window are hidden
    /// unless `include_stale` is `true` or the swarm was added via `explicit_swarm_dirs`.
    pub stale_after: Duration,
    /// When `true`, include swarms older than `stale_after`.
    pub include_stale: bool,
    /// When `true` (default), include the swarm's `coordinator` alongside workers.
    pub include_coordinator: bool,
    /// Explicit swarm directories (either `<brain>/<id>/.system_generated/swarm` or `<brain>/<id>`)
    /// to observe directly regardless of `brain_dirs` or `stale_after`.
    pub explicit_swarm_dirs: Vec<PathBuf>,
}

impl Default for AntigravitySwarmConfig {
    fn default() -> Self {
        let include_stale = std::env::var(ENV_AG_INCLUDE_STALE)
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self {
            brain_dirs: default_brain_dirs(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            stale_after: DEFAULT_STALE_AFTER,
            include_stale,
            include_coordinator: true,
            explicit_swarm_dirs: Vec::new(),
        }
    }
}

impl AntigravitySwarmConfig {
    /// Build a config targeting specific brain directories (ideal for isolated tests or CLI flags).
    pub fn for_brain_dirs(brain_dirs: Vec<PathBuf>) -> Self {
        Self {
            brain_dirs,
            poll_interval: DEFAULT_POLL_INTERVAL,
            stale_after: DEFAULT_STALE_AFTER,
            include_stale: false,
            include_coordinator: true,
            explicit_swarm_dirs: Vec::new(),
        }
    }

    /// Build a config directly targeting specific swarm directories (read-only).
    pub fn for_explicit_swarm_dirs(explicit_swarm_dirs: Vec<PathBuf>) -> Self {
        Self {
            brain_dirs: Vec::new(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            stale_after: DEFAULT_STALE_AFTER,
            include_stale: true,
            include_coordinator: true,
            explicit_swarm_dirs,
        }
    }
}

/// Resolve default Antigravity brain directories:
/// `$MID_AG_BRAIN_DIR` (if set), `~/.gemini/antigravity-cli/brain`, and `~/.gemini/antigravity/brain`.
pub fn default_brain_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    if let Some(raw) = std::env::var_os(ENV_AG_BRAIN_DIR) {
        for p in std::env::split_paths(&raw) {
            if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
    }

    if let Some(home) = user_home_dir() {
        for rel in [
            ".gemini/antigravity-cli/brain",
            ".gemini/antigravity/brain",
        ] {
            let candidate = home.join(rel);
            if seen.insert(candidate.clone()) {
                dirs.push(candidate);
            }
        }
    }

    dirs
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
}

/// Fast, cached, mtime-aware read-only monitor for local Antigravity swarms.
pub struct AntigravitySwarmMonitor {
    config: AntigravitySwarmConfig,
    inner: Mutex<MonitorState>,
}

#[derive(Default)]
struct MonitorState {
    last_scan: Option<Instant>,
    swarm_cache: HashMap<PathBuf, CachedSwarm>,
    hosts: Vec<HostInfo>,
    sessions: Vec<AgentSession>,
    workers: HashMap<String, WorkerLookup>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SwarmFingerprint {
    swarm_json: Option<FileStamp>,
    members_json: Option<FileStamp>,
    plan_json: Option<FileStamp>,
    board_jsonl: Option<FileStamp>,
}

impl SwarmFingerprint {
    fn capture(swarm_dir: &Path) -> Self {
        Self {
            swarm_json: file_stamp(&swarm_dir.join("swarm.json")),
            members_json: file_stamp(&swarm_dir.join("members.json")),
            plan_json: file_stamp(&swarm_dir.join("plan.json")),
            board_jsonl: file_stamp(&swarm_dir.join("board.jsonl")),
        }
    }

    fn latest_mtime(&self, fallback_dir: &Path) -> Option<SystemTime> {
        [
            &self.swarm_json,
            &self.members_json,
            &self.plan_json,
            &self.board_jsonl,
        ]
        .into_iter()
        .filter_map(|s| s.as_ref().and_then(|st| st.modified))
        .max()
        .or_else(|| fs::metadata(fallback_dir).ok().and_then(|m| m.modified().ok()))
    }
}

#[derive(Debug, Clone)]
struct CachedSwarm {
    fingerprint: SwarmFingerprint,
    parsed: ParsedSwarm,
}

#[derive(Debug, Clone)]
struct ParsedSwarm {
    swarm_dir: PathBuf,
    brain_root: Option<PathBuf>,
    swarm_id: String,
    short_id: String,
    title: String,
    created_at: String,
    latest_mtime: Option<SystemTime>,
    plan: RawPlanFile,
    members: Vec<ParsedMember>,
    board_posts: Vec<RawBoardPost>,
}

#[derive(Debug, Clone)]
struct ParsedMember {
    name: String,
    codename: String,
    conversation_id: String,
    role: String,
    model: String,
    workspace_mode: String,
    state: AgentState,
    raw_status: String,
    blocked_kind: Option<String>,
    turn: u64,
    last_read_seq: u64,
}

#[derive(Debug, Clone)]
struct WorkerLookup {
    swarm_dir: PathBuf,
    brain_root: Option<PathBuf>,
    short_id: String,
    swarm_title: String,
    host_name: String,
    worker_name: String,
    codename: String,
    conversation_id: String,
    role: String,
    model: String,
    workspace_mode: String,
    state: AgentState,
    raw_status: String,
    task: Option<String>,
    thread_title: Option<String>,
    goal_line: Option<String>,
    turn: u64,
}

// --- Raw On-Disk Antigravity Swarm JSON Schemas (Read-Only) ---

#[derive(Debug, Default, Clone, Deserialize)]
struct RawSwarmMeta {
    #[serde(default)]
    swarm_id: String,
    #[serde(default)]
    created_at: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawMembersFile {
    #[serde(default)]
    title: String,
    #[serde(default)]
    members: BTreeMap<String, RawMember>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawMember {
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    desired_state: String,
    #[serde(default)]
    desired_model: String,
    #[serde(default)]
    applied_model: String,
    #[serde(default)]
    workspace_mode: String,
    #[serde(default)]
    phase: String,
    #[serde(default)]
    wake_mode: String,
    #[serde(default)]
    last_read_seq: u64,
    #[serde(default)]
    last_park_blocked_seq: u64,
    #[serde(default)]
    killed: bool,
    #[serde(default)]
    model: String,
    #[serde(default)]
    state: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawPlanFile {
    #[serde(default)]
    goal: RawPlanGoal,
    #[serde(default)]
    tasks: BTreeMap<String, String>,
    #[serde(default)]
    threads: Vec<RawPlanThread>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawPlanGoal {
    #[serde(default)]
    title: String,
    #[serde(default)]
    line: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawPlanThread {
    #[serde(default)]
    title: String,
    #[serde(default)]
    tasks: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawBoardPost {
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    time: String,
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawTranscriptStep {
    #[serde(default)]
    step_index: u64,
    #[serde(default)]
    source: String,
    #[serde(rename = "type", default)]
    step_type: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    thinking: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    exit_code: Option<i64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    tool_calls: Vec<RawToolCall>,
}

#[derive(Debug, Default, Deserialize)]
struct RawToolCall {
    #[serde(default)]
    name: String,
}

impl AntigravitySwarmMonitor {
    /// Create a monitor with explicit configuration.
    pub fn new(config: AntigravitySwarmConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(MonitorState::default()),
        }
    }

    /// Create a monitor using default Antigravity brain directories.
    pub fn with_defaults() -> Self {
        Self::new(AntigravitySwarmConfig::default())
    }

    /// Access the active configuration.
    pub fn config(&self) -> &AntigravitySwarmConfig {
        &self.config
    }

    /// Force an immediate disk check (still respecting per-file mtime cache).
    pub fn force_refresh(&self) {
        let mut guard = self.inner.lock().unwrap();
        self.refresh_locked(&mut guard);
    }

    /// Poll active swarm hosts and worker sessions (throttled to `config.poll_interval`).
    pub fn poll(&self) -> (Vec<HostInfo>, Vec<AgentSession>) {
        let mut guard = self.inner.lock().unwrap();
        self.maybe_refresh_locked(&mut guard);
        (guard.hosts.clone(), guard.sessions.clone())
    }

    /// Return active Antigravity swarm pods as `HostInfo` entries.
    pub fn hosts(&self) -> Vec<HostInfo> {
        let mut guard = self.inner.lock().unwrap();
        self.maybe_refresh_locked(&mut guard);
        guard.hosts.clone()
    }

    /// Return active Antigravity swarm workers as `AgentSession` entries.
    pub fn sessions(&self) -> Vec<AgentSession> {
        let mut guard = self.inner.lock().unwrap();
        self.maybe_refresh_locked(&mut guard);
        guard.sessions.clone()
    }

    /// Return the current count of discovered active Antigravity swarm workers.
    pub fn agent_count(&self) -> usize {
        let mut guard = self.inner.lock().unwrap();
        self.maybe_refresh_locked(&mut guard);
        guard.sessions.len()
    }

    /// Format a live ANSI-colored inspection feed for a discovered Antigravity swarm worker.
    pub fn read_worker_feed(&self, id: &str, lines: usize) -> Result<TerminalSnapshot> {
        let (lookup, board_posts) = {
            let mut guard = self.inner.lock().unwrap();
            self.maybe_refresh_locked(&mut guard);
            let lookup = guard
                .workers
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow!("Antigravity swarm worker '{id}' not found"))?;
            let posts = guard
                .swarm_cache
                .get(&lookup.swarm_dir)
                .map(|c| c.parsed.board_posts.clone())
                .unwrap_or_default();
            (lookup, posts)
        };

        let transcript_steps = read_worker_transcript_tail(
            lookup.brain_root.as_deref(),
            &lookup.conversation_id,
            8,
        );
        let text = format_worker_feed(&lookup, &board_posts, &transcript_steps, lines);

        Ok(TerminalSnapshot {
            terminal_id: id.to_string(),
            text,
            complete: true,
            how: "ag-swarm-feed".to_string(),
        })
    }

    /// Antigravity swarm workers are strictly observed read-only (no undocumented IPC or state mutation).
    pub fn send_to_worker(&self, id: &str, _text: &str, _force: bool) -> Result<SendOutcome> {
        let mut guard = self.inner.lock().unwrap();
        self.maybe_refresh_locked(&mut guard);
        let lookup = guard
            .workers
            .get(id)
            .ok_or_else(|| anyhow!("Antigravity swarm worker '{id}' not found"))?;
        Ok(SendOutcome {
            terminal_id: id.to_string(),
            accepted: false,
            turn: lookup.turn,
            status: Some(lookup.raw_status.clone()),
            message: READ_ONLY_SEND_MSG.to_string(),
        })
    }

    /// Read-only response for interrupt requests targeting an Antigravity swarm worker.
    pub fn interrupt_worker(&self, id: &str) -> Result<String> {
        let mut guard = self.inner.lock().unwrap();
        self.maybe_refresh_locked(&mut guard);
        if !guard.workers.contains_key(id) {
            return Err(anyhow!("Antigravity swarm worker '{id}' not found"));
        }
        Ok(READ_ONLY_INTERRUPT_MSG.to_string())
    }

    fn maybe_refresh_locked(&self, state: &mut MonitorState) {
        let should_scan = match state.last_scan {
            None => true,
            Some(prev) => prev.elapsed() >= self.config.poll_interval,
        };
        if should_scan {
            self.refresh_locked(state);
        }
    }

    fn refresh_locked(&self, state: &mut MonitorState) {
        state.last_scan = Some(Instant::now());

        let candidates = self.discover_candidate_swarm_dirs();
        let now = SystemTime::now();
        let mut seen_dirs: HashSet<PathBuf> = HashSet::with_capacity(candidates.len());
        let mut active_swarms: Vec<ParsedSwarm> = Vec::new();

        for (swarm_dir, brain_root, is_explicit) in candidates {
            if !seen_dirs.insert(swarm_dir.clone()) {
                continue;
            }
            let fp = SwarmFingerprint::capture(&swarm_dir);
            if fp.members_json.is_none() && fp.swarm_json.is_none() && fp.board_jsonl.is_none() {
                continue;
            }

            // Skip stale swarms unless explicitly requested or `include_stale` is enabled.
            if !is_explicit
                && !self.config.include_stale
                && let Some(mtime) = fp.latest_mtime(&swarm_dir)
                && let Ok(age) = now.duration_since(mtime)
                && age > self.config.stale_after
            {
                continue;
            }

            let needs_parse = state
                .swarm_cache
                .get(&swarm_dir)
                .is_none_or(|cached| cached.fingerprint != fp);

            if needs_parse {
                match parse_swarm_dir(
                    &swarm_dir,
                    brain_root,
                    &fp,
                    self.config.include_coordinator,
                ) {
                    Ok(Some(parsed)) => {
                        state.swarm_cache.insert(
                            swarm_dir.clone(),
                            CachedSwarm {
                                fingerprint: fp,
                                parsed: parsed.clone(),
                            },
                        );
                        active_swarms.push(parsed);
                    }
                    Ok(None) => {
                        state.swarm_cache.remove(&swarm_dir);
                    }
                    Err(err) => {
                        debug!("Skipping unreadable swarm dir {}: {err}", swarm_dir.display());
                    }
                }
            } else if let Some(cached) = state.swarm_cache.get(&swarm_dir) {
                active_swarms.push(cached.parsed.clone());
            }
        }

        // Evict disappeared directories from cache.
        state.swarm_cache.retain(|k, _| seen_dirs.contains(k));

        // Prioritize swarms with actively working members, then most recently modified.
        active_swarms.sort_by(|a, b| {
            let a_working = a.members.iter().any(|m| m.state == AgentState::Working);
            let b_working = b.members.iter().any(|m| m.state == AgentState::Working);
            b_working
                .cmp(&a_working)
                .then_with(|| b.latest_mtime.cmp(&a.latest_mtime))
                .then_with(|| a.swarm_id.cmp(&b.swarm_id))
        });

        let mut hosts = Vec::with_capacity(active_swarms.len());
        let mut sessions = Vec::new();
        let mut workers = HashMap::new();
        let mut used_host_names: HashSet<String> = HashSet::new();
        let mut next_num = 1usize;

        for swarm in &active_swarms {
            if swarm.members.is_empty() {
                continue;
            }

            let base_host = format_swarm_host_name(&swarm.title);
            let host_name = if used_host_names.insert(base_host.clone()) {
                base_host
            } else {
                let disambig = format!("{base_host}-{}", &swarm.short_id[..swarm.short_id.len().min(4)]);
                used_host_names.insert(disambig.clone());
                disambig
            };

            let effective_title = if swarm.title.trim().is_empty() {
                format!("Swarm {}", swarm.short_id)
            } else {
                swarm.title.clone()
            };

            hosts.push(HostInfo {
                name: host_name.clone(),
                is_local: true,
                connected: true,
                agent_count: swarm.members.len(),
            });

            for member in &swarm.members {
                let id = format!("{SWARM_ID_PREFIX}{}/{}", swarm.short_id, member.name);
                let task = swarm
                    .plan
                    .tasks
                    .get(&member.name)
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty());
                let thread_title = swarm
                    .plan
                    .threads
                    .iter()
                    .find(|th| th.tasks.iter().any(|t| t == &member.name))
                    .map(|th| th.title.clone())
                    .filter(|t| !t.is_empty());
                let goal_line = (!swarm.plan.goal.line.trim().is_empty())
                    .then(|| swarm.plan.goal.line.trim().to_string())
                    .or_else(|| {
                        (!swarm.plan.goal.title.trim().is_empty())
                            .then(|| swarm.plan.goal.title.trim().to_string())
                    });

                let status_msg = derive_status_message(
                    member,
                    task.as_deref(),
                    goal_line.as_deref(),
                    &swarm.board_posts,
                );

                let cwd = swarm
                    .brain_root
                    .as_ref()
                    .filter(|_| !member.conversation_id.is_empty())
                    .map(|root| root.join(&member.conversation_id).display().to_string())
                    .unwrap_or_else(|| format!("{SWARM_ID_PREFIX}{}", swarm.short_id));

                let mut labels = BTreeMap::new();
                labels.insert("source".to_string(), "antigravity-swarm".to_string());
                labels.insert("swarm_id".to_string(), swarm.swarm_id.clone());
                labels.insert("swarm_title".to_string(), effective_title.clone());
                labels.insert("role".to_string(), member.role.clone());
                labels.insert("model".to_string(), member.model.clone());
                if !member.conversation_id.is_empty() {
                    labels.insert("conversation_id".to_string(), member.conversation_id.clone());
                }
                if !member.workspace_mode.is_empty() {
                    labels.insert("workspace_mode".to_string(), member.workspace_mode.clone());
                }
                if !swarm.created_at.is_empty() {
                    labels.insert("created_at".to_string(), swarm.created_at.clone());
                }

                let seed = id
                    .bytes()
                    .fold(29u32, |acc, b| acc.wrapping_mul(37).wrapping_add(b as u32));

                let agent_number = next_num;
                next_num += 1;

                sessions.push(AgentSession {
                    id: id.clone(),
                    host: host_name.clone(),
                    is_local_host: true,
                    agent_number,
                    codename: member.codename.clone(),
                    display_name: AgentSession::format_display_name(agent_number, &member.codename),
                    state: member.state,
                    raw_status: Some(member.raw_status.clone()),
                    status_msg,
                    blocked_kind: member.blocked_kind.clone(),
                    progress: None,
                    cwd,
                    foreground_app: member.model.clone(),
                    title: format!("{} [{}] // {}", member.codename, member.role, effective_title),
                    turn: member.turn,
                    cubicle_slot: usize::MAX,
                    labels,
                    appearance_seed: seed,
                    source: AgentSource::AntigravitySwarm {
                        swarm_title: effective_title.clone(),
                        conversation_id: member.conversation_id.clone(),
                        model: member.model.clone(),
                    },
                });

                workers.insert(
                    id,
                    WorkerLookup {
                        swarm_dir: swarm.swarm_dir.clone(),
                        brain_root: swarm.brain_root.clone(),
                        short_id: swarm.short_id.clone(),
                        swarm_title: effective_title.clone(),
                        host_name: host_name.clone(),
                        worker_name: member.name.clone(),
                        codename: member.codename.clone(),
                        conversation_id: member.conversation_id.clone(),
                        role: member.role.clone(),
                        model: member.model.clone(),
                        workspace_mode: member.workspace_mode.clone(),
                        state: member.state,
                        raw_status: member.raw_status.clone(),
                        task,
                        thread_title,
                        goal_line,
                        turn: member.turn,
                    },
                );
            }
        }

        state.hosts = hosts;
        state.sessions = sessions;
        state.workers = workers;
    }

    /// Return `(swarm_dir, brain_root, is_explicit)` tuples for candidate swarm directories.
    fn discover_candidate_swarm_dirs(&self) -> Vec<(PathBuf, Option<PathBuf>, bool)> {
        let mut results = Vec::new();

        for explicit in &self.config.explicit_swarm_dirs {
            if let Some((swarm_dir, brain_root)) = resolve_explicit_swarm_dir(explicit) {
                results.push((swarm_dir, brain_root, true));
            }
        }

        for brain_dir in &self.config.brain_dirs {
            if !brain_dir.is_dir() {
                continue;
            }

            // Support pointing MID_AG_BRAIN_DIR directly at a single conversation brain directory.
            let direct_swarm = brain_dir.join(".system_generated").join("swarm");
            if direct_swarm.is_dir() {
                let brain_root = brain_dir.parent().map(Path::to_path_buf);
                results.push((direct_swarm, brain_root, false));
                continue;
            }

            let Ok(entries) = fs::read_dir(brain_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let swarm_dir = path.join(".system_generated").join("swarm");
                if swarm_dir.is_dir() {
                    results.push((swarm_dir, Some(brain_dir.clone()), false));
                }
            }
        }

        results
    }
}

fn resolve_explicit_swarm_dir(path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    if !path.is_dir() {
        return None;
    }
    let nested = path.join(".system_generated").join("swarm");
    if nested.is_dir() {
        let brain_root = path.parent().map(Path::to_path_buf);
        return Some((nested, brain_root));
    }
    // Path already points at `.../<conv-id>/.system_generated/swarm`
    let brain_root = path
        .parent()
        .and_then(|sys| sys.parent())
        .and_then(|conv| conv.parent())
        .map(Path::to_path_buf);
    Some((path.to_path_buf(), brain_root))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn parse_swarm_dir(
    swarm_dir: &Path,
    brain_root: Option<PathBuf>,
    fp: &SwarmFingerprint,
    include_coordinator: bool,
) -> Result<Option<ParsedSwarm>> {
    let meta: RawSwarmMeta = read_json_optional(&swarm_dir.join("swarm.json")).unwrap_or_default();
    let members_file: RawMembersFile =
        read_json_optional(&swarm_dir.join("members.json")).unwrap_or_default();
    let plan: RawPlanFile = read_json_optional(&swarm_dir.join("plan.json")).unwrap_or_default();
    let board_posts = read_board_jsonl(&swarm_dir.join("board.jsonl"));

    // Derive swarm ID from `swarm.json`, falling back to parent `<conv-id>` directory name.
    let swarm_id = if !meta.swarm_id.trim().is_empty() {
        meta.swarm_id.trim().to_string()
    } else {
        swarm_dir
            .parent()
            .and_then(|sys| sys.parent())
            .and_then(|conv| conv.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("swarm")
            .to_string()
    };
    let short_id = short_id_prefix(&swarm_id);

    let title = if !members_file.title.trim().is_empty() {
        members_file.title.trim().to_string()
    } else if !plan.goal.title.trim().is_empty() {
        plan.goal.title.trim().to_string()
    } else {
        String::new()
    };

    let mut members = Vec::new();
    for (name, raw) in &members_file.members {
        if is_member_killed(raw) {
            continue;
        }
        let role = if raw.role.trim().is_empty() {
            if name == "coordinator" {
                "coordinator".to_string()
            } else {
                "worker".to_string()
            }
        } else {
            raw.role.trim().to_ascii_lowercase()
        };
        if !include_coordinator && role == "coordinator" {
            continue;
        }

        let (state, raw_status, blocked_kind) = classify_member_state(name, raw, &board_posts);
        let model = pick_member_model(raw);
        let codename = name
            .trim()
            .to_ascii_uppercase()
            .replace(['-', ' ', '.'], "_");
        let post_count = board_posts.iter().filter(|p| p.agent == *name).count() as u64;
        let turn = raw.last_read_seq.max(post_count);

        members.push(ParsedMember {
            name: name.clone(),
            codename,
            conversation_id: raw.conversation_id.clone(),
            role,
            model,
            workspace_mode: raw.workspace_mode.clone(),
            state,
            raw_status,
            blocked_kind,
            turn,
            last_read_seq: raw.last_read_seq,
        });
    }

    if members.is_empty() {
        return Ok(None);
    }

    // Deterministic order: coordinator first (if present), then active working members, then alphabetical.
    members.sort_by(|a, b| {
        let a_coord = a.role == "coordinator";
        let b_coord = b.role == "coordinator";
        b_coord
            .cmp(&a_coord)
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(Some(ParsedSwarm {
        swarm_dir: swarm_dir.to_path_buf(),
        brain_root,
        swarm_id,
        short_id,
        title,
        created_at: meta.created_at,
        latest_mtime: fp.latest_mtime(swarm_dir),
        plan,
        members,
        board_posts,
    }))
}

fn read_json_optional<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn read_board_jsonl(path: &Path) -> Vec<RawBoardPost> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<RawBoardPost>(line).ok())
        .collect()
}

fn is_member_killed(raw: &RawMember) -> bool {
    raw.killed
        || raw.phase.eq_ignore_ascii_case("KILLED")
        || raw.desired_state.eq_ignore_ascii_case("KILLED")
        || raw
            .state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("killed"))
}

fn pick_member_model(raw: &RawMember) -> String {
    for candidate in [&raw.model, &raw.applied_model, &raw.desired_model] {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "antigravity-worker".to_string()
}

fn classify_member_state(
    name: &str,
    raw: &RawMember,
    board_posts: &[RawBoardPost],
) -> (AgentState, String, Option<String>) {
    // 1. Explicit `state` field if present.
    if let Some(explicit) = raw.state.as_deref() {
        let lower = explicit.trim().to_ascii_lowercase();
        match lower.as_str() {
            "working" | "running" => return (AgentState::Working, "working".to_string(), None),
            "waiting" | "idle" => return (AgentState::Idle, "waiting".to_string(), None),
            "stopped" => return (AgentState::Idle, "stopped".to_string(), None),
            "stalled" | "blocked" | "error" | "quota" | "failed" => {
                return (AgentState::Blocked, lower.clone(), Some(lower));
            }
            _ => {}
        }
    }

    // 2. Hard failure / stall phases from `members.json`.
    let phase = raw.phase.trim().to_ascii_uppercase();
    match phase.as_str() {
        "ERROR" | "FAILED" => {
            return (
                AgentState::Blocked,
                "error".to_string(),
                Some("error".to_string()),
            );
        }
        "STALLED" | "BLOCKED" => {
            return (
                AgentState::Blocked,
                "stalled".to_string(),
                Some("stalled".to_string()),
            );
        }
        "QUOTA" | "QUOTA_EXCEEDED" => {
            return (
                AgentState::Blocked,
                "quota".to_string(),
                Some("quota".to_string()),
            );
        }
        _ => {}
    }

    if raw.last_park_blocked_seq > 0 && raw.last_park_blocked_seq >= raw.last_read_seq {
        return (
            AgentState::Blocked,
            "stalled".to_string(),
            Some("stalled".to_string()),
        );
    }

    // 3. Check if the member's own most recent board post explicitly flagged a quota/blocked tag.
    if let Some(last_own) = board_posts.iter().rev().find(|p| p.agent == name) {
        let kind_lower = last_own
            .kind
            .as_deref()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let trimmed = last_own.text.trim_start();
        if kind_lower == "quota" || trimmed.starts_with("[quota]") {
            return (
                AgentState::Blocked,
                "quota".to_string(),
                Some("quota".to_string()),
            );
        }
        if kind_lower == "error" || trimmed.starts_with("[blocked]") || trimmed.starts_with("[error]")
        {
            return (
                AgentState::Blocked,
                "blocked".to_string(),
                Some("blocked".to_string()),
            );
        }
    }

    if phase == "STOPPED" || phase == "IDLE" {
        return (AgentState::Idle, "stopped".to_string(), None);
    }

    let wake = raw.wake_mode.trim().to_ascii_lowercase();
    match wake.as_str() {
        "working" | "running" => (AgentState::Working, "working".to_string(), None),
        "mentions" | "all" | "waiting" | "parked" => {
            (AgentState::Idle, "waiting".to_string(), None)
        }
        "stalled" | "blocked" | "error" | "quota" => {
            (AgentState::Blocked, wake.clone(), Some(wake))
        }
        "" => {
            if raw.desired_state.eq_ignore_ascii_case("RUNNING") && phase == "RUNNING" {
                (AgentState::Working, "working".to_string(), None)
            } else {
                (AgentState::Idle, "waiting".to_string(), None)
            }
        }
        other => (AgentState::Idle, other.to_string(), None),
    }
}

fn short_id_prefix(swarm_id: &str) -> String {
    let trimmed = swarm_id.trim();
    if trimmed.is_empty() {
        return "swarm".to_string();
    }
    trimmed.chars().take(8).collect()
}

/// Format a clean, compact swarm host pod name (`"swarm:<short-title>"`, or `"ag-swarm"` if untitled).
pub fn format_swarm_host_name(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return "ag-swarm".to_string();
    }
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 22 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "ag-swarm".to_string()
    } else {
        format!("swarm:{slug}")
    }
}

fn derive_status_message(
    member: &ParsedMember,
    plan_task: Option<&str>,
    goal_line: Option<&str>,
    board_posts: &[RawBoardPost],
) -> String {
    if let Some(task) = plan_task {
        return truncate_chars(task, 96);
    }
    if member.role == "coordinator"
        && let Some(goal) = goal_line
    {
        return truncate_chars(goal, 96);
    }
    if let Some(post) = board_posts
        .iter()
        .rev()
        .find(|p| p.agent == member.name || post_mentions_member(&p.text, &member.name))
    {
        let summary = compact_post_summary(&post.text, 92);
        if !summary.is_empty() {
            return format!("#{} {}", post.seq, summary);
        }
    }
    format!(
        "Swarm {} ({}, seq #{})",
        member.role, member.raw_status, member.last_read_seq
    )
}

fn post_mentions_member(text: &str, member_name: &str) -> bool {
    if text.contains("@all") {
        return true;
    }
    let needle = format!("@{member_name}");
    let bytes = text.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find(&needle) {
        let start = search_from + rel;
        let end = start + needle.len();
        let valid_before = start == 0 || !is_ident_char(bytes[start - 1]);
        let valid_after = end >= bytes.len() || !is_ident_char(bytes[end]);
        if valid_before && valid_after {
            return true;
        }
        search_from = end;
    }
    false
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn compact_post_summary(text: &str, max_chars: usize) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    truncate_chars(first_line, max_chars)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars <= 3 {
        s.chars().take(max_chars).collect()
    } else {
        let mut out: String = s.chars().take(max_chars - 3).collect();
        out.push_str("...");
        out
    }
}

fn read_worker_transcript_tail(
    brain_root: Option<&Path>,
    conversation_id: &str,
    max_entries: usize,
) -> Option<Vec<RawTranscriptStep>> {
    let root = brain_root?;
    if conversation_id.trim().is_empty() {
        return None;
    }
    let path = root
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();

    let mut raw = String::new();
    if len > TRANSCRIPT_TAIL_MAX_BYTES {
        file.seek(SeekFrom::End(-(TRANSCRIPT_TAIL_MAX_BYTES as i64)))
            .ok()?;
        let mut buf = Vec::with_capacity(TRANSCRIPT_TAIL_MAX_BYTES as usize);
        file.read_to_end(&mut buf).ok()?;
        raw = String::from_utf8_lossy(&buf).into_owned();
        if let Some(nl) = raw.find('\n') {
            raw.drain(..=nl);
        }
    } else {
        file.read_to_string(&mut raw).ok()?;
    }

    let mut interesting = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(step) = serde_json::from_str::<RawTranscriptStep>(trimmed) else {
            continue;
        };
        let keep = step.step_type == "PLANNER_RESPONSE"
            || step.step_type == "USER_INPUT"
            || step.step_type == "ERROR"
            || step.exit_code.is_some_and(|code| code != 0);
        if keep {
            interesting.push(step);
        }
    }

    if interesting.len() > max_entries {
        interesting.drain(..interesting.len() - max_entries);
    }
    Some(interesting)
}

fn format_worker_feed(
    worker: &WorkerLookup,
    board_posts: &[RawBoardPost],
    transcript_steps: &Option<Vec<RawTranscriptStep>>,
    requested_lines: usize,
) -> String {
    let border_rgb = "\x1b[1;38;2;186;140;255m";
    let meta_rgb = "\x1b[38;2;180;200;220m";
    let section_rgb = "\x1b[1;38;2;115;215;255m";
    let dim = "\x1b[2m";
    let reset = "\x1b[0m";

    let (state_color, state_badge) = match worker.state {
        AgentState::Working => ("\x1b[1;38;2;105;240;155m", "[WORKING]"),
        AgentState::Blocked => ("\x1b[1;38;2;255;105;105m", "[BLOCKED]"),
        AgentState::Idle => ("\x1b[1;38;2;245;205;105m", "[WAITING]"),
    };

    let target_rows = requested_lines.clamp(16, FEED_VIEWPORT_ROWS);
    let mut out: Vec<String> = Vec::with_capacity(target_rows);

    // 1. Header box (5 rows, exact aligned width `FEED_BOX_INNER_WIDTH + 2` <= 88 cols).
    let top_label = truncate_chars(
        &format!(" ANTIGRAVITY SWARM // {} ", worker.codename),
        FEED_BOX_INNER_WIDTH.saturating_sub(2),
    );
    let top_dashes = FEED_BOX_INNER_WIDTH.saturating_sub(top_label.chars().count() + 1);
    out.push(format!(
        "{border_rgb}┌─{top_label}{}┐{reset}",
        "─".repeat(top_dashes)
    ));
    out.push(format_box_row(
        border_rgb,
        meta_rgb,
        &format!(
            " Swarm: {} ({})   Pod: {}",
            truncate_chars(&worker.swarm_title, 38),
            worker.short_id,
            truncate_chars(&worker.host_name, 24)
        ),
    ));
    let conv_short = if worker.conversation_id.is_empty() {
        "-".to_string()
    } else {
        short_id_prefix(&worker.conversation_id)
    };
    let ws_mode = if worker.workspace_mode.is_empty() {
        "inherit"
    } else {
        worker.workspace_mode.as_str()
    };
    out.push(format_box_row(
        border_rgb,
        meta_rgb,
        &format!(
            " Role: {:<11}  Model: {:<24}  Conv: {} ({})",
            worker.role,
            truncate_chars(&worker.model, 24),
            conv_short,
            truncate_chars(ws_mode, 10)
        ),
    ));
    let state_line = format!(
        " State: {state_badge:<10}  Raw: {:<10}  Seq/Turn: #{:<4}  Mode: observe-only",
        truncate_chars(&worker.raw_status, 10),
        worker.turn
    );
    out.push(format_box_row(border_rgb, state_color, &state_line));
    out.push(format!(
        "{border_rgb}└{}┘{reset}",
        "─".repeat(FEED_BOX_INNER_WIDTH)
    ));

    // 2. Assigned task / goal from plan.json (3 rows).
    out.push(String::new());
    let task_heading = if let Some(thread) = &worker.thread_title {
        let prefix = "▸ ASSIGNED TASK (plan.json) // ";
        let avail = FEED_MAX_COLS.saturating_sub(prefix.chars().count());
        format!("{prefix}{}", truncate_chars(thread, avail))
    } else {
        "▸ ASSIGNED TASK (plan.json)".to_string()
    };
    out.push(format!("{section_rgb}{task_heading}{reset}"));
    if let Some(task) = &worker.task {
        let clipped = compact_post_summary(task, FEED_MAX_COLS.saturating_sub(2));
        out.push(format!("  \x1b[38;2;230;245;235m{clipped}{reset}"));
    } else if let Some(goal) = &worker.goal_line {
        let clipped = compact_post_summary(goal, FEED_MAX_COLS.saturating_sub(2));
        out.push(format!("  \x1b[38;2;230;245;235m{clipped}{reset}"));
    } else {
        out.push(format!("  {dim}(no explicit plan.json task recorded){reset}"));
    }

    // 3. Recent board posts involving this worker (up to 4 posts so all 4 sections fit in 24 rows).
    out.push(String::new());
    out.push(format!("{section_rgb}▸ SWARM BOARD ACTIVITY (board.jsonl){reset}"));
    let relevant_posts: Vec<&RawBoardPost> = board_posts
        .iter()
        .filter(|p| p.agent == worker.worker_name || post_mentions_member(&p.text, &worker.worker_name))
        .collect();
    if relevant_posts.is_empty() {
        let msg = truncate_chars(
            &format!("(no board posts mentioning @{} yet)", worker.worker_name),
            FEED_MAX_COLS.saturating_sub(2),
        );
        out.push(format!("  {dim}{msg}{reset}"));
    } else {
        let start = relevant_posts.len().saturating_sub(4);
        for post in &relevant_posts[start..] {
            let hhmmss = extract_hms(&post.time);
            let tag = match post.kind.as_deref() {
                Some(k) if !k.is_empty() => format!(" [{k}]"),
                _ => String::new(),
            };
            let author_color = if post.agent == worker.worker_name {
                "\x1b[1;38;2;120;240;170m"
            } else {
                "\x1b[38;2;160;205;255m"
            };
            let seq_col = format!("#{:<3}", post.seq);
            let visible_prefix_len =
                2 + seq_col.chars().count() + 1 + hhmmss.chars().count() + 1
                    + post.agent.chars().count()
                    + tag.chars().count()
                    + 2;
            let avail = FEED_MAX_COLS.saturating_sub(visible_prefix_len);
            let summary = compact_post_summary(&post.text, avail);
            out.push(format!(
                "  \x1b[38;2;150;155;170m{seq_col} {hhmmss}{reset} {author_color}{}{reset}{dim}{tag}{reset}: {summary}",
                post.agent
            ));
        }
    }

    // 4. Live transcript tail (fills remaining rows cleanly up to `target_rows`, zero overflow).
    out.push(String::new());
    out.push(format!("{section_rgb}▸ LIVE TRANSCRIPT TAIL (transcript.jsonl){reset}"));
    let remaining_rows = target_rows.saturating_sub(out.len());
    match transcript_steps {
        Some(steps) if !steps.is_empty() && remaining_rows > 0 => {
            // Render newest steps first into exact row budget so header + plan never scroll off.
            let mut rendered_groups: Vec<Vec<String>> = Vec::new();
            let mut used_rows = 0usize;

            for step in steps.iter().rev() {
                if used_rows >= remaining_rows {
                    break;
                }
                let hhmmss = extract_hms(&step.created_at);
                let step_prefix = format!("  {hhmmss} step #{:<3} ", step.step_index);
                let prefix_chars = step_prefix.chars().count();
                let mut group = Vec::with_capacity(2);

                if step.step_type == "PLANNER_RESPONSE" {
                    let tools: Vec<&str> = step
                        .tool_calls
                        .iter()
                        .map(|tc| tc.name.as_str())
                        .filter(|n| !n.is_empty())
                        .collect();
                    let raw_tools = if tools.is_empty() {
                        "reply".to_string()
                    } else {
                        tools.join(", ")
                    };
                    let tok = step
                        .output_tokens
                        .map(|t| format!(" ({t} tok)"))
                        .unwrap_or_default();
                    let tools_avail = FEED_MAX_COLS
                        .saturating_sub(prefix_chars + "tools: ".len() + tok.chars().count());
                    let tools_str = truncate_chars(&raw_tools, tools_avail);
                    group.push(format!(
                        "  \x1b[38;2;140;150;165m{hhmmss} step #{:<3}{reset} \x1b[38;2;245;210;120mtools: {tools_str}{reset}{dim}{tok}{reset}",
                        step.step_index
                    ));
                    if !step.thinking.trim().is_empty() && used_rows + 2 <= remaining_rows {
                        let thought_avail = FEED_MAX_COLS.saturating_sub("    thought: ".len());
                        let thought = compact_post_summary(&step.thinking, thought_avail);
                        group.push(format!("    {dim}thought: {thought}{reset}"));
                    }
                } else if let Some(code) = step.exit_code
                    && code != 0
                {
                    let msg = truncate_chars(
                        &format!("command exited {code}"),
                        FEED_MAX_COLS.saturating_sub(prefix_chars),
                    );
                    group.push(format!(
                        "  \x1b[38;2;140;150;165m{hhmmss} step #{:<3}{reset} \x1b[1;38;2;255;110;110m{msg}{reset}",
                        step.step_index
                    ));
                } else {
                    let src_tag = format!("[{}] ", step.source);
                    let detail_avail =
                        FEED_MAX_COLS.saturating_sub(prefix_chars + src_tag.chars().count());
                    let detail = compact_post_summary(&step.content, detail_avail);
                    group.push(format!(
                        "  \x1b[38;2;140;150;165m{hhmmss} step #{:<3}{reset} {src_tag}{detail}",
                        step.step_index
                    ));
                }

                used_rows += group.len();
                rendered_groups.push(group);
            }

            for group in rendered_groups.into_iter().rev() {
                out.extend(group);
            }
        }
        Some(_) => {
            out.push(format!("  {dim}(transcript present; waiting for planner steps){reset}"));
        }
        None => {
            out.push(format!(
                "  {dim}(transcript not readable in current environment){reset}"
            ));
        }
    }

    out.truncate(target_rows);
    out.join("\n")
}

fn format_box_row(border_rgb: &str, text_rgb: &str, raw_text: &str) -> String {
    let reset = "\x1b[0m";
    let clipped = truncate_chars(raw_text, FEED_BOX_INNER_WIDTH);
    let pad = FEED_BOX_INNER_WIDTH.saturating_sub(clipped.chars().count());
    format!(
        "{border_rgb}│{reset}{text_rgb}{clipped}{}{reset}{border_rgb}│{reset}",
        " ".repeat(pad)
    )
}

fn extract_hms(timestamp: &str) -> String {
    let trimmed = timestamp.trim();
    if let Some((_, time_part)) = trimmed.split_once('T') {
        return time_part.chars().take(8).collect();
    }
    if let Some((_, time_part)) = trimmed.split_once(' ') {
        return time_part.chars().take(8).collect();
    }
    if trimmed.len() >= 8 {
        trimmed.chars().take(8).collect()
    } else {
        "--:--:--".to_string()
    }
}

/// Sample simulated Antigravity swarm pod for optional `--mock` demos when no real
/// Antigravity swarm is currently active on disk.
pub fn sample_mock_swarm_pod() -> (HostInfo, Vec<AgentSession>) {
    let host_name = "swarm:antigravity-demo".to_string();
    let swarm_title = "Antigravity Demo Swarm".to_string();
    let specs = [
        (
            "ag-swarm/demo0001/coordinator",
            "COORDINATOR",
            "coordinator",
            AgentState::Idle,
            "waiting",
            "Coordinating simulated Antigravity swarm workers",
            "gemini-4-neon-high",
            "demo-conv-coord",
            911u32,
        ),
        (
            "ag-swarm/demo0001/researcher",
            "RESEARCHER",
            "worker",
            AgentState::Working,
            "working",
            "Mapping swarm telemetry and ANSI feed pipelines",
            "gemini-4-neon-high",
            "demo-conv-researcher",
            912u32,
        ),
        (
            "ag-swarm/demo0001/verifier",
            "VERIFIER",
            "worker",
            AgentState::Idle,
            "waiting",
            "Standing by to verify swarm integration deliverables",
            "gemini-4-neon-high",
            "demo-conv-verifier",
            913u32,
        ),
    ];

    let mut sessions = Vec::with_capacity(specs.len());
    for (idx, (id, codename, role, state, raw_status, status_msg, model, conv_id, seed)) in
        specs.into_iter().enumerate()
    {
        let mut labels = BTreeMap::new();
        labels.insert("source".to_string(), "antigravity-swarm".to_string());
        labels.insert("role".to_string(), role.to_string());
        labels.insert("model".to_string(), model.to_string());
        labels.insert("mode".to_string(), "mock-fallback".to_string());
        let num = idx + 1;
        sessions.push(AgentSession {
            id: id.to_string(),
            host: host_name.clone(),
            is_local_host: true,
            agent_number: num,
            codename: codename.to_string(),
            display_name: AgentSession::format_display_name(num, codename),
            state,
            raw_status: Some(raw_status.to_string()),
            status_msg: status_msg.to_string(),
            blocked_kind: None,
            progress: None,
            cwd: "ag-swarm/demo0001".to_string(),
            foreground_app: model.to_string(),
            title: format!("{codename} [{role}] // {swarm_title}"),
            turn: 3,
            cubicle_slot: usize::MAX,
            labels,
            appearance_seed: seed,
            source: AgentSource::AntigravitySwarm {
                swarm_title: swarm_title.clone(),
                conversation_id: conv_id.to_string(),
                model: model.to_string(),
            },
        });
    }

    let host = HostInfo {
        name: host_name,
        is_local: true,
        connected: true,
        agent_count: sessions.len(),
    };
    (host, sessions)
}

/// Format an ANSI feed for a simulated fallback mock swarm worker.
pub fn read_mock_swarm_feed(id: &str, lines: usize) -> Result<TerminalSnapshot> {
    let (_, sessions) = sample_mock_swarm_pod();
    let session = sessions
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow!("Simulated Antigravity swarm worker '{id}' not found"))?;
    let role = session
        .labels
        .get("role")
        .cloned()
        .unwrap_or_else(|| "worker".to_string());
    let (swarm_title, conv_id, model) = session
        .swarm_info()
        .map(|(t, c, m)| (t.to_string(), c.to_string(), m.to_string()))
        .unwrap_or_else(|| ("Antigravity Demo Swarm".into(), String::new(), session.foreground_app.clone()));
    let lookup = WorkerLookup {
        swarm_dir: PathBuf::new(),
        brain_root: None,
        short_id: "demo0001".to_string(),
        swarm_title,
        host_name: session.host.clone(),
        worker_name: session.codename.to_ascii_lowercase(),
        codename: session.codename.clone(),
        conversation_id: conv_id,
        role,
        model,
        workspace_mode: "inherit".to_string(),
        state: session.state,
        raw_status: session.raw_status.unwrap_or_else(|| "waiting".to_string()),
        task: Some(session.status_msg.clone()),
        thread_title: Some("Simulated Antigravity Swarm Demo".to_string()),
        goal_line: Some("Showcase Antigravity Swarm Pods when no live swarm is active.".to_string()),
        turn: session.turn,
    };
    let sample_posts = vec![
        RawBoardPost {
            seq: 1,
            agent: "coordinator".to_string(),
            text: "@researcher @verifier Demo swarm active for MidMngmnt office preview.".to_string(),
            time: "2026-12-27 15:00:00".to_string(),
            kind: Some("brief".to_string()),
        },
        RawBoardPost {
            seq: 2,
            agent: "researcher".to_string(),
            text: "Streaming live ANSI task and board summaries into Swarm Pod.".to_string(),
            time: "2026-12-27 15:02:10".to_string(),
            kind: None,
        },
    ];
    let text = format_worker_feed(&lookup, &sample_posts, &None, lines);
    Ok(TerminalSnapshot {
        terminal_id: id.to_string(),
        text,
        complete: true,
        how: "ag-swarm-mock-feed".to_string(),
    })
}

/// Read-only `SendOutcome` helper for fallback mock swarm workers.
pub fn mock_swarm_read_only_send(id: &str) -> SendOutcome {
    SendOutcome {
        terminal_id: id.to_string(),
        accepted: false,
        turn: 3,
        status: Some("waiting".to_string()),
        message: READ_ONLY_SEND_MSG.to_string(),
    }
}

/// Read-only interrupt notice helper for fallback mock swarm workers.
pub fn mock_swarm_read_only_interrupt() -> String {
    READ_ONLY_INTERRUPT_MSG.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempBrainDir {
        path: PathBuf,
    }

    impl TempBrainDir {
        fn new(tag: &str) -> Self {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mid-core-ag-swarm-{tag}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp brain dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempBrainDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_synthetic_swarm(brain_root: &Path, swarm_id: &str, worker_conv_id: &str) -> PathBuf {
        let swarm_dir = brain_root
            .join(swarm_id)
            .join(".system_generated")
            .join("swarm");
        fs::create_dir_all(&swarm_dir).expect("create swarm dir");

        fs::write(
            swarm_dir.join("swarm.json"),
            format!(
                r#"{{"version":1,"backend":"local","swarm_id":"{swarm_id}","created_at":"2026-12-27T14:14:46Z"}}"#
            ),
        )
        .expect("write swarm.json");

        fs::write(
            swarm_dir.join("members.json"),
            format!(
                r#"{{
  "title": "Dynamic host cubicles & real terminal emulation",
  "members": {{
    "coordinator": {{
      "conversation_id": "{swarm_id}",
      "role": "coordinator",
      "desired_state": "RUNNING",
      "desired_model": "gemini-4-neon-high",
      "applied_model": "gemini-4-neon-high",
      "workspace_mode": "inherit",
      "phase": "RUNNING",
      "wake_mode": "mentions",
      "wait_since": 18,
      "last_read_seq": 18,
      "last_nudged_seq": 18,
      "last_park_blocked_seq": 0,
      "killed": false,
      "model": "gemini-4-neon-high"
    }},
    "swarm-discovery": {{
      "conversation_id": "{worker_conv_id}",
      "role": "worker",
      "desired_state": "RUNNING",
      "desired_model": "gemini-4-neon-high",
      "applied_model": "gemini-4-neon-high",
      "workspace_mode": "inherit",
      "phase": "RUNNING",
      "wake_mode": "working",
      "wait_since": 18,
      "last_read_seq": 18,
      "last_nudged_seq": 18,
      "last_park_blocked_seq": 0,
      "killed": false,
      "model": "gemini-4-neon-high"
    }},
    "monitor": {{
      "conversation_id": "07cd44c6-05a0-42fb-9f2a-d4cc0aedc44a",
      "role": "worker",
      "desired_state": "RUNNING",
      "desired_model": "gemini-4-neon-high",
      "applied_model": "gemini-4-neon-high",
      "workspace_mode": "inherit",
      "phase": "RUNNING",
      "wake_mode": "mentions",
      "wait_since": 18,
      "last_read_seq": 18,
      "last_nudged_seq": 18,
      "last_park_blocked_seq": 0,
      "killed": false,
      "model": "gemini-4-neon-high"
    }},
    "quota-worker": {{
      "conversation_id": "aaaa1111-0000-0000-0000-000000000001",
      "role": "worker",
      "desired_state": "RUNNING",
      "phase": "QUOTA_EXCEEDED",
      "wake_mode": "working",
      "last_read_seq": 15,
      "killed": false,
      "model": "gemini-4-neon-high"
    }},
    "host-layout": {{
      "conversation_id": "ded4d515-c1d6-48f9-a1de-f4ed18bd52f2",
      "role": "worker",
      "desired_state": "KILLED",
      "phase": "KILLED",
      "wake_mode": "working",
      "last_read_seq": 11,
      "killed": true,
      "model": "gemini-4-neon-high"
    }}
  }}
}}"#
            ),
        )
        .expect("write members.json");

        fs::write(
            swarm_dir.join("plan.json"),
            r#"{
  "goal": {
    "title": "Antigravity swarm subagents in MidMngmnt office",
    "line": "Discover live Antigravity swarm workers and render them in Swarm Pods."
  },
  "tasks": {
    "swarm-discovery": "Discover Antigravity swarm state & build CompositeAdapter in mid-core",
    "monitor": "Watch swarm health and break stalls"
  },
  "threads": [
    {
      "id": "t-ag-swarm",
      "title": "Antigravity swarm subagents",
      "goal": "Live Antigravity swarm workers appear in dedicated office pods.",
      "tasks": ["swarm-discovery"]
    }
  ]
}"#,
        )
        .expect("write plan.json");

        fs::write(
            swarm_dir.join("board.jsonl"),
            concat!(
                r#"{"seq":17,"agent":"coordinator","text":"[done] Phase 1 complete.","time":"2026-12-27 15:45:16"}"#,
                "\n",
                r#"{"seq":18,"agent":"coordinator","text":"@swarm-discovery You own Antigravity swarm discovery in mid-core.","time":"2026-12-27 15:46:08","kind":"brief"}"#,
                "\n"
            ),
        )
        .expect("write board.jsonl");

        // Write a realistic worker transcript.jsonl for `swarm-discovery`.
        let logs_dir = brain_root
            .join(worker_conv_id)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs_dir).expect("create logs dir");
        fs::write(
            logs_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-27T14:46:08Z","content":"Assigned brief #18"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-27T14:46:12Z","model":"gemini-4-neon-high","output_tokens":760,"thinking":"Inspecting swarm on-disk schema and conversations skill.","tool_calls":[{"name":"read_file"},{"name":"run_command"}]}"#,
                "\n"
            ),
        )
        .expect("write transcript.jsonl");

        swarm_dir
    }

    #[test]
    fn discovers_active_swarm_workers_excludes_killed_and_formats_ansi_feed() {
        let tmp = TempBrainDir::new("basic");
        write_synthetic_swarm(
            tmp.path(),
            "2df53732-96d5-41d0-af3f-43856a868e76",
            "51101faa-0251-4d4a-95aa-a09cf2f47bb2",
        );

        let monitor = AntigravitySwarmMonitor::new(AntigravitySwarmConfig::for_brain_dirs(vec![
            tmp.path().to_path_buf(),
        ]));
        let (hosts, sessions) = monitor.poll();

        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "swarm:dynamic-host-cubicles");
        assert!(hosts[0].is_local);
        assert!(hosts[0].connected);
        assert_eq!(hosts[0].agent_count, 4); // coordinator, monitor, quota-worker, swarm-discovery (host-layout excluded!)

        assert_eq!(sessions.len(), 4);
        assert!(
            sessions.iter().all(|s| s.codename != "HOST_LAYOUT"),
            "killed members must be excluded"
        );
        assert!(sessions.iter().all(|s| s.is_swarm()));
        assert!(sessions.iter().all(|s| s.host == "swarm:dynamic-host-cubicles"));
        assert!(sessions.iter().all(|s| s.is_local_host));

        let by_id: HashMap<&str, &AgentSession> =
            sessions.iter().map(|s| (s.id.as_str(), s)).collect();

        let discovery = by_id["ag-swarm/2df53732/swarm-discovery"];
        assert_eq!(discovery.codename, "SWARM_DISCOVERY");
        assert_eq!(discovery.state, AgentState::Working);
        assert_eq!(discovery.foreground_app, "gemini-4-neon-high");
        assert!(discovery.status_msg.contains("CompositeAdapter"));
        assert_eq!(
            discovery.source,
            AgentSource::AntigravitySwarm {
                swarm_title: "Dynamic host cubicles & real terminal emulation".into(),
                conversation_id: "51101faa-0251-4d4a-95aa-a09cf2f47bb2".into(),
                model: "gemini-4-neon-high".into(),
            }
        );

        let monitor_agent = by_id["ag-swarm/2df53732/monitor"];
        assert_eq!(monitor_agent.state, AgentState::Idle);
        assert_eq!(monitor_agent.raw_status.as_deref(), Some("waiting"));
        assert!(monitor_agent.status_msg.contains("stalls"));

        let coord = by_id["ag-swarm/2df53732/coordinator"];
        assert_eq!(coord.state, AgentState::Idle);
        assert!(coord.status_msg.contains("Swarm Pods"));

        let quota = by_id["ag-swarm/2df53732/quota-worker"];
        assert_eq!(quota.state, AgentState::Blocked);
        assert_eq!(quota.blocked_kind.as_deref(), Some("quota"));

        // Verify formatted ANSI feed includes header, plan task, board post, and transcript tail
        // within a 24-row x 88-col viewport budget (no scrollback clipping, no mid-word wrap,
        // no redundant OBSERVE-ONLY footer hijacking local summary).
        let snap = monitor
            .read_worker_feed("ag-swarm/2df53732/swarm-discovery", 80)
            .expect("read worker feed");
        assert_eq!(snap.how, "ag-swarm-feed");
        assert!(snap.text.contains("\x1b["));
        assert!(snap.text.contains("SWARM_DISCOVERY"));
        assert!(snap.text.contains("gemini-4-neon-high"));
        assert!(snap.text.contains("observe-only"));
        assert!(snap.text.contains("CompositeAdapter"));
        assert!(snap.text.contains("#18"));
        assert!(snap.text.contains("read_file, run_command"));
        let feed_lines: Vec<String> = snap.text.lines().map(strip_ansi_csi).collect();
        assert!(
            feed_lines.len() <= FEED_VIEWPORT_ROWS,
            "feed must fit inside 24-row VT500 viewport without scrolling header off (got {} lines)",
            feed_lines.len()
        );
        for (idx, line) in feed_lines.iter().enumerate() {
            assert!(
                line.chars().count() <= FEED_MAX_COLS,
                "feed line {idx} exceeds {FEED_MAX_COLS} cols ({} chars): `{line}`",
                line.chars().count()
            );
        }
        assert!(
            !feed_lines
                .last()
                .is_some_and(|l| l.contains("OBSERVE-ONLY")),
            "final line should reflect live activity, not duplicate observe-only boilerplate"
        );

        // Verify read-only send & interrupt behavior.
        let send = monitor
            .send_to_worker("ag-swarm/2df53732/swarm-discovery", "hurry up", false)
            .expect("read-only send outcome");
        assert!(!send.accepted);
        assert!(send.message.contains("read-only"));

        let intr = monitor
            .interrupt_worker("ag-swarm/2df53732/swarm-discovery")
            .expect("read-only interrupt message");
        assert!(intr.contains("read-only"));
    }

    #[test]
    fn parses_real_antigravity_files_when_accessible() {
        // 1. Always test parsing our own live transcript.jsonl if present inside this environment.
        let own_conv_id = "51101faa-0251-4d4a-95aa-a09cf2f47bb2";
        if let Some(home) = user_home_dir() {
            let cli_brain = home.join(".gemini/antigravity-cli/brain");
            let own_transcript = cli_brain
                .join(own_conv_id)
                .join(".system_generated/logs/transcript.jsonl");
            if own_transcript.is_file() {
                let steps = read_worker_transcript_tail(Some(&cli_brain), own_conv_id, 10)
                    .expect("own live transcript should parse");
                assert!(
                    !steps.is_empty(),
                    "own live transcript should contain at least one parsed step"
                );
            }

            // 2. When running outside the sandbox (where the coordinator's swarm dir is visible),
            // verify parsing the real live swarm directory read-only!
            let real_swarm = cli_brain
                .join("2df53732-96d5-41d0-af3f-43856a868e76")
                .join(".system_generated/swarm");
            if real_swarm.join("members.json").is_file() {
                let monitor = AntigravitySwarmMonitor::new(
                    AntigravitySwarmConfig::for_explicit_swarm_dirs(vec![real_swarm]),
                );
                let (hosts, sessions) = monitor.poll();
                assert!(!hosts.is_empty(), "real swarm should produce a host pod");
                assert!(!sessions.is_empty(), "real swarm should have active members");
                let first_id = sessions[0].id.clone();
                let feed = monitor
                    .read_worker_feed(&first_id, 40)
                    .expect("real swarm feed should render");
                assert!(feed.text.contains("ANTIGRAVITY SWARM"));
            }
        }
    }

    #[test]
    fn host_name_formatting_handles_titled_and_untitled_swarms() {
        assert_eq!(format_swarm_host_name(""), "ag-swarm");
        assert_eq!(format_swarm_host_name("   "), "ag-swarm");
        assert_eq!(
            format_swarm_host_name("Dynamic host cubicles & real terminal emulation"),
            "swarm:dynamic-host-cubicles"
        );
        assert_eq!(format_swarm_host_name("Auth Refactor"), "swarm:auth-refactor");
        assert!(is_swarm_host_name("swarm:auth-refactor"));
        assert!(is_swarm_host_name("ag-swarm"));
        assert!(!is_swarm_host_name("alkonost"));
    }

    #[test]
    fn refresh_detects_state_transitions_and_feed_box_rows_align() {
        let tmp = TempBrainDir::new("refresh");
        let swarm_dir = write_synthetic_swarm(
            tmp.path(),
            "99998888-1111-2222-3333-444455556666",
            "conv-worker-refresh",
        );

        let mut cfg = AntigravitySwarmConfig::for_brain_dirs(vec![tmp.path().to_path_buf()]);
        cfg.poll_interval = Duration::from_secs(0);
        let monitor = AntigravitySwarmMonitor::new(cfg);

        let before = monitor.sessions();
        let disc_before = before
            .iter()
            .find(|s| s.id == "ag-swarm/99998888/swarm-discovery")
            .expect("worker before transition");
        assert_eq!(disc_before.state, AgentState::Working);

        // Transition swarm-discovery from working -> waiting on disk (different file length triggers mtime/len cache miss).
        let updated_members = fs::read_to_string(swarm_dir.join("members.json"))
            .expect("read members.json")
            .replace(r#""wake_mode": "working""#, r#""wake_mode": "mentions""#)
            .replace(r#""last_read_seq": 18"#, r#""last_read_seq": 19"#);
        fs::write(swarm_dir.join("members.json"), updated_members).expect("rewrite members.json");

        monitor.force_refresh();
        let after = monitor.sessions();
        let disc_after = after
            .iter()
            .find(|s| s.id == "ag-swarm/99998888/swarm-discovery")
            .expect("worker after transition");
        assert_eq!(disc_after.state, AgentState::Idle);
        assert_eq!(disc_after.raw_status.as_deref(), Some("waiting"));

        // Verify all 5 header box lines have identical visible width (no misaligned right border).
        let snap = monitor
            .read_worker_feed("ag-swarm/99998888/swarm-discovery", 60)
            .expect("feed");
        let header_lines: Vec<String> = snap
            .text
            .lines()
            .take(5)
            .map(strip_ansi_csi)
            .collect();
        let expected_width = FEED_BOX_INNER_WIDTH + 2;
        for (idx, line) in header_lines.iter().enumerate() {
            assert_eq!(
                line.chars().count(),
                expected_width,
                "header box line {idx} misaligned: `{line}`"
            );
        }
    }

    #[test]
    fn heavy_board_and_transcript_feed_never_overflows_24x88_viewport() {
        let lookup = WorkerLookup {
            swarm_dir: PathBuf::new(),
            brain_root: None,
            short_id: "2df53732".to_string(),
            swarm_title: "Dynamic host cubicles & real terminal emulation with a very long title".to_string(),
            host_name: "swarm:dynamic-host-cubicles".to_string(),
            worker_name: "coordinator".to_string(),
            codename: "COORDINATOR".to_string(),
            conversation_id: "2df53732-96d5-41d0-af3f-43856a868e76".to_string(),
            role: "coordinator".to_string(),
            model: "gemini-4-neon-high".to_string(),
            workspace_mode: "inherit".to_string(),
            state: AgentState::Idle,
            raw_status: "waiting".to_string(),
            task: None,
            thread_title: Some("Antigravity swarm subagents in MidMngmnt office".to_string()),
            goal_line: Some("Discover live Antigravity swarm workers and render them in Swarm Pods with inspect feeds.".to_string()),
            turn: 23,
        };

        let posts: Vec<RawBoardPost> = (10..=23)
            .map(|seq| RawBoardPost {
                seq,
                agent: "coordinator".to_string(),
                text: format!(
                    "@swarm-discovery You own researching Antigravity swarm state discovery and implementing a very detailed integration #{seq} across multiple modules"
                ),
                time: "2026-12-27 15:52:57".to_string(),
                kind: Some("brief".to_string()),
            })
            .collect();

        let steps: Vec<RawTranscriptStep> = (270..=296)
            .map(|idx| RawTranscriptStep {
                step_index: idx,
                source: "MODEL".to_string(),
                step_type: "PLANNER_RESPONSE".to_string(),
                created_at: "2026-12-27T14:52:30Z".to_string(),
                thinking: "Discovery of the Antigravity swarm schema confirms exact file structure and requires careful viewport truncation to stay inside 88 columns.".to_string(),
                content: String::new(),
                exit_code: None,
                output_tokens: Some(3654),
                tool_calls: (0..8)
                    .map(|_| RawToolCall {
                        name: "post_message".to_string(),
                    })
                    .collect(),
            })
            .collect();

        let rendered = format_worker_feed(&lookup, &posts, &Some(steps), 80);
        let plain_lines: Vec<String> = rendered.lines().map(strip_ansi_csi).collect();

        assert!(
            plain_lines.len() <= FEED_VIEWPORT_ROWS,
            "heavy feed overflowed 24 rows: got {} lines",
            plain_lines.len()
        );
        for (idx, line) in plain_lines.iter().enumerate() {
            assert!(
                line.chars().count() <= FEED_MAX_COLS,
                "heavy feed line {idx} exceeded {FEED_MAX_COLS} cols ({} chars): `{line}`",
                line.chars().count()
            );
        }

        // All 4 sections must remain visible inside the 24-row viewport!
        let joined = plain_lines.join("\n");
        assert!(joined.contains("ANTIGRAVITY SWARM // COORDINATOR"));
        assert!(joined.contains("ASSIGNED TASK (plan.json)"));
        assert!(joined.contains("SWARM BOARD ACTIVITY (board.jsonl)"));
        assert!(joined.contains("LIVE TRANSCRIPT TAIL (transcript.jsonl)"));
        assert!(joined.contains("#23"));
        assert!(joined.contains("step #296"));
        assert!(
            !plain_lines.last().is_some_and(|l| l.contains("OBSERVE-ONLY")),
            "footer must not contain duplicate OBSERVE-ONLY line"
        );
    }

    fn strip_ansi_csi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }
}
