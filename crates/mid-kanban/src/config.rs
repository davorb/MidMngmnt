use crate::harness::{HarnessConfig, default_harnesses};
use crate::model::{DEFAULT_MAX_RUNTIME_SECS, GuardrailPolicy};
use crate::planner::PlannerConfig;
use crate::verify::VerificationConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Configuration for a host-local Kanban Software Factory instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactoryConfig {
    pub host_id: String,
    pub state_dir: PathBuf,
    pub max_wip: usize,
    pub max_cpu_pct: f64,
    pub min_free_ram_gb: f64,
    pub min_free_vram_gb: f64,
    pub lease_secs: u64,
    pub heartbeat_secs: u64,
    /// Board-wide default active-running wall-clock cap per attempt (`None` = unlimited).
    #[serde(default = "default_cfg_max_runtime_secs")]
    pub max_runtime_secs: Option<u64>,
    /// Optional board-wide continuous idle/blocked cap (`None` = unlimited; safe for idle agents).
    #[serde(default)]
    pub max_idle_secs: Option<u64>,
    /// Optional future-ready total token budget cap per card (`None` = unlimited).
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// Optional future-ready USD cost budget cap per card (`None` = unlimited).
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    pub auto_cleanup_worktree_on_done: bool,
    pub default_harness: String,
    pub harnesses: BTreeMap<String, HarnessConfig>,
    #[serde(default)]
    pub verification: VerificationConfig,
    #[serde(default)]
    pub planner: PlannerConfig,
}

const fn default_cfg_max_runtime_secs() -> Option<u64> {
    Some(DEFAULT_MAX_RUNTIME_SECS)
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self {
            host_id: Self::resolve_host_id(),
            state_dir: Self::resolve_state_dir(),
            max_wip: 2,
            max_cpu_pct: 85.0,
            min_free_ram_gb: 4.0,
            min_free_vram_gb: 1.0,
            lease_secs: 90,
            heartbeat_secs: 30,
            max_runtime_secs: Some(DEFAULT_MAX_RUNTIME_SECS),
            max_idle_secs: None,
            max_tokens: None,
            max_cost_usd: None,
            auto_cleanup_worktree_on_done: false,
            default_harness: "agy".to_string(),
            harnesses: default_harnesses(),
            verification: VerificationConfig::default(),
            planner: PlannerConfig::default(),
        }
    }
}

impl FactoryConfig {
    /// Construct a configuration pinned to an explicit state directory and host ID.
    pub fn for_dir(state_dir: impl Into<PathBuf>, host_id: impl Into<String>) -> Self {
        Self {
            host_id: sanitize_host_id(&host_id.into()),
            state_dir: state_dir.into(),
            ..Self::default()
        }
    }

    /// Resolve the host identifier: `MID_FACTORY_HOST_ID` > `/etc/hostname` > `HOSTNAME` > `"localhost"`.
    pub fn resolve_host_id() -> String {
        if let Ok(env_host) = std::env::var("MID_FACTORY_HOST_ID") {
            let sanitized = sanitize_host_id(&env_host);
            if !sanitized.is_empty() {
                return sanitized;
            }
        }
        if let Ok(file_host) = std::fs::read_to_string("/etc/hostname") {
            let sanitized = sanitize_host_id(&file_host);
            if !sanitized.is_empty() {
                return sanitized;
            }
        }
        if let Ok(env_host) = std::env::var("HOSTNAME") {
            let sanitized = sanitize_host_id(&env_host);
            if !sanitized.is_empty() {
                return sanitized;
            }
        }
        "localhost".to_string()
    }

    /// Resolve the persistent state directory:
    /// `MID_FACTORY_STATE_DIR` > `dirs::state_dir()/mid-factory` > `dirs::data_local_dir()/mid-factory`.
    pub fn resolve_state_dir() -> PathBuf {
        if let Ok(env_dir) = std::env::var("MID_FACTORY_STATE_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        if let Some(state) = dirs::state_dir() {
            return state.join("mid-factory");
        }
        if let Some(data_local) = dirs::data_local_dir() {
            return data_local.join("mid-factory");
        }
        std::env::temp_dir().join("mid-factory")
    }

    /// Per-host SQLite DB path: `<state_dir>/kanban-<host_id>.db`.
    pub fn db_path(&self) -> PathBuf {
        self.state_dir
            .join(format!("kanban-{}.db", sanitize_host_id(&self.host_id)))
    }

    /// Directory where per-card git worktrees are created.
    pub fn worktrees_dir(&self) -> PathBuf {
        self.state_dir.join("worktrees")
    }

    /// Directory where generated structured prompt files are stored.
    pub fn prompts_dir(&self) -> PathBuf {
        self.state_dir.join("prompts")
    }

    /// Directory where direct-process logs are captured.
    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    /// Return the default board-wide `GuardrailPolicy` derived from this configuration.
    pub fn default_guardrails(&self) -> GuardrailPolicy {
        GuardrailPolicy {
            max_runtime_secs: self.max_runtime_secs.filter(|&v| v > 0),
            max_idle_secs: self.max_idle_secs.filter(|&v| v > 0),
            max_tokens: self.max_tokens.filter(|&v| v > 0),
            max_cost_usd: self.max_cost_usd.filter(|v| v.is_finite() && *v > 0.0),
        }
    }

    /// Look up a configured harness by name, falling back to `default_harness` if `name` is empty.
    pub fn harness_config(&self, name: &str) -> Option<&HarnessConfig> {
        let key = if name.trim().is_empty() {
            self.default_harness.as_str()
        } else {
            name.trim()
        };
        self.harnesses.get(key)
    }
}

/// Sanitize a host identifier for safe use in `<state_dir>/kanban-<host_id>.db`.
pub fn sanitize_host_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        "localhost".to_string()
    } else {
        trimmed.to_string()
    }
}
