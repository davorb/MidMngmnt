use crate::adapter::HerdrAdapter;
use crate::model::{
    AdapterStatus, AgentSession, AgentSource, AgentState, HostInfo, SendOutcome, TerminalSnapshot,
    parse_host_from_address,
};
use crate::office::OfficeLayout;
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Configuration for connecting to a live `herdr-core` instance.
#[derive(Debug, Clone)]
pub struct LiveHerdrConfig {
    /// Path to `herdr-core` or `hc` binary. Auto-discovered if `None`.
    pub binary_path: Option<PathBuf>,
    /// Optional `HC_SESSION` name (`herdr-core connect --session <session>`).
    pub session: Option<String>,
    /// Optional extra environment overrides (primarily for isolated integration tests).
    pub env_overrides: Vec<(String, String)>,
}

impl Default for LiveHerdrConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            session: std::env::var("HC_SESSION").ok(),
            env_overrides: Vec::new(),
        }
    }
}

impl LiveHerdrConfig {
    /// Locate the `herdr-core` binary on this machine.
    pub fn resolve_binary(&self) -> Result<PathBuf> {
        if let Some(p) = &self.binary_path {
            if p.exists() {
                return Ok(p.clone());
            }
            return Err(anyhow!(
                "Configured herdr-core binary not found: {}",
                p.display()
            ));
        }

        // Check ~/.local/bin/herdr-core and ~/.local/bin/hc first, then PATH.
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

        Err(anyhow!(
            "Could not locate `herdr-core` or `hc` in ~/.local/bin or PATH"
        ))
    }
}

struct RpcConnection {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
}

impl RpcConnection {
    fn spawn(cfg: &LiveHerdrConfig) -> Result<(Self, HelloInfo)> {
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

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn `{} connect`", bin.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Missing stdin on herdr-core connect"))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("Missing stdout on herdr-core connect"))?,
        );

        let mut conn = Self {
            child,
            stdin,
            stdout,
            next_id: AtomicU64::new(1),
        };

        let hello_val = conn.call("hello", json!({ "generation": 1 }))?;
        let hello: HelloInfo = serde_json::from_value(hello_val)
            .context("Failed to decode herdr-core hello handshake")?;
        Ok((conn, hello))
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut encoded = serde_json::to_string(&req)?;
        encoded.push('\n');
        self.stdin
            .write_all(encoded.as_bytes())
            .context("Failed writing JSON-RPC request to herdr-core")?;
        self.stdin
            .flush()
            .context("Failed flushing JSON-RPC request to herdr-core")?;

        let mut line = String::new();
        loop {
            line.clear();
            let n = self
                .stdout
                .read_line(&mut line)
                .context("Failed reading JSON-RPC response from herdr-core")?;
            if n == 0 {
                return Err(anyhow!("herdr-core connect stream closed unexpectedly"));
            }
            let msg: Value = serde_json::from_str(line.trim())
                .with_context(|| format!("Invalid JSON from herdr-core: {}", line.trim()))?;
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
                    return Err(anyhow!("{kind}: {message}"));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            // Ignore interleaved notifications on the control pipe.
        }
    }
}

impl Drop for RpcConnection {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Deserialize)]
struct HelloInfo {
    version: String,
    core: CoreMeta,
}

#[derive(Debug, Deserialize)]
struct CoreMeta {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RawMachine {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    host: String,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RawTerminal {
    address: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    status: Option<RawStatus>,
    #[serde(default)]
    foreground: Option<RawForeground>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    turn: u64,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStatus {
    state: String,
    #[serde(default)]
    app: String,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    progress: Option<u8>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawForeground {
    #[serde(default)]
    name: String,
    #[serde(default)]
    cwd: String,
}

fn resolve_local_host(core_name: &str) -> String {
    let trimmed = core_name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Ok(s) = std::fs::read_to_string("/etc/hostname") {
        let host = s.trim();
        if !host.is_empty() {
            return host.to_string();
        }
    }
    if let Ok(host) = std::env::var("HOSTNAME") {
        let trimmed = host.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "localhost".to_string()
}

fn extract_list_payload(val: &Value) -> (Vec<RawTerminal>, Vec<RawMachine>) {
    let terminals = val
        .get("terminals")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let machines = val
        .get("machines")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    (terminals, machines)
}

fn resolve_self_terminal_id(cfg: &LiveHerdrConfig) -> Option<String> {
    let env_session = std::env::var("HC_SESSION").ok();
    let env_terminal_id = std::env::var("HC_TERMINAL_ID").ok();
    resolve_self_terminal_id_with(
        cfg.session.as_deref(),
        cfg.env_overrides.is_empty(),
        env_session.as_deref(),
        env_terminal_id.as_deref(),
    )
}

fn resolve_self_terminal_id_with(
    cfg_session: Option<&str>,
    env_overrides_empty: bool,
    env_session: Option<&str>,
    env_terminal_id: Option<&str>,
) -> Option<String> {
    // Only exclude our own HC_TERMINAL_ID when connecting to the same herdr-core session
    // (avoid filtering unrelated terminals in isolated sessions with custom env overrides
    // or an explicitly different `--session`).
    if !env_overrides_empty {
        return None;
    }
    let requested_session = cfg_session.map(str::trim).filter(|s| !s.is_empty());
    let inherited_session = env_session.map(str::trim).filter(|s| !s.is_empty());
    if requested_session.is_some() && requested_session != inherited_session {
        return None;
    }
    env_terminal_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn build_terminal_run_params(
    name: &str,
    command: &str,
    cwd: Option<&str>,
    host: Option<&str>,
    local_host: &str,
) -> Value {
    let mut map = serde_json::Map::new();
    let trimmed_name = name.trim();
    if !trimmed_name.is_empty() {
        map.insert("name".to_string(), Value::String(trimmed_name.to_string()));
    }
    let trimmed_cmd = command.trim();
    if !trimmed_cmd.is_empty() {
        map.insert("line".to_string(), Value::String(trimmed_cmd.to_string()));
    }
    if let Some(dir) = cwd.map(str::trim).filter(|d| !d.is_empty()) {
        map.insert("cwd".to_string(), Value::String(dir.to_string()));
    }
    if let Some(target) = host
        .map(str::trim)
        .filter(|h| !h.is_empty() && *h != local_host)
    {
        map.insert("on".to_string(), Value::String(target.to_string()));
    }
    Value::Object(map)
}

struct SharedLiveState {
    status: AdapterStatus,
    local_host: String,
    /// Optional `HC_TERMINAL_ID` of MidMngmnt's own hosting terminal, excluded from cubicles.
    self_terminal_id: Option<String>,
    /// Connected / configured remote machines reported by `terminal.list`.
    machines: BTreeMap<String, RawMachine>,
    /// Raw live terminals indexed by `address`.
    terminals: BTreeMap<String, RawTerminal>,
    /// Stable per-host local desk index (`0, 1, 2...`) per terminal address so workers
    /// don't jump desks inside their host pod.
    host_slot_map: HashMap<String, usize>,
    agent_numbers: HashMap<String, usize>,
    agent_counter: usize,
}

impl SharedLiveState {
    fn new(status: AdapterStatus, local_host: String) -> Self {
        Self {
            status,
            local_host,
            self_terminal_id: None,
            machines: BTreeMap::new(),
            terminals: BTreeMap::new(),
            host_slot_map: HashMap::new(),
            agent_numbers: HashMap::new(),
            agent_counter: 0,
        }
    }

    fn set_self_terminal_id(&mut self, id: Option<String>) {
        self.self_terminal_id = id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    }

    fn is_self_terminal(&self, address: &str) -> bool {
        self.self_terminal_id
            .as_deref()
            .is_some_and(|self_id| self_id == address)
    }

    fn set_machines(&mut self, list: Vec<RawMachine>) {
        self.machines.clear();
        for m in list {
            let name = m.name.trim().to_string();
            if !name.is_empty() && name != self.local_host {
                self.machines.insert(name, m);
            }
        }
    }

    fn replace_snapshot(&mut self, list: Vec<RawTerminal>, machines: Option<Vec<RawMachine>>) {
        if let Some(ms) = machines {
            self.set_machines(ms);
        }
        self.terminals.clear();
        for t in list {
            if t.state == "live" && !self.is_self_terminal(&t.address) {
                self.ensure_slot(&t.address);
                self.terminals.insert(t.address.clone(), t);
            }
        }
        self.prune_slots();
        self.update_live_count();
    }

    fn upsert_terminal(&mut self, t: RawTerminal) {
        if t.state == "live" && !self.is_self_terminal(&t.address) {
            self.ensure_slot(&t.address);
            self.terminals.insert(t.address.clone(), t);
        } else {
            self.terminals.remove(&t.address);
        }
        self.prune_slots();
        self.update_live_count();
    }

    fn apply_event(&mut self, ev_type: &str, terminal_id: &str, data: &Value) {
        match ev_type {
            "created" | "restarted" => {
                if let Ok(t) = serde_json::from_value::<RawTerminal>(data.clone()) {
                    self.upsert_terminal(t);
                }
            }
            "finished" | "removed" | "lost" => {
                self.terminals.remove(terminal_id);
                self.prune_slots();
                self.update_live_count();
            }
            "status" => {
                if let Some(t) = self.terminals.get_mut(terminal_id) {
                    if data.is_null() {
                        t.status = None;
                    } else if let Ok(st) = serde_json::from_value::<RawStatus>(data.clone()) {
                        t.status = Some(st);
                    } else if let Some(inner) = data.get("status") {
                        if inner.is_null() {
                            t.status = None;
                        } else if let Ok(st) = serde_json::from_value::<RawStatus>(inner.clone()) {
                            t.status = Some(st);
                        }
                    }
                }
            }
            "foreground" => {
                if let Some(t) = self.terminals.get_mut(terminal_id)
                    && let Ok(fg) = serde_json::from_value::<RawForeground>(data.clone())
                {
                    t.foreground = Some(fg);
                }
            }
            "title" => {
                if let Some(t) = self.terminals.get_mut(terminal_id) {
                    if let Some(s) = data.as_str() {
                        t.title = s.to_string();
                    } else if let Some(s) = data.get("title").and_then(|v| v.as_str()) {
                        t.title = s.to_string();
                    }
                }
            }
            "turn" => {
                if let Some(t) = self.terminals.get_mut(terminal_id)
                    && let Some(turn) = data
                        .as_u64()
                        .or_else(|| data.get("turn").and_then(|v| v.as_u64()))
                {
                    t.turn = turn;
                }
            }
            "labels" => {
                if let Some(t) = self.terminals.get_mut(terminal_id)
                    && let Ok(map) =
                        serde_json::from_value::<BTreeMap<String, String>>(data.clone())
                {
                    t.labels = map;
                }
            }
            _ => {}
        }
    }

    fn ensure_slot(&mut self, address: &str) {
        if !self.host_slot_map.contains_key(address) {
            let (host, _) = parse_host_from_address(address, &self.local_host);
            let used_on_host: HashSet<usize> = self
                .host_slot_map
                .iter()
                .filter(|(addr, _)| parse_host_from_address(addr, &self.local_host).0 == host)
                .map(|(_, &slot)| slot)
                .collect();
            let mut local_slot = 0usize;
            while used_on_host.contains(&local_slot) {
                local_slot += 1;
            }
            self.host_slot_map.insert(address.to_string(), local_slot);
        }
        if !self.agent_numbers.contains_key(address) {
            self.agent_counter += 1;
            self.agent_numbers
                .insert(address.to_string(), self.agent_counter);
        }
    }

    fn prune_slots(&mut self) {
        self.host_slot_map
            .retain(|k, _| self.terminals.contains_key(k));
    }

    fn update_live_count(&mut self) {
        let count = self.terminals.len();
        if let AdapterStatus::ConnectedLive { live_count, .. } = &mut self.status {
            *live_count = count;
        }
    }

    fn hosts(&self) -> Vec<HostInfo> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for addr in self.terminals.keys() {
            let (host, _) = parse_host_from_address(addr, &self.local_host);
            *counts.entry(host).or_insert(0) += 1;
        }

        let mut list = Vec::with_capacity(1 + self.machines.len());
        list.push(HostInfo {
            name: self.local_host.clone(),
            is_local: true,
            connected: self.status.is_live(),
            agent_count: counts.remove(&self.local_host).unwrap_or(0),
        });

        let mut remotes: BTreeMap<String, HostInfo> = BTreeMap::new();
        for (name, m) in &self.machines {
            let agent_count = counts.remove(name).unwrap_or(0);
            remotes.insert(
                name.clone(),
                HostInfo {
                    name: name.clone(),
                    is_local: false,
                    connected: m.state == "connected" || agent_count > 0,
                    agent_count,
                },
            );
        }
        // Include any remote host seen via live terminal addresses even before a machine refresh.
        for (host, count) in counts {
            remotes.entry(host.clone()).or_insert(HostInfo {
                name: host,
                is_local: false,
                connected: true,
                agent_count: count,
            });
        }

        list.extend(remotes.into_values());
        list
    }

    fn to_sessions(&self) -> Vec<AgentSession> {
        let hosts = self.hosts();

        // Compute contiguous cubicle index range `[base, base + cap)` for each host pod,
        // matching `OfficeLayout::build_for_host_infos(&hosts)` deterministically.
        let mut pod_ranges: HashMap<&str, (usize, usize)> = HashMap::with_capacity(hosts.len());
        let mut cursor = 0usize;
        for h in &hosts {
            let cap = OfficeLayout::pod_cubicle_count(h.agent_count);
            pod_ranges.insert(h.name.as_str(), (cursor, cap));
            cursor += cap;
        }

        // First collect terminals grouped with their stable per-host local index.
        let mut per_host_used: HashMap<String, HashSet<usize>> = HashMap::new();
        let mut raw_entries: Vec<(&RawTerminal, String, bool, usize)> = self
            .terminals
            .values()
            .map(|t| {
                let (host, is_local_host) = parse_host_from_address(&t.address, &self.local_host);
                let local_slot = *self.host_slot_map.get(&t.address).unwrap_or(&0);
                (t, host, is_local_host, local_slot)
            })
            .collect();
        raw_entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.3.cmp(&b.3)).then_with(|| a.0.address.cmp(&b.0.address)));

        let mut sessions: Vec<AgentSession> = Vec::with_capacity(raw_entries.len());
        for (t, host, is_local_host, preferred_local) in raw_entries {
            let (base, cap) = pod_ranges.get(host.as_str()).copied().unwrap_or((0, 2));
            let used = per_host_used.entry(host.clone()).or_default();
            let chosen_local = if preferred_local < cap && used.insert(preferred_local) {
                preferred_local
            } else {
                let mut idx = 0usize;
                while !used.insert(idx) {
                    idx += 1;
                }
                idx
            };
            let slot = base + chosen_local;

            let num = *self
                .agent_numbers
                .get(&t.address)
                .unwrap_or(&(slot + 1));
            let codename = derive_codename(t);
            let status_word = t.status.as_ref().map(|s| s.state.as_str());
            let state = AgentState::from_herdr_status(status_word, t.state == "live");
            let fg_name = t
                .foreground
                .as_ref()
                .map(|f| f.name.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    t.argv
                        .first()
                        .and_then(|a| a.rsplit('/').next())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "shell".to_string());
            let cwd = t
                .foreground
                .as_ref()
                .map(|f| f.cwd.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| t.cwd.clone());
            let status_msg = t
                .status
                .as_ref()
                .map(|s| s.msg.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("{fg_name} in {cwd}"));

            let seed = t
                .address
                .bytes()
                .fold(17u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));

            sessions.push(AgentSession {
                id: t.address.clone(),
                host,
                is_local_host,
                agent_number: num,
                codename: codename.clone(),
                display_name: AgentSession::format_display_name(num, &codename),
                state,
                raw_status: status_word.map(str::to_string),
                status_msg,
                blocked_kind: t.status.as_ref().and_then(|s| s.kind.clone()),
                progress: t.status.as_ref().and_then(|s| s.progress),
                cwd,
                foreground_app: fg_name,
                title: t.title.clone(),
                turn: t.turn,
                cubicle_slot: slot,
                labels: t.labels.clone(),
                appearance_seed: seed,
                source: AgentSource::HerdrCore,
            });
        }
        sessions.sort_by_key(|s| s.cubicle_slot);
        sessions
    }
}

fn derive_codename(t: &RawTerminal) -> String {
    if let Some(name) = &t.name {
        let cleaned = name.trim();
        if !cleaned.is_empty() {
            return cleaned.to_ascii_uppercase().replace([' ', '-'], "_");
        }
    }
    if let Some(st) = &t.status
        && !st.app.trim().is_empty()
    {
        return st.app.trim().to_ascii_uppercase().replace([' ', '-'], "_");
    }
    if let Some(fg) = &t.foreground
        && !fg.name.trim().is_empty()
    {
        return fg.name.trim().to_ascii_uppercase().replace([' ', '-'], "_");
    }
    if let Some(first) = t.argv.first()
        && let Some(base) = first.rsplit('/').next()
        && !base.is_empty()
    {
        return base.to_ascii_uppercase().replace([' ', '-'], "_");
    }
    t.address
        .rsplit('/')
        .next()
        .unwrap_or(&t.address)
        .to_ascii_uppercase()
}

/// Real `herdr-core` adapter speaking OpenRPC JSON-RPC 2.0 over `herdr-core connect`
/// with a dedicated background `events.subscribe` stream for live updates.
pub struct LiveHerdrAdapter {
    cfg: LiveHerdrConfig,
    rpc: Mutex<RpcConnection>,
    shared: Arc<RwLock<SharedLiveState>>,
    shutdown: Arc<AtomicBool>,
}

impl LiveHerdrAdapter {
    pub fn connect(cfg: LiveHerdrConfig) -> Result<Self> {
        let (mut rpc, hello) = RpcConnection::spawn(&cfg)?;
        let local_host = resolve_local_host(&hello.core.name);
        let list_val = rpc.call("terminal.list", json!({ "all": false }))?;
        let (initial_terminals, initial_machines) = extract_list_payload(&list_val);

        let status = AdapterStatus::ConnectedLive {
            core_name: local_host.clone(),
            core_version: hello.version.clone(),
            live_count: initial_terminals.len(),
        };
        let mut state = SharedLiveState::new(status, local_host.clone());
        state.set_self_terminal_id(resolve_self_terminal_id(&cfg));
        state.replace_snapshot(initial_terminals, Some(initial_machines));

        info!(
            core = %local_host,
            version = %hello.version,
            terminals = state.terminals.len(),
            remote_machines = state.machines.len(),
            "Connected to live herdr-core"
        );

        let shared = Arc::new(RwLock::new(state));
        let shutdown = Arc::new(AtomicBool::new(false));

        // Spawn background `events.subscribe` listener thread for real-time state sync.
        let sub_cfg = cfg.clone();
        let sub_shared = Arc::clone(&shared);
        let sub_shutdown = Arc::clone(&shutdown);
        thread::Builder::new()
            .name("herdr-events".into())
            .spawn(move || run_event_subscriber(sub_cfg, sub_shared, sub_shutdown))
            .ok();

        Ok(Self {
            cfg,
            rpc: Mutex::new(rpc),
            shared,
            shutdown,
        })
    }

    fn call_rpc(&self, method: &str, params: Value) -> Result<Value> {
        let mut guard = self.rpc.lock().unwrap();
        match guard.call(method, params.clone()) {
            Ok(v) => Ok(v),
            Err(first_err) => {
                // Attempt one transparent reconnect if the pipe dropped.
                warn!("herdr-core RPC `{method}` failed ({first_err}); reconnecting...");
                let (new_conn, hello) = RpcConnection::spawn(&self.cfg)?;
                *guard = new_conn;
                let local_host = resolve_local_host(&hello.core.name);
                if let Ok(mut st) = self.shared.write() {
                    st.local_host = local_host.clone();
                    st.status = AdapterStatus::ConnectedLive {
                        core_name: local_host,
                        core_version: hello.version,
                        live_count: st.terminals.len(),
                    };
                }
                guard.call(method, params)
            }
        }
    }

    /// Force an immediate snapshot refresh from `terminal.list` (terminals + machines).
    pub fn refresh_now(&self) -> Result<()> {
        let list_val = self.call_rpc("terminal.list", json!({ "all": false }))?;
        let (terminals, machines) = extract_list_payload(&list_val);
        if let Ok(mut st) = self.shared.write() {
            st.replace_snapshot(terminals, Some(machines));
        }
        Ok(())
    }
}

impl Drop for LiveHerdrAdapter {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl HerdrAdapter for LiveHerdrAdapter {
    fn mode_name(&self) -> &'static str {
        "live"
    }

    fn status(&self) -> AdapterStatus {
        self.shared
            .read()
            .map(|s| s.status.clone())
            .unwrap_or_else(|_| AdapterStatus::Disconnected {
                reason: "lock poisoned".into(),
            })
    }

    fn poll_sessions(&self) -> Vec<AgentSession> {
        self.shared
            .read()
            .map(|s| s.to_sessions())
            .unwrap_or_default()
    }

    fn hosts(&self) -> Vec<HostInfo> {
        self.shared
            .read()
            .map(|s| s.hosts())
            .unwrap_or_default()
    }

    fn read_terminal(&self, terminal_id: &str, lines: usize) -> Result<TerminalSnapshot> {
        let res = self.call_rpc(
            "terminal.read",
            json!({
                "terminal": terminal_id,
                "lines": lines,
            }),
        )?;
        Ok(TerminalSnapshot {
            terminal_id: terminal_id.to_string(),
            text: res
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            complete: res
                .get("complete")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            how: res
                .get("how")
                .and_then(|v| v.as_str())
                .unwrap_or("screen")
                .to_string(),
        })
    }

    fn send_text(&self, terminal_id: &str, text: &str, force: bool) -> Result<SendOutcome> {
        let res = self.call_rpc(
            "terminal.send",
            json!({
                "terminal": terminal_id,
                "text": text,
                "force": force,
            }),
        );
        match res {
            Ok(v) => Ok(SendOutcome {
                terminal_id: terminal_id.to_string(),
                accepted: true,
                turn: v.get("turn").and_then(|x| x.as_u64()).unwrap_or(0),
                status: v
                    .get("status")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                message: format!("Directive delivered to {terminal_id}."),
            }),
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("blocked") {
                    Ok(SendOutcome {
                        terminal_id: terminal_id.to_string(),
                        accepted: false,
                        turn: 0,
                        status: Some("blocked".into()),
                        message: format!(
                            "{terminal_id} is BLOCKED on a prompt. Inspect [E] or use Force Send [F]."
                        ),
                    })
                } else {
                    Err(e)
                }
            }
        }
    }

    fn interrupt(&self, terminal_id: &str) -> Result<String> {
        let _ = self.call_rpc(
            "terminal.interrupt",
            json!({
                "terminal": terminal_id,
            }),
        )?;
        Ok(format!("Sent stop/interrupt key to {terminal_id}."))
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
        let local_host = self
            .shared
            .read()
            .map(|s| s.local_host.clone())
            .unwrap_or_default();
        let params = build_terminal_run_params(name, command, cwd, host, &local_host);
        let res = self.call_rpc("terminal.run", params)?;
        let raw: RawTerminal =
            serde_json::from_value(res).context("Failed to decode terminal.run result")?;
        let addr = raw.address.clone();
        if let Ok(mut st) = self.shared.write() {
            st.upsert_terminal(raw);
            if let Some(sess) = st.to_sessions().into_iter().find(|s| s.id == addr) {
                return Ok(sess);
            }
        }
        Err(anyhow!("Spawned terminal {addr} did not register"))
    }
}

fn run_event_subscriber(
    cfg: LiveHerdrConfig,
    shared: Arc<RwLock<SharedLiveState>>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Relaxed) {
        let Ok((mut conn, hello)) = RpcConnection::spawn(&cfg) else {
            if let Ok(mut st) = shared.write() {
                st.status = AdapterStatus::Disconnected {
                    reason: "reconnecting to herdr-core".into(),
                };
            }
            thread::sleep(Duration::from_secs(2));
            continue;
        };

        let local_host = resolve_local_host(&hello.core.name);

        // Fetch machine inventory before entering subscription mode.
        let machines = conn
            .call("terminal.list", json!({ "all": false }))
            .ok()
            .map(|v| extract_list_payload(&v).1);

        if let Ok(sub_res) = conn.call("events.subscribe", json!({})) {
            let terminals: Vec<RawTerminal> = sub_res
                .get("terminals")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            if let Ok(mut st) = shared.write() {
                st.local_host = local_host.clone();
                st.status = AdapterStatus::ConnectedLive {
                    core_name: local_host,
                    core_version: hello.version.clone(),
                    live_count: terminals.len(),
                };
                st.replace_snapshot(terminals, machines);
            }
        } else {
            thread::sleep(Duration::from_secs(2));
            continue;
        }

        let mut line = String::new();
        loop {
            if shutdown.load(Ordering::Relaxed) {
                return;
            }
            line.clear();
            match conn.stdout.read_line(&mut line) {
                Ok(0) => {
                    debug!("herdr-core event stream EOF; reconnecting");
                    break;
                }
                Ok(_) => {
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
                    match method {
                        "event" => {
                            if let Some(params) = msg.get("params") {
                                let ev_type =
                                    params.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                let term_id = params
                                    .get("terminal")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                let data = params.get("data").unwrap_or(&Value::Null);
                                if let Ok(mut st) = shared.write() {
                                    st.apply_event(ev_type, term_id, data);
                                }
                            }
                        }
                        "missed" => {
                            if let Some(terms) = msg
                                .get("params")
                                .and_then(|p| p.get("terminals"))
                                .cloned()
                                .and_then(|v| serde_json::from_value::<Vec<RawTerminal>>(v).ok())
                                && let Ok(mut st) = shared.write()
                            {
                                st.replace_snapshot(terms, None);
                            }
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    debug!("herdr-core event stream read error: {e}");
                    break;
                }
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn parses_local_and_remote_hostnames_and_groups_into_host_pods() {
        assert_eq!(
            parse_host_from_address("t1", "alkonost"),
            ("alkonost".to_string(), true)
        );
        assert_eq!(
            parse_host_from_address("macbookpro/t3", "alkonost"),
            ("macbookpro".to_string(), false)
        );
        assert_eq!(
            parse_host_from_address("matrix/t7", "alkonost"),
            ("matrix".to_string(), false)
        );

        let status = AdapterStatus::ConnectedLive {
            core_name: "alkonost".into(),
            core_version: "0.1.23".into(),
            live_count: 0,
        };
        let mut st = SharedLiveState::new(status, "alkonost".into());

        let payload = json!({
            "terminals": [
                { "address": "t1", "name": "claude-main", "argv": ["claude"], "cwd": "/work/a", "state": "live", "turn": 2 },
                { "address": "t2", "name": "reviewer", "argv": ["claude"], "cwd": "/work/b", "state": "live", "turn": 1 },
                { "address": "macbookpro/t3", "name": "codex", "argv": ["codex"], "cwd": "/Users/davor/app", "state": "live", "turn": 4 },
                { "address": "matrix/t7", "name": "trainer", "argv": ["python"], "cwd": "/srv/ml", "state": "live", "turn": 9 }
            ],
            "machines": [
                { "name": "macbookpro", "host": "davor-mbp", "state": "connected" },
                { "name": "matrix", "host": "matrix-gpu", "state": "connected" },
                { "name": "sandbox-offline", "host": "sandbox", "state": "unreachable" }
            ]
        });
        let (terminals, machines) = extract_list_payload(&payload);
        st.replace_snapshot(terminals, Some(machines));

        let hosts = st.hosts();
        assert_eq!(hosts.len(), 4);
        assert_eq!(
            hosts[0],
            HostInfo {
                name: "alkonost".into(),
                is_local: true,
                connected: true,
                agent_count: 2,
            }
        );
        assert_eq!(
            hosts[1],
            HostInfo {
                name: "macbookpro".into(),
                is_local: false,
                connected: true,
                agent_count: 1,
            }
        );
        assert_eq!(
            hosts[2],
            HostInfo {
                name: "matrix".into(),
                is_local: false,
                connected: true,
                agent_count: 1,
            }
        );
        assert_eq!(
            hosts[3],
            HostInfo {
                name: "sandbox-offline".into(),
                is_local: false,
                connected: false,
                agent_count: 0,
            }
        );

        let sessions = st.to_sessions();
        assert_eq!(sessions.len(), 4);
        let layout = OfficeLayout::build_for_host_infos(&hosts);

        let by_id: HashMap<&str, &AgentSession> =
            sessions.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(by_id["t1"].host, "alkonost");
        assert!(by_id["t1"].is_local_host);
        assert_eq!(by_id["macbookpro/t3"].host, "macbookpro");
        assert!(!by_id["macbookpro/t3"].is_local_host);
        assert_eq!(by_id["matrix/t7"].host, "matrix");
        assert!(!by_id["matrix/t7"].is_local_host);

        for s in &sessions {
            let pod = layout
                .pod_for_cubicle(s.cubicle_slot)
                .expect("cubicle should belong to a host pod");
            assert_eq!(
                pod.host_name, s.host,
                "terminal {} on host {} landed in pod {}",
                s.id, s.host, pod.host_name
            );
        }
    }

    #[test]
    fn live_herdr_core_roundtrip_isolated_session() {
        let cfg_probe = LiveHerdrConfig::default();
        let Ok(bin) = cfg_probe.resolve_binary() else {
            // Skip gracefully on machines where herdr-core isn't installed.
            return;
        };

        let base = std::env::temp_dir().join(format!("midmngmnt-hc-test-{}", std::process::id()));
        for sub in ["state", "config", "data", "run"] {
            std::fs::create_dir_all(base.join(sub)).unwrap();
        }
        let env_overrides = vec![
            (
                "XDG_STATE_HOME".into(),
                base.join("state").display().to_string(),
            ),
            (
                "XDG_CONFIG_HOME".into(),
                base.join("config").display().to_string(),
            ),
            (
                "XDG_DATA_HOME".into(),
                base.join("data").display().to_string(),
            ),
            (
                "XDG_RUNTIME_DIR".into(),
                base.join("run").display().to_string(),
            ),
            ("HC_SESSION".into(), "midmngmnt-unit-test".into()),
        ];

        let cfg = LiveHerdrConfig {
            binary_path: Some(bin.clone()),
            session: Some("midmngmnt-unit-test".into()),
            env_overrides: env_overrides.clone(),
        };

        let adapter = LiveHerdrAdapter::connect(cfg).expect("connect to isolated herdr-core");
        assert!(adapter.status().is_live());

        // Spawn a real persistent terminal emitting a line and waiting for input.
        let spawned = adapter
            .spawn_terminal("claude-demo", "echo 'THE WORK IS IMPORTANT'; cat", None)
            .expect("spawn terminal");
        assert!(spawned.display_name.contains("CLAUDE_DEMO"));
        assert!(spawned.is_local_host);
        assert!(!spawned.host.is_empty());

        thread::sleep(Duration::from_millis(350));
        adapter.refresh_now().unwrap();
        let sessions = adapter.poll_sessions();
        assert!(sessions.iter().any(|s| s.id == spawned.id));

        let hosts = adapter.hosts();
        assert!(!hosts.is_empty());
        assert!(hosts[0].is_local);
        assert_eq!(hosts[0].name, spawned.host);
        assert!(hosts[0].agent_count >= 1);

        let snap = adapter
            .read_terminal(&spawned.id, 30)
            .expect("read terminal");
        assert!(
            snap.text.contains("THE WORK IS IMPORTANT"),
            "unexpected terminal screen: {:?}",
            snap.text
        );

        let outcome = adapter
            .send_text(&spawned.id, "HURRY UP DELIVERABLE", false)
            .expect("send text");
        assert!(outcome.accepted);

        thread::sleep(Duration::from_millis(350));
        let snap2 = adapter
            .read_terminal(&spawned.id, 30)
            .expect("read terminal after send");
        assert!(
            snap2.text.contains("HURRY UP DELIVERABLE"),
            "expected echoed send text in terminal, got: {:?}",
            snap2.text
        );

        let _ = adapter.interrupt(&spawned.id);
        drop(adapter);

        // Cleanly stop only our isolated test herdr-core session!
        let mut stop_cmd = Command::new(&bin);
        stop_cmd.args(["server", "stop"]);
        for (k, v) in &env_overrides {
            stop_cmd.env(k, v);
        }
        let _ = stop_cmd.output();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn build_terminal_run_params_handles_local_remote_and_optional_fields() {
        // Local host omits `on`.
        let local_none = build_terminal_run_params("worker-01", "claude", None, None, "alkonost");
        assert_eq!(
            local_none,
            json!({ "name": "worker-01", "line": "claude" })
        );
        let local_explicit = build_terminal_run_params(
            "worker-01",
            "claude",
            Some("/tmp/proj"),
            Some("alkonost"),
            "alkonost",
        );
        assert_eq!(
            local_explicit,
            json!({ "name": "worker-01", "line": "claude", "cwd": "/tmp/proj" })
        );
        assert!(local_explicit.get("on").is_none());

        // Remote host includes `on`.
        let remote = build_terminal_run_params(
            "codex-mbp",
            "codex",
            Some(" /Users/davor/app "),
            Some(" macbookpro "),
            "alkonost",
        );
        assert_eq!(
            remote,
            json!({
                "name": "codex-mbp",
                "line": "codex",
                "cwd": "/Users/davor/app",
                "on": "macbookpro",
            })
        );

        // Blank name, command, and cwd are omitted cleanly.
        let minimal = build_terminal_run_params("   ", "  ", Some("  "), Some("matrix"), "alkonost");
        assert_eq!(minimal, json!({ "on": "matrix" }));
        assert!(minimal.get("name").is_none());
        assert!(minimal.get("line").is_none());
        assert!(minimal.get("cwd").is_none());
    }

    #[test]
    fn shared_live_state_excludes_self_terminal_id_only() {
        let status = AdapterStatus::ConnectedLive {
            core_name: "alkonost".into(),
            core_version: "0.1.23".into(),
            live_count: 0,
        };
        let mut st = SharedLiveState::new(status, "alkonost".into());
        st.set_self_terminal_id(Some("t1".into()));

        let payload = json!({
            "terminals": [
                { "address": "t1", "name": "midmngmnt-host", "argv": ["bash"], "cwd": "/work", "state": "live" },
                { "address": "t2", "name": "helper-02", "argv": ["sh"], "cwd": "/work", "state": "live" },
                { "address": "matrix/t3", "name": "bash", "argv": ["bash"], "cwd": "/srv", "state": "live" }
            ],
            "machines": [
                { "name": "matrix", "host": "matrix", "state": "connected" }
            ]
        });
        let (terminals, machines) = extract_list_payload(&payload);
        st.replace_snapshot(terminals, Some(machines));

        let ids: Vec<String> = st.to_sessions().into_iter().map(|s| s.id).collect();
        assert!(!ids.contains(&"t1".to_string()), "self terminal t1 must be excluded");
        assert!(ids.contains(&"t2".to_string()), "helper-02 terminal must NOT be filtered");
        assert!(ids.contains(&"matrix/t3".to_string()));

        // Re-upserting self terminal via events must still be ignored.
        let self_raw: RawTerminal = serde_json::from_value(json!({
            "address": "t1",
            "name": "midmngmnt-host",
            "argv": ["bash"],
            "cwd": "/work",
            "state": "live"
        }))
        .unwrap();
        st.upsert_terminal(self_raw);
        let ids_after: Vec<String> = st.to_sessions().into_iter().map(|s| s.id).collect();
        assert_eq!(ids_after.len(), 2);
        assert!(!ids_after.contains(&"t1".to_string()));
    }

    #[test]
    fn resolve_self_terminal_id_handles_inherited_and_explicit_sessions() {
        // Default session with no --session override.
        assert_eq!(
            resolve_self_terminal_id_with(None, true, None, Some("t4")),
            Some("t4".to_string())
        );
        // Inherited named HC_SESSION when --session is omitted (None or blank).
        assert_eq!(
            resolve_self_terminal_id_with(None, true, Some("work"), Some("t4")),
            Some("t4".to_string())
        );
        assert_eq!(
            resolve_self_terminal_id_with(Some("  "), true, Some("work"), Some(" t4 ")),
            Some("t4".to_string())
        );
        // Explicitly matching --session.
        assert_eq!(
            resolve_self_terminal_id_with(Some("work"), true, Some("work"), Some("t4")),
            Some("t4".to_string())
        );
        // Explicitly different --session must NOT exclude HC_TERMINAL_ID.
        assert_eq!(
            resolve_self_terminal_id_with(Some("other"), true, Some("work"), Some("t4")),
            None
        );
        assert_eq!(
            resolve_self_terminal_id_with(Some("other"), true, None, Some("t4")),
            None
        );
        // Isolated env_overrides must NOT exclude HC_TERMINAL_ID.
        assert_eq!(
            resolve_self_terminal_id_with(None, false, Some("work"), Some("t4")),
            None
        );
        // Missing or blank HC_TERMINAL_ID returns None.
        assert_eq!(
            resolve_self_terminal_id_with(None, true, Some("work"), Some("   ")),
            None
        );
        assert_eq!(
            resolve_self_terminal_id_with(None, true, Some("work"), None),
            None
        );
    }
}
