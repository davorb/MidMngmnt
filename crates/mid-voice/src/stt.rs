use crate::audio::write_wav_16k_mono;
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{info, warn};

/// Minimum audio duration (0.15s at 16 kHz) required before attempting real STT.
const MIN_REAL_STT_SAMPLES: usize = 2_400;
/// Minimum peak / RMS amplitude to treat captured audio as non-silent.
const MIN_SPEECH_PEAK: f32 = 0.002;
const MIN_SPEECH_RMS: f32 = 0.0004;

/// Strict local-only Speech-to-Text trait for push-to-talk `[V]`.
pub trait LocalStt: Send + Sync {
    fn backend_name(&self) -> &str;
    fn has_real_backend(&self) -> bool {
        true
    }
    fn transcribe(&self, samples_16k: &[f32]) -> Result<String>;
}

/// Auto-detecting local STT pipeline (strictly local-only):
/// 1. Local Whisper / OpenAI-compatible HTTP server (`MID_WHISPER_URL`, e.g. `whisper.cpp` `server` or `voxtype --api`)
/// 2. Local `whisper-cli` / `whisper-cpp` / `whisper` binary + local GGML model (`MID_WHISPER_MODEL` or standard model dirs)
/// 3. Local `voxtype` CLI (`voxtype --source local -q transcribe <wav>`) when a local model is installed
/// 4. Built-in deadpan corporate dictation simulator (ONLY when no real local STT backend is installed).
pub struct AutoLocalStt {
    whisper_http_url: Option<String>,
    whisper_bin: Option<PathBuf>,
    whisper_model: Option<PathBuf>,
    voxtype_bin: Option<PathBuf>,
    wav_seq: AtomicUsize,
    fallback_counter: AtomicUsize,
}

impl Default for AutoLocalStt {
    fn default() -> Self {
        Self::discover()
    }
}

impl AutoLocalStt {
    pub fn discover() -> Self {
        let whisper_http_url = std::env::var("MID_WHISPER_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let whisper_bin = find_in_path(&["whisper-cli", "whisper-cpp", "whisper"]);
        let whisper_model = find_whisper_model();
        let voxtype_bin = discover_voxtype_local();

        if let Some(url) = &whisper_http_url {
            info!(url = %url, "Local Whisper HTTP STT configured");
        } else if let (Some(b), Some(m)) = (&whisper_bin, &whisper_model) {
            info!(bin = %b.display(), model = %m.display(), "Local whisper.cpp STT ready");
        } else if let Some(vt) = &voxtype_bin {
            info!(bin = %vt.display(), "Local voxtype STT ready");
        } else {
            info!(
                "No local STT engine found (checked MID_WHISPER_URL, whisper-cli + GGML model, voxtype); \
                 using local voice command simulator"
            );
        }

        Self {
            whisper_http_url,
            whisper_bin,
            whisper_model,
            voxtype_bin,
            wav_seq: AtomicUsize::new(0),
            fallback_counter: AtomicUsize::new(0),
        }
    }

    fn next_wav_path(&self) -> PathBuf {
        let seq = self.wav_seq.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "midmngmnt-ptt-{}-{}.wav",
            std::process::id(),
            seq
        ))
    }

    fn transcribe_http(&self, url: &str, wav_path: &Path) -> Result<String> {
        let wav_bytes = std::fs::read(wav_path)
            .with_context(|| format!("Failed reading WAV file {}", wav_path.display()))?;
        let boundary = format!(
            "----midmngmnt-stt-boundary-{}-{}",
            std::process::id(),
            self.wav_seq.load(Ordering::Relaxed)
        );
        let body = build_multipart_wav_body(&boundary, &wav_bytes);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(25))
            .build()?;
        let resp = client
            .post(url)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .with_context(|| format!("Local Whisper HTTP request to {url} failed"))?;
        let status = resp.status();
        let raw_body = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!(
                "Local Whisper HTTP server returned {status}: {}",
                raw_body.trim()
            ));
        }
        let raw_text = if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw_body) {
            json.get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            raw_body
        };
        Ok(clean_transcript(&raw_text))
    }

    fn transcribe_whisper_cli(&self, bin: &Path, model: &Path, wav_path: &Path) -> Result<String> {
        let output = Command::new(bin)
            .arg("-m")
            .arg(model)
            .arg("-f")
            .arg(wav_path)
            .arg("-nt")
            .output()
            .with_context(|| format!("Failed running {}", bin.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("whisper-cli exited {}: {}", output.status, stderr.trim());
            return Err(anyhow!(
                "whisper-cli exited {}: {}",
                output.status,
                stderr.lines().next().unwrap_or("unknown error").trim()
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('['))
            .collect::<Vec<_>>()
            .join(" ");
        Ok(clean_transcript(&text))
    }

    fn transcribe_voxtype(&self, bin: &Path, wav_path: &Path) -> Result<String> {
        let output = Command::new(bin)
            .arg("--source")
            .arg("local")
            .arg("-q")
            .arg("transcribe")
            .arg(wav_path)
            .output()
            .with_context(|| format!("Failed running {}", bin.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .or_else(|| stdout.lines().rev().find(|l| !l.trim().is_empty()))
                .unwrap_or("unknown error")
                .trim();
            warn!("voxtype exited {}: {detail}", output.status);
            return Err(anyhow!("voxtype failed ({}): {detail}", output.status));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(clean_transcript(&parse_voxtype_stdout(&stdout)))
    }
}

impl LocalStt for AutoLocalStt {
    fn backend_name(&self) -> &str {
        if self.whisper_http_url.is_some() {
            "whisper-http (local)"
        } else if self.whisper_bin.is_some() && self.whisper_model.is_some() {
            "whisper.cpp (local)"
        } else if self.voxtype_bin.is_some() {
            "voxtype (local)"
        } else {
            "local-voice-sim"
        }
    }

    fn has_real_backend(&self) -> bool {
        self.whisper_http_url.is_some()
            || (self.whisper_bin.is_some() && self.whisper_model.is_some())
            || self.voxtype_bin.is_some()
    }

    fn transcribe(&self, samples_16k: &[f32]) -> Result<String> {
        // Only use the canned corporate dictation simulator when NO real local STT engine exists.
        if !self.has_real_backend() {
            let canned = [
                "Please summarize your current progress and run the test suite.",
                "Status check: wrap up this refactor and report any blockers.",
                "Per middle management review, verify edge cases before committing.",
                "Expedite the pending build and notify me once tests are green.",
            ];
            let idx = self.fallback_counter.fetch_add(1, Ordering::Relaxed);
            return Ok(canned[idx % canned.len()].to_string());
        }

        if samples_16k.len() < MIN_REAL_STT_SAMPLES {
            return Err(anyhow!(
                "Recording too short ({:.2}s) — press [V], speak, then press [V] again",
                samples_16k.len() as f32 / 16_000.0
            ));
        }

        let (peak, rms) = signal_levels(samples_16k);
        if peak < MIN_SPEECH_PEAK || rms < MIN_SPEECH_RMS {
            return Err(anyhow!(
                "No microphone audio detected — check input device or mic mute"
            ));
        }

        let wav_path = self.next_wav_path();
        write_wav_16k_mono(samples_16k, &wav_path)?;

        let result = if let Some(url) = &self.whisper_http_url {
            self.transcribe_http(url, &wav_path)
        } else if let (Some(bin), Some(model)) = (&self.whisper_bin, &self.whisper_model) {
            self.transcribe_whisper_cli(bin, model, &wav_path)
        } else if let Some(bin) = &self.voxtype_bin {
            self.transcribe_voxtype(bin, &wav_path)
        } else {
            Err(anyhow!("No local STT backend available"))
        };

        let _ = std::fs::remove_file(&wav_path);

        let text = result?;
        if text.is_empty() {
            return Err(anyhow!("No speech detected in recording"));
        }
        Ok(text)
    }
}

fn signal_levels(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f64;
    for &s in samples {
        let a = s.abs();
        if a > peak {
            peak = a;
        }
        sum_sq += (s as f64) * (s as f64);
    }
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    (peak, rms)
}

/// Build an RFC 7578 `multipart/form-data` request body compatible with both
/// `whisper.cpp` `server` (`/inference`) and OpenAI-compatible endpoints (`/v1/audio/transcriptions`).
fn build_multipart_wav_body(boundary: &str, wav_bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\n\
             Content-Disposition: form-data; name=\"model\"\r\n\r\n\
             whisper-1\r\n\
             --{boundary}\r\n\
             Content-Disposition: form-data; name=\"response_format\"\r\n\r\n\
             json\r\n\
             --{boundary}--\r\n"
        )
        .as_bytes(),
    );
    body
}

/// Extract the transcribed text from `voxtype transcribe <wav>` stdout,
/// stripping its diagnostic header lines (`Loading audio file:`, `Audio format:`, `Processing ... samples`).
pub(crate) fn parse_voxtype_stdout(stdout: &str) -> String {
    let lines: Vec<&str> = stdout.lines().collect();
    let start_idx = lines
        .iter()
        .position(|l| {
            let t = l.trim();
            t.starts_with("Processing ") && t.contains(" samples")
        })
        .map(|i| i + 1)
        .unwrap_or(0);

    lines[start_idx..]
        .iter()
        .map(|l| l.trim())
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with("Loading audio file:")
                && !l.starts_with("Audio format:")
                && !(l.starts_with("Processing ") && l.contains(" samples"))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Normalize transcript whitespace and drop pure Whisper non-speech markers (e.g. `[BLANK_AUDIO]`).
pub(crate) fn clean_transcript(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with('[') && lower.ends_with(']'))
        || (lower.starts_with('(') && lower.ends_with(')'))
    {
        return String::new();
    }
    if trimmed.chars().all(|c| c.is_ascii_punctuation()) {
        return String::new();
    }
    trimmed.to_string()
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn discover_voxtype_local() -> Option<PathBuf> {
    let bin = if let Ok(explicit) = std::env::var("MID_VOXTYPE_BIN") {
        let pb = PathBuf::from(explicit);
        if pb.is_file() { Some(pb) } else { None }
    } else {
        find_in_path(&["voxtype"])
    }?;

    if has_voxtype_local_model() {
        Some(bin)
    } else {
        warn!(
            bin = %bin.display(),
            "Found voxtype binary but no downloaded local models in voxtype models directory"
        );
        None
    }
}

fn has_voxtype_local_model() -> bool {
    let mut candidate_dirs = Vec::new();
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
        if !xdg_data.trim().is_empty() {
            candidate_dirs.push(PathBuf::from(xdg_data).join("voxtype/models"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        candidate_dirs.push(PathBuf::from(home).join(".local/share/voxtype/models"));
    }

    for dir in candidate_dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with('.') || name_str == "CACHEDIR.TAG" {
                    continue;
                }
                let p = entry.path();
                if p.is_file() || p.is_dir() {
                    return true;
                }
            }
        }
    }
    false
}

fn find_whisper_model() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MID_WHISPER_MODEL") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let dirs = [
        PathBuf::from(&home).join(".local/share/whisper"),
        PathBuf::from(&home).join(".local/share/whisper.cpp"),
        PathBuf::from(&home).join(".local/share/voxtype/models"),
        PathBuf::from(&home).join(".cache/whisper"),
        PathBuf::from(&home).join("models"),
    ];
    for d in dirs {
        if let Ok(entries) = std::fs::read_dir(d) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("bin")
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.contains("ggml"))
                        .unwrap_or(false)
                {
                    return Some(p);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_voxtype_stdout_stripping_headers() {
        let sample = "\
Loading audio file: \"/tmp/midmngmnt-ptt-123.wav\"\n\
Audio format: 16000 Hz, 1 channel(s), Int\n\
Processing 32000 samples (2.00s)...\n\
\n\
Run cargo test and check the logs.\n";
        assert_eq!(
            parse_voxtype_stdout(sample),
            "Run cargo test and check the logs."
        );
    }

    #[test]
    fn parses_voxtype_empty_stdout() {
        let sample = "\
Loading audio file: \"/tmp/midmngmnt-ptt-123.wav\"\n\
Audio format: 16000 Hz, 1 channel(s), Int\n\
Processing 16000 samples (1.00s)...\n\
\n\
\n";
        assert_eq!(parse_voxtype_stdout(sample), "");
    }

    #[test]
    fn cleans_non_speech_markers_and_preserves_real_speech() {
        assert_eq!(clean_transcript("  [BLANK_AUDIO]  "), "");
        assert_eq!(clean_transcript("(silence)"), "");
        assert_eq!(clean_transcript("..."), "");
        assert_eq!(
            clean_transcript("  Please   check the build.  "),
            "Please check the build."
        );
    }

    #[test]
    fn builds_valid_multipart_body() {
        let body = build_multipart_wav_body("BOUND", b"RIFFDATA");
        let s = String::from_utf8_lossy(&body);
        assert!(s.contains("--BOUND\r\n"));
        assert!(s.contains("name=\"file\"; filename=\"audio.wav\""));
        assert!(s.contains("RIFFDATA"));
        assert!(s.contains("name=\"model\""));
        assert!(s.contains("--BOUND--\r\n"));
    }

    #[test]
    fn real_backend_rejects_short_or_silent_audio_instead_of_sim_fallback() {
        let stt = AutoLocalStt {
            whisper_http_url: None,
            whisper_bin: None,
            whisper_model: None,
            voxtype_bin: Some(PathBuf::from("/nonexistent/voxtype")),
            wav_seq: AtomicUsize::new(0),
            fallback_counter: AtomicUsize::new(0),
        };
        assert!(stt.has_real_backend());
        assert_eq!(stt.backend_name(), "voxtype (local)");

        // Too short
        let err = stt.transcribe(&vec![0.5; 500]).unwrap_err();
        assert!(err.to_string().contains("too short"));

        // Pure silence
        let err = stt.transcribe(&vec![0.0; 16_000]).unwrap_err();
        assert!(err.to_string().contains("No microphone audio detected"));
    }

    #[test]
    #[ignore = "requires local audio hardware and installed STT engine"]
    fn live_local_mic_and_stt_smoke_check() {
        use crate::audio::{MicCapture, WAVEFORM_BARS};
        use std::sync::{Arc, Mutex};

        let stt = AutoLocalStt::discover();
        println!("STT backend: {} (real={})", stt.backend_name(), stt.has_real_backend());
        assert!(stt.has_real_backend(), "Expected a real local STT backend to be discovered");

        let wf = Arc::new(Mutex::new([0.0f32; WAVEFORM_BARS]));
        let mic = MicCapture::start(wf);
        println!(
            "Hardware mic: {} (err={:?})",
            mic.has_hardware_mic(),
            mic.open_error()
        );
        assert!(
            mic.has_hardware_mic(),
            "Expected hardware mic to open cleanly: {:?}",
            mic.open_error()
        );
        std::thread::sleep(std::time::Duration::from_millis(400));
        let samples = mic.finish();
        let (peak, rms) = signal_levels(&samples);
        println!(
            "Captured {} samples ({:.2}s), peak={:.5}, rms={:.5}",
            samples.len(),
            samples.len() as f32 / 16_000.0,
            peak,
            rms
        );
        assert!(
            samples.len() >= 2400,
            "Expected >= 0.15s of captured audio, got {} samples",
            samples.len()
        );

        // Exercise the real STT binary with a 1s non-silent tone (should return no speech, NOT a process/CLI error).
        let tone: Vec<f32> = (0..16_000)
            .map(|i| 0.25 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin())
            .collect();
        match stt.transcribe(&tone) {
            Ok(text) => println!("STT returned text: {text:?}"),
            Err(e) => {
                let msg = e.to_string();
                println!("STT returned expected non-speech error: {msg}");
                assert!(
                    msg.contains("No speech detected"),
                    "Unexpected STT failure: {msg}"
                );
            }
        }
    }
}
