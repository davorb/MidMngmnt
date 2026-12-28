use crate::config::FactoryConfig;
use crate::model::Card;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Environment variable overriding/prepending Antigravity brain directories
/// (supports platform path list separator, e.g. `:` on Unix; matches `mid-core`).
pub const ENV_AG_BRAIN_DIR: &str = "MID_AG_BRAIN_DIR";

/// Environment variable overriding/prepending Claude Code `projects` directories.
pub const ENV_CLAUDE_PROJECTS_DIR: &str = "MID_CLAUDE_PROJECTS_DIR";

/// Environment variable overriding Codex home directory (containing `sessions/`).
pub const ENV_CODEX_HOME: &str = "MID_CODEX_HOME";

const HEADER_SCAN_MAX_BYTES: usize = 128 * 1024;
const CLOCK_SKEW_MARGIN_SECS: i64 = 120;

/// Per-million-token USD pricing rates for a model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricing {
    /// Non-cached input token price in USD per 1M tokens.
    pub input_per_mtok: f64,
    /// Output token price in USD per 1M tokens.
    pub output_per_mtok: f64,
    /// Prompt cache read price in USD per 1M tokens.
    pub cache_read_per_mtok: f64,
    /// Prompt cache creation/write price in USD per 1M tokens.
    pub cache_write_per_mtok: f64,
}

impl ModelPricing {
    /// Estimate USD cost from disjoint token buckets.
    pub fn estimate_cost_usd(
        &self,
        uncached_input_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        output_tokens: u64,
    ) -> f64 {
        let in_cost = (uncached_input_tokens as f64 / 1_000_000.0) * self.input_per_mtok;
        let cr_cost = (cache_read_tokens as f64 / 1_000_000.0) * self.cache_read_per_mtok;
        let cw_cost = (cache_write_tokens as f64 / 1_000_000.0) * self.cache_write_per_mtok;
        let out_cost = (output_tokens as f64 / 1_000_000.0) * self.output_per_mtok;
        (in_cost + cr_cost + cw_cost + out_cost).max(0.0)
    }

    /// Estimate USD cost when only a combined total token count is available (e.g. plain-text
    /// `codex exec` `tokens used` footer without input/output split). Uses an 80/20 input/output
    /// blend typical of coding-agent turns.
    pub fn estimate_blended_cost_usd(&self, total_tokens: u64) -> f64 {
        let blended_per_mtok = self.input_per_mtok * 0.80 + self.output_per_mtok * 0.20;
        ((total_tokens as f64 / 1_000_000.0) * blended_per_mtok).max(0.0)
    }
}

/// Resolve per-1M-token USD pricing from an observed model identifier and harness family.
pub fn pricing_for_model(harness: &str, model: Option<&str>) -> ModelPricing {
    let m = model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    if let Some(ref name) = m {
        // --- Anthropic Claude models ---
        if name.contains("claude") || name.contains("opus") || name.contains("sonnet") || name.contains("haiku") || name.contains("fable") {
            if name.contains("opus") {
                return ModelPricing {
                    input_per_mtok: 15.0,
                    output_per_mtok: 75.0,
                    cache_read_per_mtok: 1.50,
                    cache_write_per_mtok: 18.75,
                };
            }
            if name.contains("haiku") {
                return ModelPricing {
                    input_per_mtok: 0.80,
                    output_per_mtok: 4.0,
                    cache_read_per_mtok: 0.08,
                    cache_write_per_mtok: 1.00,
                };
            }
            // Sonnet / Fable / default Claude tier
            return ModelPricing {
                input_per_mtok: 3.0,
                output_per_mtok: 15.0,
                cache_read_per_mtok: 0.30,
                cache_write_per_mtok: 3.75,
            };
        }

        // --- Google Gemini / Antigravity models ---
        if name.contains("gemini")
            || name.contains("neon")
            || name.contains("helium")
            || name.contains("carbon")
            || name.contains("hydrogen")
            || name.contains("argon")
            || name.contains("orchestrator")
        {
            if name.contains("flash-lite") || name.contains("flash_lite") {
                return ModelPricing {
                    input_per_mtok: 0.075,
                    output_per_mtok: 0.30,
                    cache_read_per_mtok: 0.01875,
                    cache_write_per_mtok: 0.075,
                };
            }
            if name.contains("flash") {
                return ModelPricing {
                    input_per_mtok: 0.15,
                    output_per_mtok: 0.60,
                    cache_read_per_mtok: 0.0375,
                    cache_write_per_mtok: 0.15,
                };
            }
            // Gemini Pro / Neon / flagship Antigravity tier
            return ModelPricing {
                input_per_mtok: 1.25,
                output_per_mtok: 10.0,
                cache_read_per_mtok: 0.3125,
                cache_write_per_mtok: 1.25,
            };
        }

        // --- OpenAI / Codex models ---
        if name.contains("codex-mini")
            || name.contains("o4-mini")
            || name.contains("o3-mini")
            || name.contains("gpt-4.1-mini")
            || name.contains("gpt-5-mini")
            || name.contains("mini")
        {
            return ModelPricing {
                input_per_mtok: 1.50,
                output_per_mtok: 6.0,
                cache_read_per_mtok: 0.375,
                cache_write_per_mtok: 1.50,
            };
        }
        if name.contains("gpt-4o") {
            return ModelPricing {
                input_per_mtok: 2.50,
                output_per_mtok: 10.0,
                cache_read_per_mtok: 1.25,
                cache_write_per_mtok: 2.50,
            };
        }
        if name.contains("codex")
            || name.contains("gpt-5")
            || name.contains("gpt-4.1")
            || name.starts_with("o1")
            || name.starts_with("o3")
            || name.starts_with("o4")
        {
            return ModelPricing {
                input_per_mtok: 2.0,
                output_per_mtok: 8.0,
                cache_read_per_mtok: 0.50,
                cache_write_per_mtok: 2.0,
            };
        }
    }

    // Harness-level defaults when model identifier is absent or unrecognized.
    match harness.trim().to_ascii_lowercase().as_str() {
        "claude" => ModelPricing {
            input_per_mtok: 3.0,
            output_per_mtok: 15.0,
            cache_read_per_mtok: 0.30,
            cache_write_per_mtok: 3.75,
        },
        "codex" => ModelPricing {
            input_per_mtok: 2.0,
            output_per_mtok: 8.0,
            cache_read_per_mtok: 0.50,
            cache_write_per_mtok: 2.0,
        },
        _ => ModelPricing {
            input_per_mtok: 1.25,
            output_per_mtok: 10.0,
            cache_read_per_mtok: 0.3125,
            cache_write_per_mtok: 1.25,
        },
    }
}

/// Cumulative token & cost snapshot extracted from a single harness transcript, session JSONL,
/// or CLI output stream.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    /// Stable unique key per session/file for idempotent SQLite persistence
    /// (e.g. `"agy:<conv_id>"`, `"claude:<session_id>"`, `"codex:<session_or_log_id>"`).
    pub source_key: String,
    /// Normalized harness family (`"agy"`, `"claude"`, `"codex"`).
    pub harness: String,
    /// Optional resumable harness session/conversation ID discovered from the source.
    pub harness_session_id: Option<String>,
    /// Most recent model name observed in the transcript/output.
    pub model: Option<String>,
    /// Cumulative total input tokens (including cached input tokens).
    pub input_tokens: u64,
    /// Cumulative output tokens.
    pub output_tokens: u64,
    /// Subset of `input_tokens` served from prompt cache.
    pub cache_read_tokens: u64,
    /// Subset of `input_tokens` written to prompt cache.
    pub cache_write_tokens: u64,
    /// Cumulative estimated (or explicitly reported) USD cost for this source.
    pub cost_usd: f64,
}

impl UsageSnapshot {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    pub fn has_usage(&self) -> bool {
        self.input_tokens > 0 || self.output_tokens > 0 || self.cost_usd > 0.0
    }
}

/// Supported harness families for automatic usage ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageHarnessFamily {
    Agy,
    Claude,
    Codex,
}

impl UsageHarnessFamily {
    pub fn as_str(&self) -> &'static str {
        match self {
            UsageHarnessFamily::Agy => "agy",
            UsageHarnessFamily::Claude => "claude",
            UsageHarnessFamily::Codex => "codex",
        }
    }

    /// Infer harness family from harness name and optional configured executable.
    pub fn detect(harness_name: &str, executable: Option<&str>) -> Option<Self> {
        for candidate in [Some(harness_name), executable] {
            let Some(raw) = candidate else {
                continue;
            };
            let base = Path::new(raw.trim())
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(raw.trim())
                .to_ascii_lowercase();
            if base == "agy" || base.starts_with("agy-") || base.contains("antigravity") {
                return Some(Self::Agy);
            }
            if base == "claude" || base.starts_with("claude-") || base.starts_with("claude_") {
                return Some(Self::Claude);
            }
            if base == "codex" || base.starts_with("codex-") || base.starts_with("codex_") {
                return Some(Self::Codex);
            }
        }
        None
    }
}

/// Configurable on-disk locations for discovering `agy`, `claude`, and `codex` usage telemetry.
#[derive(Debug, Clone)]
pub struct UsageDiscoveryConfig {
    /// Antigravity brain directories containing `<conv-id>/.system_generated/logs/transcript.jsonl`.
    pub agy_brain_dirs: Vec<PathBuf>,
    /// Claude Code project roots containing `<encoded-cwd>/<session-id>.jsonl`.
    pub claude_projects_dirs: Vec<PathBuf>,
    /// Codex home directories containing `sessions/YYYY/MM/DD/rollout-*.jsonl`.
    pub codex_home_dirs: Vec<PathBuf>,
}

impl Default for UsageDiscoveryConfig {
    fn default() -> Self {
        Self {
            agy_brain_dirs: default_agy_brain_dirs(),
            claude_projects_dirs: default_claude_projects_dirs(),
            codex_home_dirs: default_codex_home_dirs(),
        }
    }
}

impl UsageDiscoveryConfig {
    /// Construct an isolated discovery config (ideal for deterministic unit/integration tests
    /// without reading `$HOME` or mutating process environment variables).
    pub fn isolated(
        agy_brain_dirs: Vec<PathBuf>,
        claude_projects_dirs: Vec<PathBuf>,
        codex_home_dirs: Vec<PathBuf>,
    ) -> Self {
        Self {
            agy_brain_dirs,
            claude_projects_dirs,
            codex_home_dirs,
        }
    }
}

/// Resolve default Antigravity brain directories:
/// `$MID_AG_BRAIN_DIR` (if set), `~/.gemini/antigravity-cli/brain`, `~/.gemini/antigravity/brain`.
pub fn default_agy_brain_dirs() -> Vec<PathBuf> {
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
            let p = home.join(rel);
            if seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
    }
    dirs
}

/// Resolve default Claude Code project directories:
/// `$MID_CLAUDE_PROJECTS_DIR`, `$CLAUDE_CONFIG_DIR/projects`, `~/.claude/projects`.
pub fn default_claude_projects_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    if let Some(raw) = std::env::var_os(ENV_CLAUDE_PROJECTS_DIR) {
        for p in std::env::split_paths(&raw) {
            if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
    }
    if let Some(raw) = std::env::var_os("CLAUDE_CONFIG_DIR")
        && !raw.is_empty()
    {
        let p = PathBuf::from(raw).join("projects");
        if seen.insert(p.clone()) {
            dirs.push(p);
        }
    }
    if let Some(home) = user_home_dir() {
        let p = home.join(".claude").join("projects");
        if seen.insert(p.clone()) {
            dirs.push(p);
        }
    }
    dirs
}

/// Resolve default Codex home directories:
/// `$MID_CODEX_HOME`, `$CODEX_HOME`, `~/.codex`.
pub fn default_codex_home_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for env_var in [ENV_CODEX_HOME, "CODEX_HOME"] {
        if let Some(raw) = std::env::var_os(env_var) {
            for p in std::env::split_paths(&raw) {
                if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
                    dirs.push(p);
                }
            }
        }
    }
    if let Some(home) = user_home_dir() {
        let p = home.join(".codex");
        if seen.insert(p.clone()) {
            dirs.push(p);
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

/// Encode a filesystem path into Claude Code's `~/.claude/projects/<slug>` directory name
/// (replacing path separators, dots, and other non-alphanumeric characters with `-`).
pub fn claude_project_slug(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = if raw == "/" {
        raw.as_ref()
    } else {
        raw.trim_end_matches(['/', '\\'])
    };
    trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Extract a MidMngmnt Kanban card ID from a factory prompt header (e.g. `- **Card ID:** \`card-...\``).
pub fn extract_card_id_from_prompt(text: &str) -> Option<String> {
    for marker in ["**Card ID:** `", "Card ID: `", "Card ID: "] {
        if let Some(idx) = text.find(marker) {
            let rest = &text[idx + marker.len()..];
            let token: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if token.starts_with("card-") && token.len() > 5 {
                return Some(token);
            }
        }
    }
    if text.contains("mid-factory") {
        for sub in ["board review ", "board block ", "board fail ", "board pre-review-pass "] {
            if let Some(idx) = text.find(sub) {
                let rest = &text[idx + sub.len()..];
                let token: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if token.starts_with("card-") && token.len() > 5 {
                    return Some(token);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 1. Antigravity (`agy`) transcript.jsonl parser
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct AgyStepUsage {
    model: Option<String>,
    uncached_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    explicit_cost_usd: Option<f64>,
}

/// Parse cumulative token & cost usage from an Antigravity (`agy`) JSONL transcript string.
///
/// In `agy` transcripts (`<brain>/<conv-id>/.system_generated/logs/transcript.jsonl`), each
/// `PLANNER_RESPONSE` step records disjoint `input_tokens` (uncached), `cache_read_tokens`,
/// optional `cache_write_tokens`, `output_tokens`, and `model`.
pub fn parse_agy_transcript(conversation_id: &str, content: &str) -> UsageSnapshot {
    let mut by_step: HashMap<u64, AgyStepUsage> = HashMap::new();
    let mut fallback_idx: u64 = u64::MAX / 2;
    let mut latest_model: Option<String> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let uncached_input = json_u64(&obj, &["input_tokens", "prompt_tokens"]).unwrap_or(0);
        let cache_read =
            json_u64(&obj, &["cache_read_tokens", "cache_read_input_tokens", "cached_tokens"])
                .unwrap_or(0);
        let cache_write =
            json_u64(&obj, &["cache_write_tokens", "cache_creation_input_tokens", "cache_creation_tokens"])
                .unwrap_or(0);
        let output = json_u64(&obj, &["output_tokens", "completion_tokens"]).unwrap_or(0);
        let explicit_cost = json_f64(&obj, &["cost_usd", "costUSD"]);
        let model = obj
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(ref m) = model {
            latest_model = Some(m.clone());
        }

        if uncached_input == 0
            && cache_read == 0
            && cache_write == 0
            && output == 0
            && explicit_cost.is_none()
        {
            continue;
        }

        let key = obj.get("step_index").and_then(|v| v.as_u64()).unwrap_or_else(|| {
            let k = fallback_idx;
            fallback_idx = fallback_idx.saturating_add(1);
            k
        });

        let entry = by_step.entry(key).or_default();
        if model.is_some() {
            entry.model = model;
        }
        entry.uncached_input = entry.uncached_input.max(uncached_input);
        entry.cache_read = entry.cache_read.max(cache_read);
        entry.cache_write = entry.cache_write.max(cache_write);
        entry.output = entry.output.max(output);
        if let Some(c) = explicit_cost {
            entry.explicit_cost_usd = Some(entry.explicit_cost_usd.map_or(c, |prev| prev.max(c)));
        }
    }

    let mut total_input: u64 = 0;
    let mut total_output: u64 = 0;
    let mut total_cache_read: u64 = 0;
    let mut total_cache_write: u64 = 0;
    let mut total_cost: f64 = 0.0;

    for step in by_step.values() {
        let step_in = step
            .uncached_input
            .saturating_add(step.cache_read)
            .saturating_add(step.cache_write);
        total_input = total_input.saturating_add(step_in);
        total_output = total_output.saturating_add(step.output);
        total_cache_read = total_cache_read.saturating_add(step.cache_read);
        total_cache_write = total_cache_write.saturating_add(step.cache_write);

        let step_cost = step.explicit_cost_usd.unwrap_or_else(|| {
            let pricing = pricing_for_model("agy", step.model.as_deref().or(latest_model.as_deref()));
            pricing.estimate_cost_usd(
                step.uncached_input,
                step.cache_read,
                step.cache_write,
                step.output,
            )
        });
        total_cost += step_cost;
    }

    let conv_id = conversation_id.trim().to_string();
    UsageSnapshot {
        source_key: format!("agy:{conv_id}"),
        harness: "agy".to_string(),
        harness_session_id: (!conv_id.is_empty()).then_some(conv_id),
        model: latest_model,
        input_tokens: total_input,
        output_tokens: total_output,
        cache_read_tokens: total_cache_read,
        cache_write_tokens: total_cache_write,
        cost_usd: total_cost,
    }
}

/// Parse an Antigravity (`agy`) transcript file from disk.
pub fn parse_agy_transcript_file(conversation_id: &str, path: &Path) -> Option<UsageSnapshot> {
    let content = fs::read_to_string(path).ok()?;
    Some(parse_agy_transcript(conversation_id, &content))
}

// ---------------------------------------------------------------------------
// 2. Claude Code (`claude`) session JSONL parser
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ClaudeMessageUsage {
    model: Option<String>,
    uncached_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    explicit_cost_usd: Option<f64>,
}

/// Parse cumulative token & cost usage from a Claude Code session JSONL stream.
///
/// Claude Code emits multiple JSONL rows per assistant message (one per thinking/text/tool_use
/// content block) sharing the same `message.id` and repeating `message.usage`. We deduplicate
/// strictly by `message.id` (falling back to `requestId`, `uuid`, or line number), retaining
/// the highest reported token counts per message so usage is never double-counted.
pub fn parse_claude_session_jsonl(fallback_session_id: &str, content: &str) -> UsageSnapshot {
    let mut by_msg: HashMap<String, ClaudeMessageUsage> = HashMap::new();
    let mut discovered_session_id: Option<String> = None;
    let mut latest_model: Option<String> = None;
    let mut result_total_cost: Option<f64> = None;
    let mut result_usage_fallback: Option<ClaudeMessageUsage> = None;

    for (line_idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if discovered_session_id.is_none()
            && let Some(sid) = obj
                .get("sessionId")
                .or_else(|| obj.get("session_id"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            discovered_session_id = Some(sid.to_string());
        }

        let row_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if row_type == "result" {
            if let Some(tc) = json_f64(&obj, &["total_cost_usd", "costUSD", "cost_usd"]) {
                result_total_cost = Some(result_total_cost.map_or(tc, |prev| prev.max(tc)));
            }
            if let Some(usage) = obj.get("usage").and_then(|v| v.as_object()) {
                let u_in = map_u64(usage, &["input_tokens"]).unwrap_or(0);
                let u_cr = map_u64(usage, &["cache_read_input_tokens", "cache_read_tokens"]).unwrap_or(0);
                let u_cw = map_u64(usage, &["cache_creation_input_tokens", "cache_write_tokens"]).unwrap_or(0);
                let u_out = map_u64(usage, &["output_tokens"]).unwrap_or(0);
                if u_in > 0 || u_cr > 0 || u_cw > 0 || u_out > 0 {
                    result_usage_fallback = Some(ClaudeMessageUsage {
                        model: latest_model.clone(),
                        uncached_input: u_in,
                        cache_read: u_cr,
                        cache_write: u_cw,
                        output: u_out,
                        explicit_cost_usd: result_total_cost,
                    });
                }
            }
            continue;
        }

        let msg_obj = obj.get("message").and_then(|v| v.as_object());
        let usage_obj = msg_obj
            .and_then(|m| m.get("usage"))
            .or_else(|| obj.get("usage"))
            .and_then(|v| v.as_object());

        let Some(usage) = usage_obj else {
            continue;
        };

        let uncached_input = map_u64(usage, &["input_tokens"]).unwrap_or(0);
        let cache_read =
            map_u64(usage, &["cache_read_input_tokens", "cache_read_tokens"]).unwrap_or(0);
        let cache_write =
            map_u64(usage, &["cache_creation_input_tokens", "cache_write_tokens"]).unwrap_or(0);
        let output = map_u64(usage, &["output_tokens"]).unwrap_or(0);
        let explicit_cost = json_f64(&obj, &["costUSD", "cost_usd"]);

        if uncached_input == 0
            && cache_read == 0
            && cache_write == 0
            && output == 0
            && explicit_cost.is_none()
        {
            continue;
        }

        let model = msg_obj
            .and_then(|m| m.get("model"))
            .or_else(|| obj.get("model"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref m) = model {
            latest_model = Some(m.clone());
        }

        let dedup_key = msg_obj
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| format!("msg:{id}"))
            .or_else(|| {
                obj.get("requestId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| format!("req:{id}"))
            })
            .or_else(|| {
                obj.get("uuid")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| format!("uuid:{id}"))
            })
            .unwrap_or_else(|| format!("line:{line_idx}"));

        let entry = by_msg.entry(dedup_key).or_default();
        if model.is_some() {
            entry.model = model;
        }
        entry.uncached_input = entry.uncached_input.max(uncached_input);
        entry.cache_read = entry.cache_read.max(cache_read);
        entry.cache_write = entry.cache_write.max(cache_write);
        entry.output = entry.output.max(output);
        if let Some(c) = explicit_cost {
            entry.explicit_cost_usd = Some(entry.explicit_cost_usd.map_or(c, |prev| prev.max(c)));
        }
    }

    if by_msg.is_empty()
        && let Some(fallback) = result_usage_fallback
    {
        by_msg.insert("result".to_string(), fallback);
    }

    let mut total_input: u64 = 0;
    let mut total_output: u64 = 0;
    let mut total_cache_read: u64 = 0;
    let mut total_cache_write: u64 = 0;
    let mut total_cost: f64 = 0.0;
    let mut any_explicit_msg_cost = false;

    for msg in by_msg.values() {
        let msg_in = msg
            .uncached_input
            .saturating_add(msg.cache_read)
            .saturating_add(msg.cache_write);
        total_input = total_input.saturating_add(msg_in);
        total_output = total_output.saturating_add(msg.output);
        total_cache_read = total_cache_read.saturating_add(msg.cache_read);
        total_cache_write = total_cache_write.saturating_add(msg.cache_write);

        if let Some(c) = msg.explicit_cost_usd {
            any_explicit_msg_cost = true;
            total_cost += c;
        } else {
            let pricing =
                pricing_for_model("claude", msg.model.as_deref().or(latest_model.as_deref()));
            total_cost += pricing.estimate_cost_usd(
                msg.uncached_input,
                msg.cache_read,
                msg.cache_write,
                msg.output,
            );
        }
    }

    if let Some(rc) = result_total_cost
        && (!any_explicit_msg_cost || rc > total_cost)
    {
        total_cost = rc;
    }

    let session_id = discovered_session_id
        .unwrap_or_else(|| fallback_session_id.trim().to_string());
    UsageSnapshot {
        source_key: format!("claude:{session_id}"),
        harness: "claude".to_string(),
        harness_session_id: (!session_id.is_empty()).then_some(session_id),
        model: latest_model,
        input_tokens: total_input,
        output_tokens: total_output,
        cache_read_tokens: total_cache_read,
        cache_write_tokens: total_cache_write,
        cost_usd: total_cost,
    }
}

/// Parse a Claude Code session JSONL file from disk.
pub fn parse_claude_session_file(path: &Path) -> Option<UsageSnapshot> {
    let fallback_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");
    let content = fs::read_to_string(path).ok()?;
    Some(parse_claude_session_jsonl(fallback_id, &content))
}

// ---------------------------------------------------------------------------
// 3. OpenAI Codex (`codex`) output & rollout JSONL parser
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct CodexUsageBucket {
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    explicit_cost_usd: Option<f64>,
    model: Option<String>,
}

/// Strip ANSI CSI and OSC terminal escape sequences so plain-text `codex exec` terminal output
/// parses cleanly regardless of terminal styling.
pub fn strip_ansi_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI sequence ends with a final byte in 0x40..=0x7E
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC sequence ends with BEL (\x07) or ST (\x1b\\)
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

/// Parse cumulative token & cost usage from Codex output — supporting:
/// 1. Rollout JSONL (`event_msg` with `payload.type == "token_count"` and `total_token_usage`),
/// 2. `codex exec --json` events (`turn.completed`, `response.completed`, `response.done`),
/// 3. Generic Responses API JSONL lines (`{"usage": {"input_tokens": ..., "output_tokens": ...}}`),
/// 4. Plain-text `codex exec` stdout/stderr/terminal logs (`Token usage: total=... input=... output=...`
///    and `tokens used\n12,345` footers).
///
/// Per OpenAI API conventions, `cached_input_tokens` is treated as a subset of `input_tokens`.
pub fn parse_codex_output(source_id: &str, raw_content: &str) -> UsageSnapshot {
    let cleaned = strip_ansi_escapes(raw_content);
    let mut latest_model: Option<String> = None;
    let mut discovered_session_id: Option<String> = None;

    // Cumulative `token_count` (`total_token_usage`) from rollout JSONL.
    let mut cumulative_token_count: Option<CodexUsageBucket> = None;
    // Per-turn / per-response JSON events (deduped by response id when present).
    let mut turn_events: Vec<CodexUsageBucket> = Vec::new();
    let mut responses_by_id: HashMap<String, CodexUsageBucket> = HashMap::new();

    // Plain-text fallback accumulators.
    let mut text_split_bucket: Option<CodexUsageBucket> = None;
    let mut text_total_runs: Vec<u64> = Vec::new();
    let mut current_run_total: u64 = 0;
    let mut expect_tokens_used_next_line = false;

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // --- Try JSONL parsing first ---
        if trimmed.starts_with('{')
            && let Ok(obj) = serde_json::from_str::<Value>(trimmed)
        {
            expect_tokens_used_next_line = false;

            // Track model from any metadata/context/response line.
            if let Some(m) = extract_codex_model_from_json(&obj) {
                latest_model = Some(m);
            }

            let ev_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");

            // `session_meta` (rollout JSONL)
            if ev_type == "session_meta"
                && discovered_session_id.is_none()
                && let Some(id) = obj
                    .get("payload")
                    .and_then(|p| p.get("id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                discovered_session_id = Some(id.to_string());
            }

            // `thread.started` (`codex exec --json`)
            if ev_type == "thread.started"
                && discovered_session_id.is_none()
                && let Some(id) = obj
                    .get("thread_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                discovered_session_id = Some(id.to_string());
            }

            // Rollout `event_msg` -> `payload.type == "token_count"` -> `info.total_token_usage`
            if ev_type == "event_msg"
                && let Some(payload) = obj.get("payload").and_then(|v| v.as_object())
                && payload.get("type").and_then(|v| v.as_str()) == Some("token_count")
            {
                let info = payload.get("info").and_then(|v| v.as_object());
                let usage_val = info
                    .and_then(|i| i.get("total_token_usage"))
                    .or_else(|| payload.get("total_token_usage"));
                if let Some(usage) = usage_val.and_then(|v| v.as_object())
                    && let Some(bucket) = extract_openai_usage_map(usage, latest_model.as_deref(), None)
                {
                    let slot = cumulative_token_count.get_or_insert_with(CodexUsageBucket::default);
                    slot.input_tokens = slot.input_tokens.max(bucket.input_tokens);
                    slot.cached_input_tokens = slot.cached_input_tokens.max(bucket.cached_input_tokens);
                    slot.output_tokens = slot.output_tokens.max(bucket.output_tokens);
                    if bucket.model.is_some() {
                        slot.model = bucket.model;
                    }
                }
                continue;
            }

            // `codex exec --json`: `{"type":"turn.completed","usage":{...}}`
            if ev_type == "turn.completed"
                && let Some(usage) = obj.get("usage").and_then(|v| v.as_object())
            {
                let explicit_cost = json_f64(&obj, &["cost_usd", "total_cost_usd"]);
                if let Some(bucket) =
                    extract_openai_usage_map(usage, latest_model.as_deref(), explicit_cost)
                {
                    turn_events.push(bucket);
                }
                continue;
            }

            // Responses API style: `{"type":"response.completed"|"response.done","response":{"id":...,"usage":{...}}}`
            // or `{"response":{"id":...,"usage":{...}}}` or `{"id":...,"usage":{...}}`
            let resp_obj = obj.get("response").and_then(|v| v.as_object());
            let usage_obj = resp_obj
                .and_then(|r| r.get("usage"))
                .or_else(|| obj.get("usage"))
                .and_then(|v| v.as_object());
            if let Some(usage) = usage_obj {
                let explicit_cost = json_f64(&obj, &["cost_usd", "total_cost_usd"]);
                let resp_model = resp_obj
                    .and_then(|r| r.get("model"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(latest_model.as_deref());
                if let Some(bucket) = extract_openai_usage_map(usage, resp_model, explicit_cost) {
                    let resp_id = resp_obj
                        .and_then(|r| r.get("id"))
                        .or_else(|| obj.get("id"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(rid) = resp_id {
                        let entry = responses_by_id.entry(rid.to_string()).or_default();
                        entry.input_tokens = entry.input_tokens.max(bucket.input_tokens);
                        entry.cached_input_tokens =
                            entry.cached_input_tokens.max(bucket.cached_input_tokens);
                        entry.output_tokens = entry.output_tokens.max(bucket.output_tokens);
                        if bucket.model.is_some() {
                            entry.model = bucket.model;
                        }
                        if let Some(c) = bucket.explicit_cost_usd {
                            entry.explicit_cost_usd =
                                Some(entry.explicit_cost_usd.map_or(c, |p| p.max(c)));
                        }
                    } else {
                        turn_events.push(bucket);
                    }
                }
            }
            continue;
        }

        // --- Plain-text `codex exec` output parsing ---
        let lower = trimmed.to_ascii_lowercase();

        // Detect a new `codex exec` banner in an appended log file so consecutive runs sum.
        if (lower.starts_with("openai codex") || lower.starts_with("workdir:"))
            && current_run_total > 0
        {
            text_total_runs.push(current_run_total);
            current_run_total = 0;
        }

        // Model header line (e.g. `model: gpt-5.3-codex` or `model: o3`)
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "model:") {
            let candidate = rest.split_whitespace().next().unwrap_or("").trim();
            if !candidate.is_empty() && candidate.len() <= 64 {
                latest_model = Some(candidate.to_string());
            }
        }

        // Structured plain-text line:
        // `Token usage: total=12,345 input=10,000 (+ 8,000 cached) output=2,345 (reasoning 500)`
        if lower.contains("token usage") || (lower.contains("input=") && lower.contains("output=")) {
            if let Some(parsed) = parse_codex_token_usage_line(trimmed, latest_model.as_deref()) {
                let slot = text_split_bucket.get_or_insert_with(CodexUsageBucket::default);
                slot.input_tokens = slot.input_tokens.max(parsed.input_tokens);
                slot.cached_input_tokens =
                    slot.cached_input_tokens.max(parsed.cached_input_tokens);
                slot.output_tokens = slot.output_tokens.max(parsed.output_tokens);
                if parsed.model.is_some() {
                    slot.model = parsed.model;
                }
            }
            expect_tokens_used_next_line = false;
            continue;
        }

        // Two-line `codex exec` footer:
        //   tokens used
        //   12,345
        if expect_tokens_used_next_line {
            expect_tokens_used_next_line = false;
            if let Some(n) = parse_human_u64(trimmed) {
                current_run_total = current_run_total.max(n);
                continue;
            }
        }
        if lower == "tokens used" || lower == "tokens used:" {
            expect_tokens_used_next_line = true;
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "tokens used:")
            && let Some(n) = parse_human_u64(rest.trim())
        {
            current_run_total = current_run_total.max(n);
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "tokens used ")
            && let Some(n) = parse_human_u64(rest.trim())
        {
            current_run_total = current_run_total.max(n);
            continue;
        }
    }

    if current_run_total > 0 {
        text_total_runs.push(current_run_total);
    }

    // Aggregate per-turn / per-response JSON events.
    let mut summed_json = CodexUsageBucket::default();
    let mut summed_json_cost = 0.0_f64;
    let mut has_summed_json = false;
    for b in turn_events.iter().chain(responses_by_id.values()) {
        has_summed_json = true;
        summed_json.input_tokens = summed_json.input_tokens.saturating_add(b.input_tokens);
        summed_json.cached_input_tokens = summed_json
            .cached_input_tokens
            .saturating_add(b.cached_input_tokens.min(b.input_tokens));
        summed_json.output_tokens = summed_json.output_tokens.saturating_add(b.output_tokens);
        let c = b.explicit_cost_usd.unwrap_or_else(|| {
            let pricing = pricing_for_model("codex", b.model.as_deref().or(latest_model.as_deref()));
            let cached = b.cached_input_tokens.min(b.input_tokens);
            let uncached = b.input_tokens.saturating_sub(cached);
            pricing.estimate_cost_usd(uncached, cached, 0, b.output_tokens)
        });
        summed_json_cost += c;
    }

    // Choose best structured source without double-counting:
    // Prefer cumulative rollout `token_count` if present and >= summed JSON events.
    let (input_tokens, output_tokens, cache_read_tokens, cost_usd) =
        if let Some(cum) = cumulative_token_count {
            let cum_total = cum.input_tokens.saturating_add(cum.output_tokens);
            let sum_total = summed_json
                .input_tokens
                .saturating_add(summed_json.output_tokens);
            if !has_summed_json || cum_total >= sum_total {
                let cached = cum.cached_input_tokens.min(cum.input_tokens);
                let uncached = cum.input_tokens.saturating_sub(cached);
                let pricing =
                    pricing_for_model("codex", cum.model.as_deref().or(latest_model.as_deref()));
                let cost = pricing.estimate_cost_usd(uncached, cached, 0, cum.output_tokens);
                (cum.input_tokens, cum.output_tokens, cached, cost)
            } else {
                (
                    summed_json.input_tokens,
                    summed_json.output_tokens,
                    summed_json.cached_input_tokens,
                    summed_json_cost,
                )
            }
        } else if has_summed_json {
            (
                summed_json.input_tokens,
                summed_json.output_tokens,
                summed_json.cached_input_tokens,
                summed_json_cost,
            )
        } else if let Some(split) = text_split_bucket {
            let cached = split.cached_input_tokens.min(split.input_tokens);
            let uncached = split.input_tokens.saturating_sub(cached);
            let pricing =
                pricing_for_model("codex", split.model.as_deref().or(latest_model.as_deref()));
            let cost = pricing.estimate_cost_usd(uncached, cached, 0, split.output_tokens);
            (split.input_tokens, split.output_tokens, cached, cost)
        } else if !text_total_runs.is_empty() {
            let total: u64 = text_total_runs
                .iter()
                .copied()
                .fold(0u64, u64::saturating_add);
            let pricing = pricing_for_model("codex", latest_model.as_deref());
            let cost = pricing.estimate_blended_cost_usd(total);
            (total, 0, 0, cost)
        } else {
            (0, 0, 0, 0.0)
        };

    let clean_source_id = source_id.trim();
    UsageSnapshot {
        source_key: format!("codex:{clean_source_id}"),
        harness: "codex".to_string(),
        harness_session_id: discovered_session_id,
        model: latest_model,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens: 0,
        cost_usd,
    }
}

fn extract_codex_model_from_json(obj: &Value) -> Option<String> {
    for candidate in [
        obj.get("model"),
        obj.get("payload").and_then(|p| p.get("model")),
        obj.get("response").and_then(|r| r.get("model")),
        obj.get("info").and_then(|i| i.get("model")),
    ] {
        if let Some(s) = candidate
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

fn extract_openai_usage_map(
    usage: &serde_json::Map<String, Value>,
    model: Option<&str>,
    explicit_cost_usd: Option<f64>,
) -> Option<CodexUsageBucket> {
    let input_tokens = map_u64(usage, &["input_tokens", "prompt_tokens"]).unwrap_or(0);
    let output_tokens = map_u64(usage, &["output_tokens", "completion_tokens"]).unwrap_or(0);
    let cached_input_tokens = map_u64(usage, &["cached_input_tokens", "cache_read_input_tokens"])
        .or_else(|| {
            usage
                .get("input_token_details")
                .or_else(|| usage.get("input_tokens_details"))
                .or_else(|| usage.get("prompt_tokens_details"))
                .and_then(|v| v.as_object())
                .and_then(|d| map_u64(d, &["cached_tokens", "cached_input_tokens"]))
        })
        .unwrap_or(0);
    let total_only = map_u64(usage, &["total_tokens"]).unwrap_or(0);

    if input_tokens == 0 && output_tokens == 0 && total_only == 0 && explicit_cost_usd.is_none() {
        return None;
    }

    let (eff_in, eff_out) = if input_tokens == 0 && output_tokens == 0 && total_only > 0 {
        (total_only, 0)
    } else {
        (input_tokens, output_tokens)
    };

    Some(CodexUsageBucket {
        input_tokens: eff_in,
        cached_input_tokens: cached_input_tokens.min(eff_in),
        output_tokens: eff_out,
        explicit_cost_usd,
        model: model.map(str::to_string),
    })
}

fn parse_codex_token_usage_line(line: &str, model: Option<&str>) -> Option<CodexUsageBucket> {
    let input = extract_key_u64(line, "input=").or_else(|| extract_key_u64(line, "input_tokens="));
    let output =
        extract_key_u64(line, "output=").or_else(|| extract_key_u64(line, "output_tokens="));
    let total = extract_key_u64(line, "total=");

    // Handle `(+ 8,000 cached)` or `cached=8,000`
    let cached = extract_key_u64(line, "cached=")
        .or_else(|| extract_before_keyword_u64(line, "cached"))
        .unwrap_or(0);

    match (input, output, total) {
        (Some(i), Some(o), _) if i > 0 || o > 0 => Some(CodexUsageBucket {
            input_tokens: i,
            cached_input_tokens: cached.min(i),
            output_tokens: o,
            explicit_cost_usd: None,
            model: model.map(str::to_string),
        }),
        (_, _, Some(t)) if t > 0 => Some(CodexUsageBucket {
            input_tokens: t,
            cached_input_tokens: cached.min(t),
            output_tokens: 0,
            explicit_cost_usd: None,
            model: model.map(str::to_string),
        }),
        _ => None,
    }
}

fn extract_key_u64(text: &str, key: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find(&key.to_ascii_lowercase())?;
    let rest = text[idx + key.len()..].trim_start();
    parse_leading_human_u64(rest)
}

fn extract_before_keyword_u64(text: &str, keyword: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find(&keyword.to_ascii_lowercase())?;
    let prefix = text[..idx].trim_end();
    let token = prefix
        .rsplit(|c: char| !c.is_ascii_digit() && c != ',')
        .find(|s| !s.is_empty())?;
    parse_human_u64(token)
}

fn parse_leading_human_u64(s: &str) -> Option<u64> {
    let token: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ',')
        .filter(|c| c.is_ascii_digit())
        .collect();
    if token.is_empty() {
        return None;
    }
    token.parse::<u64>().ok()
}

fn parse_human_u64(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut digits = String::with_capacity(trimmed.len());
    for c in trimmed.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else if c == ',' || c == '_' {
            continue;
        } else {
            return None;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    if s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn json_u64(obj: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(n) = v.as_i64()
                && n >= 0
            {
                return Some(n as u64);
            }
        }
    }
    None
}

fn map_u64(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = map.get(*k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(n) = v.as_i64()
                && n >= 0
            {
                return Some(n as u64);
            }
        }
    }
    None
}

fn json_f64(obj: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(v) = obj.get(*k).and_then(|v| v.as_f64())
            && v.is_finite()
            && v >= 0.0
        {
            return Some(v);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Cached, mtime-aware collector for live reconciliation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn capture(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }

    fn mtime_epoch_secs(&self) -> Option<i64> {
        let dur = self.modified?.duration_since(UNIX_EPOCH).ok()?;
        Some(dur.as_secs() as i64)
    }
}

#[derive(Default)]
struct CollectorCache {
    /// `(transcript_path -> (stamp, matched_card_id))` to avoid re-scanning unchanged unrelated files.
    agy_header_cache: HashMap<PathBuf, (FileStamp, Option<String>)>,
    /// `(file_path -> (stamp, parsed_snapshot))` to avoid re-parsing unchanged files.
    parsed_cache: HashMap<PathBuf, (FileStamp, UsageSnapshot)>,
    /// `(codex_rollout_path -> (stamp, cwd, card_id))`
    codex_header_cache: HashMap<PathBuf, (FileStamp, Option<String>, Option<String>)>,
}

/// Fast, mtime-cached collector that discovers and parses token/cost usage for Kanban cards
/// from `agy` transcripts, `claude` session JSONL, and `codex` rollouts/logs/terminal output.
pub struct UsageCollector {
    config: UsageDiscoveryConfig,
    cache: Mutex<CollectorCache>,
}

impl Default for UsageCollector {
    fn default() -> Self {
        Self::new(UsageDiscoveryConfig::default())
    }
}

impl UsageCollector {
    pub fn new(config: UsageDiscoveryConfig) -> Self {
        Self {
            config,
            cache: Mutex::new(CollectorCache::default()),
        }
    }

    pub fn config(&self) -> &UsageDiscoveryConfig {
        &self.config
    }

    /// Collect all discovered `UsageSnapshot`s for `card`.
    ///
    /// - `harness_override`: optional explicit harness name (e.g. when collecting for an automated
    ///   pre-review QA session that uses a different harness from `card.harness`).
    /// - `console_output`: optional captured terminal output (e.g. from `herdr-core` `terminal.read`
    ///   for `codex` sessions without a direct log file).
    pub fn collect_for_card(
        &self,
        card: &Card,
        factory_cfg: &FactoryConfig,
        harness_override: Option<&str>,
        console_output: Option<(&str, &str)>,
    ) -> Vec<UsageSnapshot> {
        let harness_name = harness_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(card.harness.as_str());
        let executable = factory_cfg
            .harness_config(harness_name)
            .map(|h| h.executable.as_str());
        let Some(family) = UsageHarnessFamily::detect(harness_name, executable) else {
            return Vec::new();
        };

        match family {
            UsageHarnessFamily::Agy => self.collect_agy_for_card(card),
            UsageHarnessFamily::Claude => self.collect_claude_for_card(card),
            UsageHarnessFamily::Codex => {
                self.collect_codex_for_card(card, factory_cfg, console_output)
            }
        }
    }

    fn collect_agy_for_card(&self, card: &Card) -> Vec<UsageSnapshot> {
        let mut results = Vec::new();
        let mut seen_convs: HashSet<String> = HashSet::new();
        let min_mtime = card.created_at.saturating_sub(CLOCK_SKEW_MARGIN_SECS);

        // 1. Direct O(1) lookup if `harness_session_id` is already persisted on the card.
        if let Some(conv_id) = card
            .harness_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            for brain_dir in &self.config.agy_brain_dirs {
                if let Some(path) = locate_agy_transcript(&brain_dir.join(conv_id))
                    && seen_convs.insert(conv_id.to_string())
                    && let Some(snap) = self.parse_agy_cached(conv_id, &path)
                    && snap.has_usage()
                {
                    results.push(snap);
                }
            }
        }

        // 2. Scan recent brain conversation directories for prompts belonging to `card.id`.
        for brain_dir in &self.config.agy_brain_dirs {
            if !brain_dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(brain_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let conv_dir = entry.path();
                if !conv_dir.is_dir() {
                    continue;
                }
                let Some(conv_id) = conv_dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if seen_convs.contains(conv_id) {
                    continue;
                }
                let Some(transcript_path) = locate_agy_transcript(&conv_dir) else {
                    continue;
                };
                let Some(stamp) = FileStamp::capture(&transcript_path) else {
                    continue;
                };
                if stamp.mtime_epoch_secs().is_some_and(|m| m < min_mtime) {
                    continue;
                }

                let matched_card_id = self.probe_agy_card_id(&transcript_path, &stamp);
                if matched_card_id.as_deref() == Some(card.id.as_str())
                    && seen_convs.insert(conv_id.to_string())
                    && let Some(snap) = self.parse_agy_cached(conv_id, &transcript_path)
                    && snap.has_usage()
                {
                    results.push(snap);
                }
            }
        }

        results
    }

    fn probe_agy_card_id(&self, path: &Path, stamp: &FileStamp) -> Option<String> {
        if let Ok(cache) = self.cache.lock()
            && let Some((cached_stamp, cached_id)) = cache.agy_header_cache.get(path)
            && cached_stamp == stamp
        {
            return cached_id.clone();
        }

        let matched = read_prefix_text(path, HEADER_SCAN_MAX_BYTES)
            .and_then(|prefix| extract_card_id_from_agy_prefix(&prefix));

        if let Ok(mut cache) = self.cache.lock() {
            cache
                .agy_header_cache
                .insert(path.to_path_buf(), (stamp.clone(), matched.clone()));
        }
        matched
    }

    fn parse_agy_cached(&self, conv_id: &str, path: &Path) -> Option<UsageSnapshot> {
        let stamp = FileStamp::capture(path)?;
        if let Ok(cache) = self.cache.lock()
            && let Some((cached_stamp, snap)) = cache.parsed_cache.get(path)
            && cached_stamp == &stamp
        {
            return Some(snap.clone());
        }
        let snap = parse_agy_transcript_file(conv_id, path)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache
                .parsed_cache
                .insert(path.to_path_buf(), (stamp, snap.clone()));
        }
        Some(snap)
    }

    fn collect_claude_for_card(&self, card: &Card) -> Vec<UsageSnapshot> {
        let mut results = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let min_mtime = card.created_at.saturating_sub(CLOCK_SKEW_MARGIN_SECS);

        let workdir = PathBuf::from(card.effective_workdir());
        let dedicated_worktree = card.use_worktree
            && workdir
                .to_string_lossy()
                .contains(card.id.as_str());

        let mut candidate_slugs: Vec<String> = Vec::new();
        let raw_slug = claude_project_slug(&workdir);
        if !raw_slug.is_empty() {
            candidate_slugs.push(raw_slug);
        }
        if let Ok(canon) = fs::canonicalize(&workdir) {
            let canon_slug = claude_project_slug(&canon);
            if !canon_slug.is_empty() && !candidate_slugs.contains(&canon_slug) {
                candidate_slugs.push(canon_slug);
            }
        }

        let mut project_dirs_to_scan: Vec<PathBuf> = Vec::new();
        for root in &self.config.claude_projects_dirs {
            if !root.is_dir() {
                continue;
            }
            for slug in &candidate_slugs {
                let p = root.join(slug);
                if p.is_dir() && !project_dirs_to_scan.contains(&p) {
                    project_dirs_to_scan.push(p);
                }
            }
        }

        // If the exact slug directory wasn't found yet (e.g. symlinked path or custom layout),
        // check recently modified project subdirectories as fallback.
        if project_dirs_to_scan.is_empty() {
            for root in &self.config.claude_projects_dirs {
                let Ok(entries) = fs::read_dir(root) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        let mtime_ok = fs::metadata(&p)
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64 >= min_mtime)
                            .unwrap_or(true);
                        if mtime_ok && !project_dirs_to_scan.contains(&p) {
                            project_dirs_to_scan.push(p);
                        }
                    }
                }
            }
        }

        for proj_dir in project_dirs_to_scan {
            let Ok(entries) = fs::read_dir(&proj_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(stamp) = FileStamp::capture(&path) else {
                    continue;
                };
                if stamp.mtime_epoch_secs().is_some_and(|m| m < min_mtime) {
                    continue;
                }

                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let explicit_session_match = card
                    .harness_session_id
                    .as_deref()
                    .is_some_and(|hsid| hsid.trim() == stem);

                let matches = explicit_session_match
                    || (dedicated_worktree
                        && candidate_slugs.iter().any(|s| {
                            proj_dir.file_name().and_then(|n| n.to_str()) == Some(s.as_str())
                        }))
                    || claude_file_matches_card(&path, &card.id);

                if !matches {
                    continue;
                }

                if let Some(snap) = self.parse_claude_cached(&path)
                    && snap.has_usage()
                    && seen_keys.insert(snap.source_key.clone())
                {
                    results.push(snap);
                }

                // Also collect any subagent JSONL files nested under `<proj_dir>/<stem>/subagents/`.
                let subagents_dir = proj_dir.join(stem).join("subagents");
                if subagents_dir.is_dir()
                    && let Ok(sub_entries) = fs::read_dir(&subagents_dir)
                {
                    for sub in sub_entries.flatten() {
                        let sp = sub.path();
                        if sp.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                            continue;
                        }
                        if let Some(mut snap) = self.parse_claude_cached(&sp)
                            && snap.has_usage()
                        {
                            let sub_stem = sp.file_stem().and_then(|s| s.to_str()).unwrap_or("sub");
                            snap.source_key = format!("claude:{stem}/subagent:{sub_stem}");
                            snap.harness_session_id = None;
                            if seen_keys.insert(snap.source_key.clone()) {
                                results.push(snap);
                            }
                        }
                    }
                }
            }
        }

        results
    }

    fn parse_claude_cached(&self, path: &Path) -> Option<UsageSnapshot> {
        let stamp = FileStamp::capture(path)?;
        if let Ok(cache) = self.cache.lock()
            && let Some((cached_stamp, snap)) = cache.parsed_cache.get(path)
            && cached_stamp == &stamp
        {
            return Some(snap.clone());
        }
        let snap = parse_claude_session_file(path)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache
                .parsed_cache
                .insert(path.to_path_buf(), (stamp, snap.clone()));
        }
        Some(snap)
    }

    fn collect_codex_for_card(
        &self,
        card: &Card,
        factory_cfg: &FactoryConfig,
        console_output: Option<(&str, &str)>,
    ) -> Vec<UsageSnapshot> {
        let mut results = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let min_mtime = card.created_at.saturating_sub(CLOCK_SKEW_MARGIN_SECS);
        let workdir = PathBuf::from(card.effective_workdir());
        let normalized_workdirs = normalized_path_variants(&workdir);
        let dedicated_worktree =
            card.use_worktree && workdir.to_string_lossy().contains(card.id.as_str());

        // 1. Scan Codex rollout JSONL files (`<codex_home>/sessions/**/rollout-*.jsonl`).
        for home in &self.config.codex_home_dirs {
            for sub in ["sessions", "archived_sessions"] {
                let root = home.join(sub);
                if !root.is_dir() {
                    continue;
                }
                let mut rollouts = Vec::new();
                collect_jsonl_files_recursive(&root, 4, min_mtime, &mut rollouts);
                for path in rollouts {
                    let Some(stamp) = FileStamp::capture(&path) else {
                        continue;
                    };
                    let (cwd_opt, card_id_opt) = self.probe_codex_rollout_header(&path, &stamp);
                    let card_id_match = card_id_opt.as_deref() == Some(card.id.as_str());
                    let cwd_match = cwd_opt.as_deref().is_some_and(|c| {
                        let norm = normalize_path_for_compare(c);
                        normalized_workdirs.iter().any(|w| w == &norm)
                    });

                    let matches = card_id_match || (dedicated_worktree && cwd_match);
                    if !matches {
                        continue;
                    }

                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("rollout");
                    if let Some(snap) = self.parse_codex_file_cached(stem, &path)
                        && snap.has_usage()
                        && seen_keys.insert(snap.source_key.clone())
                    {
                        results.push(snap);
                    }
                }
            }
        }

        // 2. Direct log files (`<state_dir>/logs/<card_id>.log` and `<card_id>-qa-r*.log`).
        //    Only needed when no richer rollout JSONL already captured this card's session,
        //    or for direct runs where Codex wrote stdout/stderr directly to the log file.
        let logs_dir = factory_cfg.logs_dir();
        if logs_dir.is_dir()
            && let Ok(entries) = fs::read_dir(&logs_dir)
        {
            let prefix = format!("{}-qa-", card.id);
            let exact_name = format!("{}.log", card.id);
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let is_card_log =
                    fname == exact_name || (fname.starts_with(&prefix) && fname.ends_with(".log"));
                if !is_card_log {
                    continue;
                }
                // If we already found a rollout file for this card, skip the primary log to avoid
                // double-counting the same Codex session from both rollout JSONL and stdout log.
                if fname == exact_name && !results.is_empty() {
                    continue;
                }
                let source_id = format!("log:{fname}");
                if let Some(snap) = self.parse_codex_file_cached(&source_id, &path)
                    && snap.has_usage()
                    && seen_keys.insert(snap.source_key.clone())
                {
                    results.push(snap);
                }
            }
        }

        // 3. Live `herdr-core` terminal output fallback (only when no rollout or log captured usage).
        if results.is_empty()
            && let Some((console_sid, text)) = console_output
            && !text.trim().is_empty()
        {
            let snap = parse_codex_output(&format!("console:{console_sid}"), text);
            if snap.has_usage() && seen_keys.insert(snap.source_key.clone()) {
                results.push(snap);
            }
        }

        results
    }

    fn probe_codex_rollout_header(
        &self,
        path: &Path,
        stamp: &FileStamp,
    ) -> (Option<String>, Option<String>) {
        if let Ok(cache) = self.cache.lock()
            && let Some((cached_stamp, cwd, cid)) = cache.codex_header_cache.get(path)
            && cached_stamp == stamp
        {
            return (cwd.clone(), cid.clone());
        }

        let mut cwd: Option<String> = None;
        let mut card_id: Option<String> = None;
        if let Some(prefix) = read_prefix_text(path, HEADER_SCAN_MAX_BYTES) {
            card_id = extract_card_id_from_prompt(&prefix);
            for line in prefix.lines().take(25) {
                let trimmed = line.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if cwd.is_none() {
                    cwd = obj
                        .get("payload")
                        .and_then(|p| p.get("cwd"))
                        .or_else(|| obj.get("cwd"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if card_id.is_none() {
                    card_id = extract_card_id_from_value(&obj);
                }
                if cwd.is_some() && card_id.is_some() {
                    break;
                }
            }
        }

        if let Ok(mut cache) = self.cache.lock() {
            cache.codex_header_cache.insert(
                path.to_path_buf(),
                (stamp.clone(), cwd.clone(), card_id.clone()),
            );
        }
        (cwd, card_id)
    }

    fn parse_codex_file_cached(&self, source_id: &str, path: &Path) -> Option<UsageSnapshot> {
        let stamp = FileStamp::capture(path)?;
        if let Ok(cache) = self.cache.lock()
            && let Some((cached_stamp, snap)) = cache.parsed_cache.get(path)
            && cached_stamp == &stamp
        {
            return Some(snap.clone());
        }
        let content = fs::read_to_string(path).ok()?;
        let snap = parse_codex_output(source_id, &content);
        if let Ok(mut cache) = self.cache.lock() {
            cache
                .parsed_cache
                .insert(path.to_path_buf(), (stamp, snap.clone()));
        }
        Some(snap)
    }
}

fn locate_agy_transcript(conv_dir: &Path) -> Option<PathBuf> {
    let logs = conv_dir.join(".system_generated").join("logs");
    let primary = logs.join("transcript.jsonl");
    if primary.is_file() {
        return Some(primary);
    }
    let full = logs.join("transcript_full.jsonl");
    if full.is_file() {
        return Some(full);
    }
    None
}

fn read_prefix_text(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn extract_card_id_from_agy_prefix(prefix: &str) -> Option<String> {
    // Check structured JSON lines first (`USER_INPUT` / `step_index == 0`) so escaped newlines
    // and JSON strings decode cleanly.
    for line in prefix.lines().take(6) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(obj) = serde_json::from_str::<Value>(trimmed)
            && let Some(content) = obj.get("content").and_then(|v| v.as_str())
            && let Some(cid) = extract_card_id_from_prompt(content)
        {
            return Some(cid);
        }
    }
    // Fallback on raw prefix (handles very long step_index 0 lines truncated at HEADER_SCAN_MAX_BYTES).
    extract_card_id_from_prompt(prefix)
}

fn claude_file_matches_card(path: &Path, card_id: &str) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let reader = BufReader::new(file);
    let mut bytes_read = 0usize;
    for line in reader.lines().take(40).flatten() {
        bytes_read = bytes_read.saturating_add(line.len());
        if line.contains(card_id) {
            // Check decoded JSON or raw string for structured card prompt markers.
            if let Ok(obj) = serde_json::from_str::<Value>(&line) {
                let decoded = serde_json::to_string(&obj).unwrap_or_default();
                if decoded.contains(card_id)
                    && (extract_card_id_from_prompt(&line).as_deref() == Some(card_id)
                        || extract_card_id_from_value(&obj).as_deref() == Some(card_id))
                {
                    return true;
                }
            } else if extract_card_id_from_prompt(&line).as_deref() == Some(card_id) {
                return true;
            }
        }
        if bytes_read >= HEADER_SCAN_MAX_BYTES * 2 {
            break;
        }
    }
    false
}

fn extract_card_id_from_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => extract_card_id_from_prompt(s),
        Value::Array(arr) => arr.iter().find_map(extract_card_id_from_value),
        Value::Object(map) => map.values().find_map(extract_card_id_from_value),
        _ => None,
    }
}

fn normalize_path_for_compare(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        "/".to_string()
    } else {
        trimmed.trim_end_matches(['/', '\\']).to_string()
    }
}

fn normalized_path_variants(path: &Path) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    let raw = normalize_path_for_compare(&path.to_string_lossy());
    if !raw.is_empty() {
        out.push(raw);
    }
    if let Ok(canon) = fs::canonicalize(path) {
        let c = normalize_path_for_compare(&canon.to_string_lossy());
        if !c.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

fn collect_jsonl_files_recursive(
    dir: &Path,
    depth_remaining: usize,
    min_mtime: i64,
    out: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth_remaining > 0 {
                collect_jsonl_files_recursive(&path, depth_remaining - 1, min_mtime, out);
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && let Some(stamp) = FileStamp::capture(&path)
            && stamp.mtime_epoch_secs().is_none_or(|m| m >= min_mtime)
        {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_transcript_sums_steps_with_cache_pricing_and_dedups_step_index() {
        let jsonl = r#"
{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"- **Card ID:** `card-aabbccddeeff`\n"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-high","input_tokens":16211,"cache_read_tokens":0,"output_tokens":610}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-high","input_tokens":16211,"cache_read_tokens":0,"output_tokens":610}
{"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-high","input_tokens":6225,"cache_read_tokens":16212,"output_tokens":675}
{"step_index":7,"source":"MODEL","type":"GENERIC","content":"partial trailing line truncated
"#;
        let snap = parse_agy_transcript("conv-1234", jsonl);
        assert_eq!(snap.source_key, "agy:conv-1234");
        assert_eq!(snap.harness, "agy");
        assert_eq!(snap.harness_session_id.as_deref(), Some("conv-1234"));
        assert_eq!(snap.model.as_deref(), Some("gemini-4-neon-high"));
        // Step 1: 16211 uncached + 0 cached; Step 6: 6225 uncached + 16212 cached => 38648 total input
        assert_eq!(snap.input_tokens, 16211 + 6225 + 16212);
        assert_eq!(snap.cache_read_tokens, 16212);
        assert_eq!(snap.output_tokens, 610 + 675);
        assert_eq!(snap.total_tokens(), 38648 + 1285);

        let pricing = pricing_for_model("agy", Some("gemini-4-neon-high"));
        let expected_cost = pricing.estimate_cost_usd(16211 + 6225, 16212, 0, 610 + 675);
        assert!((snap.cost_usd - expected_cost).abs() < 1e-9);
        assert!(snap.cost_usd > 0.04 && snap.cost_usd < 0.05);
    }

    #[test]
    fn parse_claude_jsonl_deduplicates_multi_block_messages_and_prices_cache() {
        let jsonl = r#"
{"type":"mode","sessionId":"96202cb3-eacf-4005-a033-19accd09cee5"}
{"parentUuid":"a","message":{"model":"claude-fable-5-1","id":"msg_01","role":"assistant","content":[{"type":"thinking"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":47759,"cache_read_input_tokens":0,"output_tokens":166}}}
{"parentUuid":"b","message":{"model":"claude-fable-5-1","id":"msg_01","role":"assistant","content":[{"type":"text"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":47759,"cache_read_input_tokens":0,"output_tokens":166}}}
{"parentUuid":"c","message":{"model":"claude-fable-5-1","id":"msg_01","role":"assistant","content":[{"type":"tool_use"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":47759,"cache_read_input_tokens":0,"output_tokens":166}}}
{"parentUuid":"d","message":{"model":"claude-fable-5-1","id":"msg_02","role":"assistant","content":[{"type":"text"}],"usage":{"input_tokens":32,"cache_creation_input_tokens":8889,"cache_read_input_tokens":62627,"output_tokens":1671}}}
"#;
        let snap = parse_claude_session_jsonl("fallback-id", jsonl);
        assert_eq!(snap.source_key, "claude:96202cb3-eacf-4005-a033-19accd09cee5");
        assert_eq!(
            snap.harness_session_id.as_deref(),
            Some("96202cb3-eacf-4005-a033-19accd09cee5")
        );
        assert_eq!(snap.model.as_deref(), Some("claude-fable-5-1"));
        // msg_01 must be counted ONCE, not 3x!
        assert_eq!(snap.input_tokens, (2 + 47759) + (32 + 8889 + 62627));
        assert_eq!(snap.cache_write_tokens, 47759 + 8889);
        assert_eq!(snap.cache_read_tokens, 62627);
        assert_eq!(snap.output_tokens, 166 + 1671);

        let pricing = pricing_for_model("claude", Some("claude-fable-5-1"));
        let expected = pricing.estimate_cost_usd(34, 62627, 47759 + 8889, 166 + 1671);
        assert!((snap.cost_usd - expected).abs() < 1e-9);
    }

    #[test]
    fn parse_codex_json_events_and_rollout_and_plain_text() {
        // 1. `codex exec --json`
        let exec_json = r#"
{"type":"thread.started","thread_id":"thr_abc"}
{"type":"turn.completed","usage":{"input_tokens":24763,"cached_input_tokens":24448,"output_tokens":122}}
{"type":"turn.completed","usage":{"input_tokens":5000,"cached_input_tokens":4000,"output_tokens":300}}
"#;
        let snap1 = parse_codex_output("run-1", exec_json);
        assert_eq!(snap1.harness_session_id.as_deref(), Some("thr_abc"));
        assert_eq!(snap1.input_tokens, 29763);
        assert_eq!(snap1.cache_read_tokens, 28448);
        assert_eq!(snap1.output_tokens, 422);
        let p = pricing_for_model("codex", None);
        let exp1 = p.estimate_cost_usd(29763 - 28448, 28448, 0, 422);
        assert!((snap1.cost_usd - exp1).abs() < 1e-9);

        // 2. Rollout JSONL cumulative `token_count`
        let rollout = r#"
{"type":"session_meta","payload":{"id":"sess-99","cwd":"/tmp/wt/card-111111111111","model":"gpt-5.3-codex"}}
{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":10000,"cached_input_tokens":8000,"output_tokens":500,"total_tokens":10500}}}}
{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":25000,"cached_input_tokens":20000,"output_tokens":1200,"total_tokens":26200}}}}
"#;
        let snap2 = parse_codex_output("rollout-1", rollout);
        assert_eq!(snap2.harness_session_id.as_deref(), Some("sess-99"));
        assert_eq!(snap2.model.as_deref(), Some("gpt-5.3-codex"));
        // Cumulative total_token_usage takes max, NOT sum!
        assert_eq!(snap2.input_tokens, 25000);
        assert_eq!(snap2.cache_read_tokens, 20000);
        assert_eq!(snap2.output_tokens, 1200);

        // 3. Plain-text `codex exec` terminal output with ANSI escapes
        let plain = "\x1b[1mOpenAI Codex\x1b[0m\nmodel: o3\nworkdir: /tmp/repo\n\x1b[32mDone.\x1b[0m\ntokens used\n12,345\n";
        let snap3 = parse_codex_output("console:t4", plain);
        assert_eq!(snap3.model.as_deref(), Some("o3"));
        assert_eq!(snap3.input_tokens, 12345);
        assert_eq!(snap3.output_tokens, 0);
        assert!(snap3.cost_usd > 0.0);

        // 4. Plain-text structured `Token usage:` line
        let structured_plain =
            "model: codex-mini-latest\nToken usage: total=12,345 input=10,000 (+ 8,000 cached) output=2,345 (reasoning 500)\n";
        let snap4 = parse_codex_output("log:card-1.log", structured_plain);
        assert_eq!(snap4.model.as_deref(), Some("codex-mini-latest"));
        assert_eq!(snap4.input_tokens, 10000);
        assert_eq!(snap4.cache_read_tokens, 8000);
        assert_eq!(snap4.output_tokens, 2345);
        assert!(snap4.cost_usd > 0.0);
    }

    #[test]
    fn claude_slug_and_card_id_extraction_match_real_formats() {
        assert_eq!(
            claude_project_slug(Path::new(
                "/home/davor/.local/state/mid-factory/worktrees/card-0841022f228e"
            )),
            "-home-davor--local-state-mid-factory-worktrees-card-0841022f228e"
        );
        assert_eq!(
            extract_card_id_from_prompt(
                "# MidMngmnt Kanban Software Factory Assignment\n\n- **Card ID:** `card-0841022f228e`\n"
            )
            .as_deref(),
            Some("card-0841022f228e")
        );
    }
}
