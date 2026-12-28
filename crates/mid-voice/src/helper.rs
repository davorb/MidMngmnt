use serde_json::json;
use std::time::Duration;
use tracing::{debug, info};

/// Lightweight LOCAL-ONLY text & UI helper.
/// Strictly for summarizing raw terminal logs into corporate-speak HUD updates,
/// cleaning text before local TTS, and light typing assistance.
/// NEVER replaces the underlying `herdr-core` coding agents.
pub trait LocalTextHelper: Send + Sync {
    fn backend_name(&self) -> &str;
    fn summarize_terminal_logs(&self, agent_name: &str, raw_logs: &str) -> String;
    fn clean_for_tts(&self, text: &str) -> String;
    fn polish_directive(&self, rough_input: &str) -> String;
}

/// Fast, zero-latency deterministic corporate-speak summarizer & TTS text cleaner.
#[derive(Debug, Default, Clone)]
pub struct DeterministicCorporateHelper;

impl LocalTextHelper for DeterministicCorporateHelper {
    fn backend_name(&self) -> &str {
        "corporate-rule-helper"
    }

    fn summarize_terminal_logs(&self, agent_name: &str, raw_logs: &str) -> String {
        let cleaned = strip_ansi(raw_logs);
        let lines: Vec<&str> = cleaned
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();

        if lines.is_empty() {
            return format!(
                "EXECUTIVE BRIEF ({agent_name}): CRT screen is currently blank. Productivity remains purely theoretical."
            );
        }

        let joined_lower = lines.join(" ").to_ascii_lowercase();
        let last_line = lines.last().copied().unwrap_or("");

        if joined_lower.contains("permission")
            || joined_lower.contains("approve")
            || joined_lower.contains("allow once")
            || joined_lower.contains("blocked")
        {
            return format!(
                "EXECUTIVE BRIEF ({agent_name}): Compliance hold detected. Worker is awaiting supervisory clearance ({}).",
                truncate_clean(last_line, 72)
            );
        }

        if joined_lower.contains("error")
            || joined_lower.contains("failed")
            || joined_lower.contains("panic")
        {
            let err_line = lines
                .iter()
                .rev()
                .find(|l| {
                    let lo = l.to_ascii_lowercase();
                    lo.contains("error") || lo.contains("failed") || lo.contains("panic")
                })
                .copied()
                .unwrap_or(last_line);
            return format!(
                "EXECUTIVE BRIEF ({agent_name}): Operational variance flagged — {}. Recommend immediate managerial intervention.",
                truncate_clean(err_line, 76)
            );
        }

        if joined_lower.contains("all checks")
            || joined_lower.contains("passed")
            || joined_lower.contains("standing by")
            || joined_lower.contains("0 errors")
        {
            return format!(
                "EXECUTIVE BRIEF ({agent_name}): Deliverables appear compliant. Latest terminal entry: \"{}\".",
                truncate_clean(last_line, 72)
            );
        }

        format!(
            "EXECUTIVE BRIEF ({agent_name}): Active terminal output ({} lines). Current focus: \"{}\".",
            lines.len(),
            truncate_clean(last_line, 72)
        )
    }

    fn clean_for_tts(&self, text: &str) -> String {
        let stripped = strip_ansi(text);
        let mut out = String::with_capacity(stripped.len());
        for ch in stripped.chars() {
            match ch {
                '`' | '*' | '_' | '[' | ']' | '{' | '}' | '#' | '|' | '—' | '–' => out.push(' '),
                '\u{2018}' | '\u{2019}' => out.push('\''),
                '\u{201C}' | '\u{201D}' => out.push('"'),
                '\u{2026}' => out.push_str("..."),
                '\n' | '\r' | '\t' => out.push(' '),
                c if c.is_ascii_graphic() || c == ' ' => out.push(c),
                _ => {}
            }
        }
        let collapsed: Vec<&str> = out.split_whitespace().collect();
        truncate_clean(&collapsed.join(" "), 180)
    }

    fn polish_directive(&self, rough_input: &str) -> String {
        let trimmed = rough_input.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        trimmed.to_string()
    }
}

/// Auto-detecting local helper: prefers a small local Ollama model (e.g. `qwen2.5:1.5b` / `llama3.2:1b`)
/// strictly for UI log summarization, and falls back instantly to `DeterministicCorporateHelper`.
pub struct AutoTextHelper {
    ollama_url: String,
    ollama_model: Option<String>,
    fallback: DeterministicCorporateHelper,
}

impl Default for AutoTextHelper {
    fn default() -> Self {
        Self::discover()
    }
}

impl AutoTextHelper {
    pub fn discover() -> Self {
        let ollama_url = std::env::var("MID_OLLAMA_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:11434".to_string());
        let preferred_model = std::env::var("MID_OLLAMA_MODEL").ok();

        let ollama_model = probe_ollama_small_model(&ollama_url, preferred_model.as_deref());
        if let Some(m) = &ollama_model {
            info!(model = %m, url = %ollama_url, "Local Ollama UI text helper enabled");
        } else {
            debug!("Ollama not running locally; using deterministic corporate-speak UI helper");
        }

        Self {
            ollama_url,
            ollama_model,
            fallback: DeterministicCorporateHelper,
        }
    }

    fn try_ollama(&self, prompt: &str) -> Option<String> {
        let model = self.ollama_model.as_ref()?;
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_millis(400))
            .timeout(Duration::from_secs(6))
            .build()
            .ok()?;
        let resp = client
            .post(format!("{}/api/generate", self.ollama_url.trim_end_matches('/')))
            .json(&json!({
                "model": model,
                "prompt": prompt,
                "stream": false,
                "options": {
                    "num_predict": 60,
                    "temperature": 0.3
                }
            }))
            .send()
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: serde_json::Value = resp.json().ok()?;
        let text = body.get("response")?.as_str()?.trim().to_string();
        if text.is_empty() { None } else { Some(text) }
    }
}

impl LocalTextHelper for AutoTextHelper {
    fn backend_name(&self) -> &str {
        if self.ollama_model.is_some() {
            "ollama-local-helper"
        } else {
            self.fallback.backend_name()
        }
    }

    fn summarize_terminal_logs(&self, agent_name: &str, raw_logs: &str) -> String {
        let cleaned = strip_ansi(raw_logs);
        let tail: String = cleaned
            .lines()
            .rev()
            .take(18)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");

        if self.ollama_model.is_some() && !tail.trim().is_empty() {
            let prompt = format!(
                "You are a deadpan 1990s corporate middle-management status summarizer. \
                 In ONE concise sentence (max 25 words), summarize what coding agent {agent_name} is doing based strictly on these terminal lines:\n\n{tail}"
            );
            if let Some(ans) = self.try_ollama(&prompt) {
                return format!("EXECUTIVE BRIEF ({agent_name}): {}", truncate_clean(&ans, 160));
            }
        }
        self.fallback.summarize_terminal_logs(agent_name, raw_logs)
    }

    fn clean_for_tts(&self, text: &str) -> String {
        self.fallback.clean_for_tts(text)
    }

    fn polish_directive(&self, rough_input: &str) -> String {
        self.fallback.polish_directive(rough_input)
    }
}

fn probe_ollama_small_model(base_url: &str, preferred: Option<&str>) -> Option<String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_millis(250))
        .timeout(Duration::from_millis(600))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{}/api/tags", base_url.trim_end_matches('/')))
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: serde_json::Value = resp.json().ok()?;
    let models = val.get("models")?.as_array()?;
    let names: Vec<String> = models
        .iter()
        .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(str::to_string))
        .collect();
    if let Some(pref) = preferred {
        if names.iter().any(|n| n == pref || n.starts_with(pref)) {
            return Some(pref.to_string());
        }
    }
    // Prefer lightweight small local models only for UI summarization.
    for small in ["qwen2.5:1.5b", "qwen2.5:0.5b", "llama3.2:1b", "llama3.2:3b", "phi3:mini", "gemma2:2b"] {
        if let Some(found) = names.iter().find(|n| n.starts_with(small)) {
            return Some(found.clone());
        }
    }
    names.into_iter().next()
}

/// Strip ANSI CSI/OSC escape sequences so terminal logs are clean for summarization & TTS.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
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
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn truncate_clean(s: &str, max: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max {
        trimmed.to_string()
    } else {
        format!("{}...", &trimmed[..max.saturating_sub(3)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_and_summarizes_blocked_logs() {
        let helper = DeterministicCorporateHelper;
        let raw = "\x1b[33m⚠ PERMISSION REQUIRED: Execute cargo test?\x1b[0m\n[Y] Allow once";
        let summary = helper.summarize_terminal_logs("CLAUDE_CODE", raw);
        assert!(summary.contains("CLAUDE_CODE"));
        assert!(summary.contains("Compliance hold"));
    }

    #[test]
    fn cleans_markdown_and_ansi_for_tts() {
        let helper = DeterministicCorporateHelper;
        let clean = helper.clean_for_tts("\x1b[32m`cargo test`\x1b[0m **passed** #100%");
        assert_eq!(clean, "cargo test passed 100%");
    }
}
