use crate::emulator::{DEFAULT_COLS, DEFAULT_MAX_SCROLLBACK, DEFAULT_ROWS, TerminalEmulator};
use crate::palette::Palette;
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tracing::{debug, warn};

/// Framed wire protocol frame kinds for `herdr-core connect` (after `hello { framed: true }`).
/// Each frame has a 9-byte little-endian header: `channel: u32`, `kind: u8`, `len: u32`.
const FRAME_DATA: u8 = 0;
const FRAME_CREDIT: u8 = 1;
const FRAME_CLOSE: u8 = 2;
const FRAME_RESIZE: u8 = 3;

/// Configuration for attaching to a live `herdr-core` terminal via framed PTY streaming.
#[derive(Debug, Clone)]
pub struct HerdrAttachConfig {
    /// Path to `herdr-core` or `hc` binary. Auto-discovered if `None`.
    pub binary_path: Option<PathBuf>,
    /// Optional `HC_SESSION` name (`herdr-core connect --session <session>`).
    pub session: Option<String>,
    /// Optional extra environment overrides (primarily for isolated integration tests).
    pub env_overrides: Vec<(String, String)>,
    /// Initial requested viewer columns (used as emulator width if remote reports 0 or `!observe`).
    pub cols: u16,
    /// Initial requested viewer rows (used as emulator height if remote reports 0 or `!observe`).
    pub rows: u16,
    /// Observe-only attach (`observe: true`): watches the terminal without resizing it.
    pub observe: bool,
    /// Number of scrollback history lines to replay on attach (main screen only).
    pub history: usize,
    /// Terminal color palette.
    pub palette: Palette,
    /// Maximum scrollback history lines retained in the emulator.
    pub max_scrollback: usize,
}

impl Default for HerdrAttachConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            session: std::env::var("HC_SESSION").ok(),
            env_overrides: Vec::new(),
            cols: DEFAULT_COLS as u16,
            rows: DEFAULT_ROWS as u16,
            observe: true,
            history: 200,
            palette: Palette::ghostty_retro(),
            max_scrollback: DEFAULT_MAX_SCROLLBACK,
        }
    }
}

impl HerdrAttachConfig {
    /// Locate the `herdr-core` or `hc` binary on this machine.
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

/// Connection lifecycle status of a `HerdrAttachClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrAttachStatus {
    Connected,
    Closed(Option<String>),
    Error(String),
}

type PendingRpcMap = Arc<(Mutex<HashMap<u64, Option<Result<Value, String>>>>, Condvar)>;

/// Live framed PTY streaming client attached to a single `herdr-core` terminal.
///
/// Continuously feeds incoming raw VT/ANSI output bytes into a shared `Arc<Mutex<TerminalEmulator>>`
/// on a background thread, automatically replenishing `herdr-core` flow-control credits and
/// handling `RESIZE` / `CLOSE` frames.
///
/// Dropping or closing this client detaches cleanly and kills only the local `herdr-core connect`
/// pipe process — it NEVER stops the `herdr-core` server or the remote terminal.
pub struct HerdrAttachClient {
    terminal: String,
    stream_channel: u32,
    observe: bool,
    emulator: Arc<Mutex<TerminalEmulator>>,
    status: Arc<Mutex<HerdrAttachStatus>>,
    writer: Arc<Mutex<Option<ChildStdin>>>,
    pending_rpcs: PendingRpcMap,
    next_rpc_id: AtomicU64,
    closing: Arc<AtomicBool>,
    child: Mutex<Option<Child>>,
    reader_thread: Option<JoinHandle<()>>,
}

impl HerdrAttachClient {
    /// Spawn `herdr-core connect`, negotiate framed mode (`hello { generation: 1, framed: true }`),
    /// attach to `terminal`, and start streaming raw PTY bytes into an internal `TerminalEmulator`.
    pub fn attach(terminal: impl Into<String>, config: HerdrAttachConfig) -> Result<Self> {
        let terminal = terminal.into();
        let bin = config.resolve_binary()?;

        let mut cmd = Command::new(&bin);
        cmd.arg("connect");
        if let Some(sess) = &config.session {
            cmd.arg("--session").arg(sess);
        }
        for (k, v) in &config.env_overrides {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn `{} connect`", bin.display()))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Missing stdin on herdr-core connect"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Missing stdout on herdr-core connect"))?;
        let mut reader = BufReader::new(stdout);

        // 1. Plain JSON-RPC line handshake: request framed mode.
        let hello_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": {
                "generation": 1,
                "framed": true
            }
        });
        let mut hello_line = serde_json::to_string(&hello_req)?;
        hello_line.push('\n');
        stdin
            .write_all(hello_line.as_bytes())
            .context("Failed writing hello handshake to herdr-core")?;
        stdin
            .flush()
            .context("Failed flushing hello handshake to herdr-core")?;

        let mut reply_line = String::new();
        let n = reader
            .read_line(&mut reply_line)
            .context("Failed reading hello reply from herdr-core")?;
        if n == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("herdr-core connect closed during hello handshake"));
        }
        let hello_msg: Value = serde_json::from_str(reply_line.trim())
            .with_context(|| format!("Invalid hello JSON from herdr-core: {}", reply_line.trim()))?;
        if let Some(err) = hello_msg.get("error") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("herdr-core hello failed: {err}"));
        }
        let framed_ok = hello_msg
            .get("result")
            .and_then(|r| r.get("framed"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !framed_ok {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("herdr-core did not enable framed mode"));
        }

        // 2. Framed JSON-RPC `terminal.attach` on channel 0.
        let attach_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "terminal.attach",
            "params": {
                "terminal": terminal,
                "cols": config.cols,
                "rows": config.rows,
                "observe": config.observe,
                "history": config.history,
                "resize_notifications": true
            }
        });
        let attach_bytes = serde_json::to_vec(&attach_req)?;
        write_frame(&mut stdin, 0, FRAME_DATA, &attach_bytes)
            .context("Failed sending framed terminal.attach request")?;

        // Read frames until we receive the id=2 RPC response on channel 0.
        let mut attach_result: Option<Value> = None;
        let mut early_frames: Vec<(u32, u8, Vec<u8>)> = Vec::new();
        while attach_result.is_none() {
            let Some((ch, kind, payload)) = read_frame(&mut reader)? else {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!(
                    "herdr-core closed before answering terminal.attach"
                ));
            };
            if ch == 0 && kind == FRAME_DATA {
                let msg: Value = serde_json::from_slice(&payload)
                    .context("Invalid framed JSON-RPC reply on channel 0")?;
                if msg.get("id").and_then(|v| v.as_u64()) == Some(2) {
                    if let Some(err) = msg.get("error") {
                        let _ = child.kill();
                        let _ = child.wait();
                        let kind_s = err
                            .get("data")
                            .and_then(|d| d.get("kind"))
                            .and_then(|k| k.as_str())
                            .unwrap_or("rpc_error");
                        let text = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("unknown error");
                        return Err(anyhow!("terminal.attach failed ({kind_s}): {text}"));
                    }
                    attach_result = Some(msg.get("result").cloned().unwrap_or(Value::Null));
                }
            } else {
                early_frames.push((ch, kind, payload));
            }
        }

        let attach_result = attach_result.unwrap();
        let stream_channel = attach_result
            .get("channel")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| anyhow!("terminal.attach response missing `channel`"))?
            as u32;

        // Match the remote terminal's actual dimensions in observe mode so cursor positioning
        // from the first paint aligns 1:1 with the real PTY grid.
        let remote_cols = attach_result
            .get("terminal")
            .and_then(|t| t.get("cols"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let remote_rows = attach_result
            .get("terminal")
            .and_then(|t| t.get("rows"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;

        let init_cols = if config.observe && remote_cols > 0 {
            remote_cols
        } else {
            config.cols.max(1) as usize
        };
        let init_rows = if config.observe && remote_rows > 0 {
            remote_rows
        } else {
            config.rows.max(1) as usize
        };

        let emulator = Arc::new(Mutex::new(TerminalEmulator::with_options(
            init_cols,
            init_rows,
            config.max_scrollback,
            config.palette,
        )));
        let status = Arc::new(Mutex::new(HerdrAttachStatus::Connected));
        let writer = Arc::new(Mutex::new(Some(stdin)));
        let pending_rpcs: PendingRpcMap = Arc::new((Mutex::new(HashMap::new()), Condvar::new()));
        let closing = Arc::new(AtomicBool::new(false));

        // Process any stream frames that arrived ahead of the RPC reply.
        for (ch, kind, payload) in early_frames {
            handle_stream_frame(
                ch,
                kind,
                &payload,
                stream_channel,
                &emulator,
                &writer,
                &status,
            );
        }

        // Spawn background streaming reader thread.
        let bg_emulator = Arc::clone(&emulator);
        let bg_status = Arc::clone(&status);
        let bg_writer = Arc::clone(&writer);
        let bg_pending = Arc::clone(&pending_rpcs);
        let bg_closing = Arc::clone(&closing);
        let term_name = terminal.clone();

        let reader_thread = thread::Builder::new()
            .name(format!("mid-term-attach-{term_name}"))
            .spawn(move || {
                reader_loop(
                    reader,
                    stream_channel,
                    bg_emulator,
                    bg_status,
                    bg_writer,
                    bg_pending,
                    bg_closing,
                );
            })
            .context("Failed spawning mid-term attach reader thread")?;

        Ok(Self {
            terminal,
            stream_channel,
            observe: config.observe,
            emulator,
            status,
            writer,
            pending_rpcs,
            next_rpc_id: AtomicU64::new(3),
            closing,
            child: Mutex::new(Some(child)),
            reader_thread: Some(reader_thread),
        })
    }

    /// The terminal address/name this client is attached to.
    pub fn terminal_id(&self) -> &str {
        &self.terminal
    }

    /// Shared handle to the live `TerminalEmulator` fed by the background thread.
    pub fn emulator(&self) -> Arc<Mutex<TerminalEmulator>> {
        Arc::clone(&self.emulator)
    }

    /// Convenience helper to inspect the live `TerminalEmulator` under lock.
    pub fn with_emulator<R>(&self, f: impl FnOnce(&TerminalEmulator) -> R) -> R {
        let guard = self.emulator.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    /// Current attach lifecycle status.
    pub fn status(&self) -> HerdrAttachStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Returns `true` while the stream is open and actively receiving PTY frames.
    pub fn is_connected(&self) -> bool {
        matches!(self.status(), HerdrAttachStatus::Connected)
    }

    /// Send named keys via `herdr-core`'s `terminal.keys` RPC on channel 0
    /// (e.g. `&["enter"]`, `&["ctrl+c"]`, `&["up", "enter"]`).
    /// Works in both `observe: true` and `observe: false` modes!
    pub fn send_keys(&self, keys: &[&str]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let params = json!({
            "terminal": self.terminal,
            "keys": keys,
        });
        self.call_rpc("terminal.keys", params, Duration::from_secs(10))?;
        Ok(())
    }

    /// Send raw bytes directly to the PTY stream channel (requires `observe: false`),
    /// or falls back to `terminal.keys` RPC when attached in `observe: true` mode.
    pub fn send_input(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.observe {
            let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            let stdin = guard
                .as_mut()
                .ok_or_else(|| anyhow!("Attach stream is closed"))?;
            write_frame(stdin, self.stream_channel, FRAME_DATA, bytes)
                .context("Failed writing raw input DATA frame")?;
            return Ok(());
        }

        // In observe-only mode, `herdr-core` does not accept typing on the stream channel,
        // so translate printable UTF-8/common control bytes into `terminal.keys` key names.
        let key_names = bytes_to_key_names(bytes);
        if key_names.is_empty() {
            return Ok(());
        }
        let refs: Vec<&str> = key_names.iter().map(String::as_str).collect();
        self.send_keys(&refs)
    }

    /// Request a remote PTY resize (only meaningful when attached with `observe: false`).
    pub fn send_resize(&self, cols: u16, rows: u16) -> Result<()> {
        if self.observe {
            return Ok(());
        }
        let mut payload = [0u8; 4];
        payload[0..2].copy_from_slice(&cols.to_le_bytes());
        payload[2..4].copy_from_slice(&rows.to_le_bytes());
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let stdin = guard
            .as_mut()
            .ok_or_else(|| anyhow!("Attach stream is closed"))?;
        write_frame(stdin, self.stream_channel, FRAME_RESIZE, &payload)
            .context("Failed writing RESIZE frame")?;
        drop(guard);
        if let Ok(mut emu) = self.emulator.lock() {
            emu.resize(cols as usize, rows as usize);
        }
        Ok(())
    }

    fn call_rpc(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let bytes = serde_json::to_vec(&req)?;

        {
            let (lock, _) = &*self.pending_rpcs;
            let mut map = lock.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(id, None);
        }

        {
            let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            let Some(stdin) = guard.as_mut() else {
                let (lock, _) = &*self.pending_rpcs;
                lock.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return Err(anyhow!("herdr-core attach connection closed"));
            };
            if let Err(e) = write_frame(stdin, 0, FRAME_DATA, &bytes) {
                let (lock, _) = &*self.pending_rpcs;
                lock.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return Err(e).context("Failed writing framed RPC request");
            }
        }

        let (lock, cvar) = &*self.pending_rpcs;
        let mut map = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(Some(res)) = map.get(&id) {
                let res = res.clone();
                map.remove(&id);
                return res.map_err(|e| anyhow!(e));
            }
            if !self.is_connected() && !matches!(map.get(&id), Some(Some(_))) {
                map.remove(&id);
                return Err(anyhow!("herdr-core attach stream closed while awaiting RPC"));
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                map.remove(&id);
                return Err(anyhow!("Timed out waiting for `{method}` RPC reply"));
            }
            let (guard, wait_res) = cvar
                .wait_timeout(map, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            map = guard;
            if wait_res.timed_out() && !matches!(map.get(&id), Some(Some(_))) {
                map.remove(&id);
                return Err(anyhow!("Timed out waiting for `{method}` RPC reply"));
            }
        }
    }

    /// Cleanly detach from the terminal and shut down the local `herdr-core connect` pipe.
    /// Never stops the `herdr-core` server or the remote terminal.
    pub fn close(&mut self) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        // Best-effort CLOSE frame on the stream channel, then drop stdin to signal EOF.
        {
            let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut stdin) = guard.take() {
                let _ = write_frame(&mut stdin, self.stream_channel, FRAME_CLOSE, &[]);
                let _ = stdin.flush();
            }
        }
        // Terminate ONLY our local `herdr-core connect` pipe child process.
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        let (_, cvar) = &*self.pending_rpcs;
        cvar.notify_all();
    }
}

impl Drop for HerdrAttachClient {
    fn drop(&mut self) {
        self.close();
    }
}

fn reader_loop(
    mut reader: BufReader<ChildStdout>,
    stream_channel: u32,
    emulator: Arc<Mutex<TerminalEmulator>>,
    status: Arc<Mutex<HerdrAttachStatus>>,
    writer: Arc<Mutex<Option<ChildStdin>>>,
    pending_rpcs: PendingRpcMap,
    closing: Arc<AtomicBool>,
) {
    loop {
        match read_frame(&mut reader) {
            Ok(Some((ch, kind, payload))) => {
                if ch == 0 && kind == FRAME_DATA {
                    if let Ok(msg) = serde_json::from_slice::<Value>(&payload)
                        && let Some(id) = msg.get("id").and_then(|v| v.as_u64())
                    {
                        let outcome = if let Some(err) = msg.get("error") {
                            Err(format!("RPC error: {err}"))
                        } else {
                            Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                        };
                        let (lock, cvar) = &*pending_rpcs;
                        let mut map = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(slot) = map.get_mut(&id) {
                            *slot = Some(outcome);
                            cvar.notify_all();
                        }
                    }
                    continue;
                }

                let closed = handle_stream_frame(
                    ch,
                    kind,
                    &payload,
                    stream_channel,
                    &emulator,
                    &writer,
                    &status,
                );
                if closed {
                    break;
                }
            }
            Ok(None) => {
                if !closing.load(Ordering::SeqCst) {
                    let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(*st, HerdrAttachStatus::Connected) {
                        *st = HerdrAttachStatus::Closed(None);
                    }
                }
                break;
            }
            Err(e) => {
                if !closing.load(Ordering::SeqCst) {
                    warn!("mid-term attach reader error: {e}");
                    let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(*st, HerdrAttachStatus::Connected) {
                        *st = HerdrAttachStatus::Error(e.to_string());
                    }
                }
                break;
            }
        }
    }

    let (_, cvar) = &*pending_rpcs;
    cvar.notify_all();
}

/// Process a single non-channel-0 frame. Returns `true` if the stream closed.
fn handle_stream_frame(
    ch: u32,
    kind: u8,
    payload: &[u8],
    stream_channel: u32,
    emulator: &Arc<Mutex<TerminalEmulator>>,
    writer: &Arc<Mutex<Option<ChildStdin>>>,
    status: &Arc<Mutex<HerdrAttachStatus>>,
) -> bool {
    if ch != stream_channel {
        return false;
    }

    match kind {
        FRAME_DATA => {
            if !payload.is_empty() {
                if let Ok(mut emu) = emulator.lock() {
                    emu.feed_bytes(payload);
                }
                // Replenish flow-control credit immediately so herdr-core keeps streaming.
                let credit = (payload.len() as u32).to_le_bytes();
                if let Ok(mut w) = writer.lock()
                    && let Some(stdin) = w.as_mut()
                {
                    let _ = write_frame(stdin, stream_channel, FRAME_CREDIT, &credit);
                }
            }
            false
        }
        FRAME_RESIZE => {
            if payload.len() >= 4 {
                let cols = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let rows = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                debug!("mid-term received RESIZE frame: {cols}x{rows}");
                if cols > 0 && rows > 0 && let Ok(mut emu) = emulator.lock() {
                    emu.resize(cols, rows);
                }
            }
            false
        }
        FRAME_CLOSE => {
            let reason = if payload.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(payload).into_owned())
            };
            debug!("mid-term received CLOSE frame: {:?}", reason);
            if let Ok(mut st) = status.lock() {
                *st = HerdrAttachStatus::Closed(reason);
            }
            true
        }
        _ => false,
    }
}

fn write_frame<W: Write>(w: &mut W, channel: u32, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut header = [0u8; 9];
    header[0..4].copy_from_slice(&channel.to_le_bytes());
    header[4] = kind;
    header[5..9].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&header)?;
    if !payload.is_empty() {
        w.write_all(payload)?;
    }
    w.flush()
}

fn read_frame<R: Read>(r: &mut R) -> std::io::Result<Option<(u32, u8, Vec<u8>)>> {
    let mut header = [0u8; 9];
    let mut read_so_far = 0;
    while read_so_far < header.len() {
        match r.read(&mut header[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated frame header",
                ));
            }
            Ok(n) => read_so_far += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let channel = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let kind = header[4];
    let len = u32::from_le_bytes([header[5], header[6], header[7], header[8]]) as usize;
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok(Some((channel, kind, payload)))
}

fn bytes_to_key_names(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let s = String::from_utf8_lossy(bytes);
    for ch in s.chars() {
        match ch {
            '\r' | '\n' => out.push("enter".to_string()),
            '\t' => out.push("tab".to_string()),
            '\x1b' => out.push("esc".to_string()),
            '\x08' | '\x7f' => out.push("backspace".to_string()),
            '\x03' => out.push("ctrl+c".to_string()),
            '\x04' => out.push("ctrl+d".to_string()),
            ' ' => out.push("space".to_string()),
            c if !c.is_control() => out.push(c.to_string()),
            _ => {}
        }
    }
    out
}
