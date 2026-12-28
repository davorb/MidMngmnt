use crate::audio::{AudioOutput, WAVEFORM_BARS, decode_wav_pcm16, synth_retro_intercom_speech};
use anyhow::Result;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{info, warn};

/// Strict local-only Text-to-Speech trait for deadpan agent voice responses.
pub trait LocalTts: Send + Sync {
    fn backend_name(&self) -> &str;
    /// Synthesize and play speech through `audio_out` while animating the HUD waveform.
    fn speak(
        &self,
        text: &str,
        audio_out: Option<&AudioOutput>,
        waveform: &Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    ) -> Result<()> {
        self.speak_cancellable(text, audio_out, waveform, &|| true)
    }

    /// Synthesize and play speech while periodically checking `should_continue`.
    /// When `should_continue()` returns `false`, playback stops immediately and clears audio/waveform.
    fn speak_cancellable(
        &self,
        text: &str,
        audio_out: Option<&AudioOutput>,
        waveform: &Arc<Mutex<[f32; WAVEFORM_BARS]>>,
        should_continue: &(dyn Fn() -> bool + Sync),
    ) -> Result<()>;
}

/// Auto-detecting local TTS pipeline:
/// 1. Local `piper` CLI with `.onnx` voice model (`MID_PIPER_MODEL`)
/// 2. Local Kokoro HTTP TTS server (`MID_KOKORO_URL`)
/// 3. Local `espeak-ng` / `espeak` CLI (flat deadpan intonation)
/// 4. Built-in `RetroIntercomSynth` (plays 90s lo-fi formant intercom voice via `cpal`!)
pub struct AutoLocalTts {
    piper_bin: Option<PathBuf>,
    piper_model: Option<PathBuf>,
    kokoro_url: Option<String>,
    espeak_bin: Option<PathBuf>,
}

impl Default for AutoLocalTts {
    fn default() -> Self {
        Self::discover()
    }
}

impl AutoLocalTts {
    pub fn discover() -> Self {
        let piper_bin = find_bin(&["piper", "piper-tts"]);
        let piper_model = find_piper_model();
        let kokoro_url = std::env::var("MID_KOKORO_URL").ok();
        let espeak_bin = find_bin(&["espeak-ng", "espeak"]);

        if let (Some(b), Some(m)) = (&piper_bin, &piper_model) {
            info!(bin = %b.display(), model = %m.display(), "Local Piper TTS ready");
        } else if let Some(u) = &kokoro_url {
            info!(url = %u, "Local Kokoro TTS configured");
        } else if let Some(e) = &espeak_bin {
            info!(bin = %e.display(), "Local espeak-ng TTS ready");
        } else {
            info!("Using built-in Retro Intercom TTS synth (set MID_PIPER_MODEL or MID_KOKORO_URL for neural local TTS)");
        }

        Self {
            piper_bin,
            piper_model,
            kokoro_url,
            espeak_bin,
        }
    }

    fn try_piper(&self, text: &str) -> Option<Vec<u8>> {
        let (bin, model) = (self.piper_bin.as_ref()?, self.piper_model.as_ref()?);
        let out_wav = std::env::temp_dir().join(format!("midmngmnt-piper-{}.wav", std::process::id()));
        let mut child = Command::new(bin)
            .arg("--model")
            .arg(model)
            .arg("--output_file")
            .arg(&out_wav)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let status = child.wait().ok()?;
        if status.success() {
            let bytes = std::fs::read(&out_wav).ok();
            let _ = std::fs::remove_file(&out_wav);
            bytes
        } else {
            let _ = std::fs::remove_file(&out_wav);
            None
        }
    }

    fn try_kokoro(&self, text: &str) -> Option<Vec<u8>> {
        let url = self.kokoro_url.as_ref()?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .ok()?;
        let resp = client
            .post(url)
            .json(&serde_json::json!({
                "model": "kokoro",
                "voice": "am_michael",
                "input": text,
                "response_format": "wav"
            }))
            .send()
            .ok()?;
        if resp.status().is_success() {
            resp.bytes().ok().map(|b| b.to_vec())
        } else {
            None
        }
    }

    fn try_espeak_wav(&self, text: &str) -> Option<Vec<u8>> {
        let bin = self.espeak_bin.as_ref()?;
        let output = Command::new(bin)
            .args(["-s", "155", "-p", "35", "--stdout", text])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if output.status.success() && output.stdout.len() >= 44 {
            Some(output.stdout)
        } else {
            None
        }
    }

    fn try_espeak_direct(&self, text: &str, should_continue: &(dyn Fn() -> bool + Sync)) -> bool {
        let Some(bin) = &self.espeak_bin else {
            return false;
        };
        let Ok(mut child) = Command::new(bin)
            .args(["-s", "155", "-p", "35", text])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        loop {
            if !should_continue() {
                let _ = child.kill();
                let _ = child.wait();
                return true;
            }
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => return false,
            }
        }
    }
}

impl LocalTts for AutoLocalTts {
    fn backend_name(&self) -> &str {
        if self.piper_bin.is_some() && self.piper_model.is_some() {
            "piper (local)"
        } else if self.kokoro_url.is_some() {
            "kokoro (local)"
        } else if self.espeak_bin.is_some() {
            "espeak-ng (local)"
        } else {
            "retro-intercom (local)"
        }
    }

    fn speak_cancellable(
        &self,
        text: &str,
        audio_out: Option<&AudioOutput>,
        waveform: &Arc<Mutex<[f32; WAVEFORM_BARS]>>,
        should_continue: &(dyn Fn() -> bool + Sync),
    ) -> Result<()> {
        // When audio output is disabled (headless tests, `--screenshot`, `--mute`),
        // never spawn external TTS binaries or block sleeping on silent PCM playback.
        if audio_out.is_none() || !should_continue() || text.trim().is_empty() {
            return Ok(());
        }

        // 1. Piper or Kokoro WAV playback
        if let Some(wav_bytes) = self.try_piper(text).or_else(|| self.try_kokoro(text)) {
            if !should_continue() {
                return Ok(());
            }
            if let Ok((pcm, sr)) = decode_wav_pcm16(&wav_bytes) {
                play_pcm_with_waveform(&pcm, sr, audio_out, waveform, should_continue);
                return Ok(());
            }
        }

        // 2. espeak-ng local speech (prefer `--stdout` WAV through cpal for live waveform & instant mute)
        if let Some(wav_bytes) = self.try_espeak_wav(text) {
            if !should_continue() {
                return Ok(());
            }
            if let Ok((pcm, sr)) = decode_wav_pcm16(&wav_bytes) {
                play_pcm_with_waveform(&pcm, sr, audio_out, waveform, should_continue);
                return Ok(());
            }
        }
        if should_continue() && self.try_espeak_direct(text, should_continue) {
            return Ok(());
        }

        // 3. Built-in zero-dependency 90s retro corporate intercom formant synth
        if !should_continue() {
            return Ok(());
        }
        let pcm = synth_retro_intercom_speech(text);
        play_pcm_with_waveform(&pcm, 22_050, audio_out, waveform, should_continue);
        Ok(())
    }
}

fn play_pcm_with_waveform(
    pcm: &[f32],
    sample_rate: u32,
    audio_out: Option<&AudioOutput>,
    waveform: &Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    should_continue: &(dyn Fn() -> bool + Sync),
) {
    if !should_continue() {
        if let Some(out) = audio_out {
            out.clear_voice();
        }
        if let Ok(mut wf) = waveform.lock() {
            *wf = [0.0; WAVEFORM_BARS];
        }
        return;
    }

    if let Some(out) = audio_out {
        out.push_voice(pcm, sample_rate);
    }

    let chunk_size = (sample_rate as usize / 28).max(1);
    for chunk in pcm.chunks(chunk_size) {
        if !should_continue() {
            if let Some(out) = audio_out {
                out.clear_voice();
            }
            break;
        }
        let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
        let bar = (rms * 7.5).clamp(0.06, 0.95);
        if let Ok(mut wf) = waveform.lock() {
            wf.rotate_left(1);
            wf[WAVEFORM_BARS - 1] = bar;
        }
        std::thread::sleep(Duration::from_millis(32));
    }
    if let Ok(mut wf) = waveform.lock() {
        *wf = [0.0; WAVEFORM_BARS];
    }
}

fn find_bin(names: &[&str]) -> Option<PathBuf> {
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

fn find_piper_model() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MID_PIPER_MODEL") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let dir = PathBuf::from(&home).join(".local/share/piper");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("onnx") {
                return Some(p);
            }
        }
    }
    warn!(target: "mid_voice", "No local Piper .onnx voice found in ~/.local/share/piper");
    None
}
