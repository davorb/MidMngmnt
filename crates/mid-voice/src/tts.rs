use crate::audio::{AudioOutput, WAVEFORM_BARS, decode_wav_pcm16};
use anyhow::{Context, Result, anyhow};
use espeak_ng::{EspeakNg, Parameter, TextToPhonemesOptions};
use kittentts::KittenTTS;
use kittentts::download::{LoadProgress, ModelConfig};
use kittentts::preprocess::TextPreprocessor;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

const DEFAULT_KITTENTTS_REPO: &str = "KittenML/kitten-tts-micro-0.8";
const DEFAULT_KITTENTTS_VOICE: &str = "Jasper";
const DEFAULT_KITTENTTS_SPEED: f32 = 1.0;
const KITTEN_MAX_CHUNK_CHARS: usize = 360;

const KITTEN_UNINIT: u8 = 0;
const KITTEN_LOADING: u8 = 1;
const KITTEN_READY: u8 = 2;
const KITTEN_FAILED: u8 = 3;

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

/// Lazily extract bundled pure-Rust `espeak-ng` data once per process.
fn embedded_espeak_data_dir() -> Result<&'static Path> {
    static DATA_DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let res = DATA_DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join("midmngmnt-espeak-ng-data");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed creating espeak-ng data dir {}: {e}", dir.display()))?;
        espeak_ng::install_bundled_data(&dir)
            .map_err(|e| format!("Failed installing bundled espeak-ng data: {e}"))?;
        Ok(dir)
    });
    match res {
        Ok(p) => Ok(p.as_path()),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

fn open_embedded_espeak_en_us() -> Result<EspeakNg> {
    let data_dir = embedded_espeak_data_dir()?;
    EspeakNg::with_data_dir("en-us", data_dir)
        .or_else(|_| EspeakNg::with_data_dir("en", data_dir))
        .map_err(|e| anyhow!("Embedded espeak-ng init failed: {e}"))
}

/// Convert English text into `en-us` IPA with preserved punctuation for KittenTTS.
pub(crate) fn phonemize_en_us(text: &str) -> Result<String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let engine = open_embedded_espeak_en_us()?;
    let opts = TextToPhonemesOptions {
        preserve_punctuation: true,
        flatten_clauses: true,
        markup: false,
    };
    let ipa = engine
        .text_to_phonemes_with_options(text, opts)
        .map_err(|e| anyhow!("espeak-ng en-us phonemize failed: {e}"))?;
    // Normalize remaining British RP vowels emitted by pure-Rust espeak-ng 0.1 into General American
    // IPA matching KittenTTS's `en-us` training distribution.
    let normalized = ipa
        .trim()
        .replace('ɒ', "ɑː")
        .replace("əʊ", "oʊ");
    Ok(normalized)
}

/// Synthesize real spoken English words 100% offline using the embedded pure-Rust `espeak-ng`
/// formant synthesizer (zero external binaries, zero network).
pub(crate) fn synthesize_embedded_espeak(text: &str) -> Result<(Vec<f32>, u32)> {
    if text.trim().is_empty() {
        return Err(anyhow!("Cannot synthesize empty text"));
    }
    let mut engine = open_embedded_espeak_en_us()?;
    engine.set_parameter(Parameter::Rate, 160);
    engine.set_parameter(Parameter::Pitch, 42);
    let (pcm_i16, sr) = engine
        .synth(text)
        .map_err(|e| anyhow!("Embedded espeak-ng synthesis failed: {e}"))?;
    let mut pcm: Vec<f32> = pcm_i16.into_iter().map(|s| s as f32 / 32768.0).collect();
    sanitize_and_normalize_pcm(&mut pcm);
    if pcm.is_empty() {
        return Err(anyhow!("Embedded espeak-ng returned empty audio"));
    }
    Ok((pcm, sr))
}

fn ensure_chunk_punctuation(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return String::new();
    }
    match t.chars().last() {
        Some('.' | '!' | '?' | ',' | ';' | ':') => t.to_string(),
        _ => format!("{t}."),
    }
}

fn chunk_text_for_kitten(text: &str, max_len: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current_sentence = String::new();

    for ch in text.chars() {
        current_sentence.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            push_wrapped_chunk(&mut chunks, current_sentence.trim(), max_len);
            current_sentence.clear();
        }
    }
    if !current_sentence.trim().is_empty() {
        push_wrapped_chunk(&mut chunks, current_sentence.trim(), max_len);
    }
    chunks
}

fn push_wrapped_chunk(out: &mut Vec<String>, sentence: &str, max_len: usize) {
    if sentence.is_empty() {
        return;
    }
    if sentence.len() <= max_len {
        out.push(ensure_chunk_punctuation(sentence));
        return;
    }
    let mut buf = String::new();
    for word in sentence.split_whitespace() {
        if !buf.is_empty() && buf.len() + 1 + word.len() > max_len {
            out.push(ensure_chunk_punctuation(buf.trim()));
            buf.clear();
        }
        if !buf.is_empty() {
            buf.push(' ');
        }
        buf.push_str(word);
    }
    if !buf.trim().is_empty() {
        out.push(ensure_chunk_punctuation(buf.trim()));
    }
}

enum KittenState {
    Uninitialized,
    Ready(Arc<KittenTTS>),
    Failed(String),
}

struct KittenBackend {
    repo_id: String,
    local_dir: Option<PathBuf>,
    voice: String,
    speed: f32,
    preprocessor: TextPreprocessor,
    status: AtomicU8,
    state: Mutex<KittenState>,
}

impl KittenBackend {
    fn from_env() -> Option<Self> {
        if let Ok(disabled) = std::env::var("MID_KITTENTTS_DISABLE") {
            let v = disabled.trim().to_ascii_lowercase();
            if v == "1" || v == "true" || v == "yes" {
                return None;
            }
        }
        let local_dir = std::env::var("MID_KITTENTTS_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let repo_id = std::env::var("MID_KITTENTTS_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_KITTENTTS_REPO.to_string());
        let voice = std::env::var("MID_KITTENTTS_VOICE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_KITTENTTS_VOICE.to_string());
        let speed = std::env::var("MID_KITTENTTS_SPEED")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .map(|s| s.clamp(0.5, 2.0))
            .unwrap_or(DEFAULT_KITTENTTS_SPEED);

        Some(Self {
            repo_id,
            local_dir,
            voice,
            speed,
            preprocessor: TextPreprocessor::new(),
            status: AtomicU8::new(KITTEN_UNINIT),
            state: Mutex::new(KittenState::Uninitialized),
        })
    }

    fn status(&self) -> u8 {
        self.status.load(Ordering::Acquire)
    }

    fn get_or_load(&self) -> Result<Arc<KittenTTS>> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            KittenState::Ready(tts) => return Ok(Arc::clone(tts)),
            KittenState::Failed(msg) => return Err(anyhow!("{msg}")),
            KittenState::Uninitialized => {}
        }

        self.status.store(KITTEN_LOADING, Ordering::Release);
        let load_result = if let Some(dir) = &self.local_dir {
            info!(dir = %dir.display(), "Loading local KittenTTS model from directory");
            load_kitten_from_dir(dir)
        } else {
            info!(
                repo = %self.repo_id,
                voice = %self.voice,
                "Initializing built-in KittenTTS neural voice (cached in HuggingFace Hub cache)"
            );
            kittentts::download::load_from_hub_cb(&self.repo_id, |ev| match ev {
                LoadProgress::Fetching { step, total, file } => {
                    info!(step, total, file = %file, "Preparing KittenTTS voice asset");
                }
                LoadProgress::Loading => {
                    info!("Loading KittenTTS ONNX session");
                }
            })
        };

        match load_result {
            Ok(tts) => {
                let arc = Arc::new(tts);
                *guard = KittenState::Ready(Arc::clone(&arc));
                self.status.store(KITTEN_READY, Ordering::Release);
                info!(
                    voice = %self.voice,
                    sample_rate = kittentts::SAMPLE_RATE,
                    "Built-in KittenTTS neural TTS ready"
                );
                Ok(arc)
            }
            Err(err) => {
                let msg = format!("{err:#}");
                warn!(error = %msg, "Failed to initialize built-in KittenTTS neural TTS");
                *guard = KittenState::Failed(msg.clone());
                self.status.store(KITTEN_FAILED, Ordering::Release);
                Err(anyhow!("{msg}"))
            }
        }
    }

    fn synthesize(&self, text: &str) -> Result<(Vec<f32>, u32)> {
        let tts = self.get_or_load()?;
        let cleaned = self.preprocessor.process(text);
        let chunks = chunk_text_for_kitten(&cleaned, KITTEN_MAX_CHUNK_CHARS);
        let mut pcm = Vec::new();
        for chunk in chunks {
            let ipa = phonemize_en_us(&chunk)?;
            if ipa.is_empty() {
                continue;
            }
            let part = tts
                .generate_from_ipa(&ipa, &self.voice, self.speed, chunk.len())
                .with_context(|| format!("KittenTTS synthesis failed for voice '{}'", self.voice))?;
            pcm.extend_from_slice(&part);
        }
        sanitize_and_normalize_pcm(&mut pcm);
        if pcm.is_empty() {
            return Err(anyhow!("KittenTTS produced empty audio"));
        }
        Ok((pcm, kittentts::SAMPLE_RATE))
    }
}

fn load_kitten_from_dir(dir: &Path) -> Result<KittenTTS> {
    let config_path = dir.join("config.json");
    let config_bytes = std::fs::read(&config_path)
        .with_context(|| format!("Cannot read KittenTTS config {}", config_path.display()))?;
    let config: ModelConfig = serde_json::from_slice(&config_bytes)
        .with_context(|| format!("Invalid KittenTTS config {}", config_path.display()))?;
    let model_path = dir.join(&config.model_file);
    let voices_path = dir.join(&config.voices);
    KittenTTS::load(
        &model_path,
        &voices_path,
        config.speed_priors,
        config.voice_aliases,
    )
}

/// Auto-detecting local real-speech TTS pipeline:
/// 1. Local `piper` CLI with `.onnx` voice model (`MID_PIPER_MODEL` or `~/.local/share/piper/*.onnx`)
/// 2. Local Kokoro HTTP TTS server (`MID_KOKORO_URL`)
/// 3. Built-in local `KittenTTS` neural voice (in-process ONNX + pure-Rust `espeak-ng` `en-us` G2P)
/// 4. Local `espeak-ng` / `espeak` CLI (if installed)
/// 5. Embedded pure-Rust `espeak-ng` real-speech formant synthesizer (100% offline zero-dependency fallback)
///
/// Always produces real spoken English words — never unintelligible tone beeps.
pub struct AutoLocalTts {
    piper_bin: Option<PathBuf>,
    piper_model: Option<PathBuf>,
    kokoro_url: Option<String>,
    kitten: Option<KittenBackend>,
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
        let kokoro_url = std::env::var("MID_KOKORO_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let kitten = KittenBackend::from_env();
        let espeak_bin = find_bin(&["espeak-ng", "espeak"]);

        if let (Some(b), Some(m)) = (&piper_bin, &piper_model) {
            info!(bin = %b.display(), model = %m.display(), "Local Piper TTS ready");
        } else if let Some(u) = &kokoro_url {
            info!(url = %u, "Local Kokoro TTS configured");
        } else if let Some(k) = &kitten {
            info!(
                model = %k.repo_id,
                voice = %k.voice,
                "Built-in local KittenTTS neural voice configured"
            );
        } else if let Some(e) = &espeak_bin {
            info!(bin = %e.display(), "Local espeak-ng CLI TTS ready");
        } else {
            info!("Built-in embedded espeak-ng local TTS ready");
        }

        Self {
            piper_bin,
            piper_model,
            kokoro_url,
            kitten,
            espeak_bin,
        }
    }

    /// Returns `true` when the built-in neural KittenTTS backend is the active primary backend
    /// (i.e. no explicit Piper or Kokoro override is configured).
    pub fn uses_builtin_neural(&self) -> bool {
        !(self.piper_bin.is_some() && self.piper_model.is_some())
            && self.kokoro_url.is_none()
            && self.kitten.is_some()
    }

    /// Preload the built-in neural TTS session on a background thread so the first spoken line
    /// plays without startup latency. Safe to skip in headless/muted sessions.
    pub fn prepare(&self) {
        if self.uses_builtin_neural()
            && let Some(kitten) = &self.kitten
        {
            let _ = kitten.get_or_load();
        }
    }

    /// Synthesize text directly to mono `f32` PCM and sample rate using the active real-speech
    /// backend without playing it.
    pub fn synthesize_pcm(&self, text: &str) -> Result<(Vec<f32>, u32)> {
        if text.trim().is_empty() {
            return Err(anyhow!("Cannot synthesize empty text"));
        }
        if let Some(wav_bytes) = self.try_piper(text).or_else(|| self.try_kokoro(text))
            && let Ok((mut pcm, sr)) = decode_wav_pcm16(&wav_bytes)
        {
            sanitize_and_normalize_pcm(&mut pcm);
            return Ok((pcm, sr));
        }
        if let Some(kitten) = &self.kitten {
            match kitten.synthesize(text) {
                Ok(audio) => return Ok(audio),
                Err(e) => {
                    warn!(error = %e, "Built-in KittenTTS failed; falling back to local espeak-ng");
                }
            }
        }
        if let Some(wav_bytes) = self.try_espeak_wav(text)
            && let Ok((mut pcm, sr)) = decode_wav_pcm16(&wav_bytes)
        {
            sanitize_and_normalize_pcm(&mut pcm);
            return Ok((pcm, sr));
        }
        synthesize_embedded_espeak(text)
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
            .args(["-v", "en-us", "-s", "155", "-p", "40", "--stdout", text])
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
            .args(["-v", "en-us", "-s", "155", "-p", "40", text])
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
        } else if let Some(kitten) = &self.kitten {
            match kitten.status() {
                KITTEN_LOADING => "kittentts (loading)",
                KITTEN_FAILED => "espeak-ng (local)",
                _ => "kittentts (local)",
            }
        } else {
            "espeak-ng (local)"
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
        // never spawn external TTS binaries, download models, or block on silent PCM playback.
        if audio_out.is_none() || !should_continue() || text.trim().is_empty() {
            return Ok(());
        }

        // 1. Explicit Piper or Kokoro HTTP WAV playback
        if let Some(wav_bytes) = self.try_piper(text).or_else(|| self.try_kokoro(text)) {
            if !should_continue() {
                return Ok(());
            }
            if let Ok((mut pcm, sr)) = decode_wav_pcm16(&wav_bytes) {
                sanitize_and_normalize_pcm(&mut pcm);
                play_pcm_with_waveform(&pcm, sr, audio_out, waveform, should_continue);
                return Ok(());
            }
        }

        // 2. Built-in in-process neural KittenTTS (real human speech, 24 kHz mono)
        if let Some(kitten) = &self.kitten {
            match kitten.synthesize(text) {
                Ok((pcm, sr)) => {
                    if !should_continue() {
                        return Ok(());
                    }
                    play_pcm_with_waveform(&pcm, sr, audio_out, waveform, should_continue);
                    return Ok(());
                }
                Err(e) => {
                    warn!(error = %e, "Built-in KittenTTS failed; falling back to local espeak-ng");
                }
            }
        }

        // 3. System espeak-ng CLI (prefer `--stdout` WAV through cpal for live waveform & instant mute)
        if let Some(wav_bytes) = self.try_espeak_wav(text) {
            if !should_continue() {
                return Ok(());
            }
            if let Ok((mut pcm, sr)) = decode_wav_pcm16(&wav_bytes) {
                sanitize_and_normalize_pcm(&mut pcm);
                play_pcm_with_waveform(&pcm, sr, audio_out, waveform, should_continue);
                return Ok(());
            }
        }
        if should_continue() && self.try_espeak_direct(text, should_continue) {
            return Ok(());
        }

        // 4. Built-in embedded pure-Rust espeak-ng (100% offline real English speech fallback)
        if !should_continue() {
            return Ok(());
        }
        if let Ok((pcm, sr)) = synthesize_embedded_espeak(text) {
            if !should_continue() {
                return Ok(());
            }
            play_pcm_with_waveform(&pcm, sr, audio_out, waveform, should_continue);
        }
        Ok(())
    }
}

/// Sanitize non-finite samples and gently limit peaks so neural TTS never clips `cpal` output.
pub(crate) fn sanitize_and_normalize_pcm(pcm: &mut [f32]) {
    let mut peak = 0.0f32;
    for s in pcm.iter_mut() {
        if !s.is_finite() {
            *s = 0.0;
        } else {
            peak = peak.max(s.abs());
        }
    }
    if peak > 0.90 {
        let gain = 0.90 / peak;
        for s in pcm.iter_mut() {
            *s *= gain;
        }
    }
}

fn play_pcm_with_waveform(
    pcm: &[f32],
    sample_rate: u32,
    audio_out: Option<&AudioOutput>,
    waveform: &Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    should_continue: &(dyn Fn() -> bool + Sync),
) {
    if pcm.is_empty() || sample_rate == 0 || !should_continue() {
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

    let chunk_size = (sample_rate as usize / 30).max(1);
    let playback_start = Instant::now();
    let mut samples_elapsed = 0usize;

    for chunk in pcm.chunks(chunk_size) {
        if !should_continue() {
            if let Some(out) = audio_out {
                out.clear_voice();
            }
            break;
        }
        let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
        let bar = (rms * 5.5).clamp(0.05, 0.95);
        if let Ok(mut wf) = waveform.lock() {
            wf.rotate_left(1);
            wf[WAVEFORM_BARS - 1] = bar;
        }

        samples_elapsed += chunk.len();
        let target_elapsed = Duration::from_secs_f64(samples_elapsed as f64 / sample_rate as f64);
        while let Some(rem) = target_elapsed.checked_sub(playback_start.elapsed()) {
            if !should_continue() {
                if let Some(out) = audio_out {
                    out.clear_voice();
                }
                if let Ok(mut wf) = waveform.lock() {
                    *wf = [0.0; WAVEFORM_BARS];
                }
                return;
            }
            if rem.is_zero() {
                break;
            }
            std::thread::sleep(rem.min(Duration::from_millis(16)));
        }
    }

    // Wait briefly for the hardware audio ring to drain the tail samples so queued speech never
    // cuts off the final syllable.
    if let Some(out) = audio_out {
        let drain_deadline = Instant::now() + Duration::from_millis(400);
        while out.has_pending_voice() && Instant::now() < drain_deadline {
            if !should_continue() {
                out.clear_voice();
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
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
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tts_discovers_real_speech_backend_not_retro_beeps() {
        let tts = AutoLocalTts::discover();
        let name = tts.backend_name();
        assert!(
            !name.contains("retro-intercom"),
            "TTS must never default to retro-intercom beeps, got: {name}"
        );
        assert!(
            matches!(
                name,
                "kittentts (local)" | "piper (local)" | "kokoro (local)" | "espeak-ng (local)"
            ),
            "Unexpected TTS backend name: {name}"
        );
    }

    #[test]
    fn sanitize_and_normalize_clamps_peaks_and_clears_nan() {
        let mut pcm = vec![0.5, f32::NAN, -1.8, f32::INFINITY, 0.9];
        sanitize_and_normalize_pcm(&mut pcm);
        assert!(pcm.iter().all(|s| s.is_finite()));
        assert_eq!(pcm[1], 0.0);
        assert_eq!(pcm[3], 0.0);
        assert!((pcm[2] + 0.90).abs() < 1e-4);
        assert!((pcm[0] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn headless_speak_skips_model_loading_and_returns_immediately() {
        let tts = AutoLocalTts::discover();
        let wf = Arc::new(Mutex::new([0.0f32; WAVEFORM_BARS]));
        tts.speak_cancellable("Testing headless no-op.", None, &wf, &|| true)
            .unwrap();
        if let Some(k) = &tts.kitten {
            assert_eq!(k.status(), KITTEN_UNINIT);
        }
    }

    #[test]
    fn embedded_espeak_produces_american_english_ipa_and_offline_pcm() {
        let ipa = phonemize_en_us("Heading to the break room for lukewarm coffee.").unwrap();
        assert!(!ipa.is_empty(), "expected non-empty IPA");
        assert!(
            ipa.contains("ɹ"),
            "expected rhotic en-us IPA, got: {ipa:?}"
        );

        let (pcm, sr) = synthesize_embedded_espeak("Build completed.").unwrap();
        assert_eq!(sr, 22_050);
        assert!(pcm.len() > 8_000, "expected real speech waveform, got {} samples", pcm.len());
        let peak = pcm.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.05 && peak <= 0.91, "unexpected peak amplitude: {peak}");
    }

    #[test]
    #[ignore = "downloads/loads local KittenTTS ONNX model and verifies speech intelligibility"]
    fn live_kittentts_synthesizes_real_human_words_verified_by_local_stt() {
        use crate::audio::resample_to_16k;
        use crate::stt::{AutoLocalStt, LocalStt};

        let phrases = [
            ("Heading to the break room for lukewarm coffee.", &["break", "coffee"][..]),
            ("Per my last message, please expedite the pending build.", &["message", "build"][..]),
            ("Compliance hold detected. Please approve in terminal inspect.", &["compliance", "terminal"][..]),
        ];
        let tts = AutoLocalTts::discover();
        let stt = AutoLocalStt::discover();
        for (phrase, expected_words) in phrases {
            let ipa = phonemize_en_us(phrase).unwrap();
            let t0 = Instant::now();
            let (pcm, sr) = tts.synthesize_pcm(phrase).expect("KittenTTS synthesis failed");
            let elapsed = t0.elapsed();
            let dur_secs = pcm.len() as f32 / sr as f32;
            let peak = pcm.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
            println!(
                "Phrase: {phrase:?}\n  en-us IPA: {ipa:?}\n  Synthesized via {} in {:.2}s: {} samples @ {} Hz ({:.2}s audio, peak={:.3})",
                tts.backend_name(),
                elapsed.as_secs_f32(),
                pcm.len(),
                sr,
                dur_secs,
                peak
            );
            assert!(sr >= 16_000, "unexpected sample rate {sr}");
            assert!(dur_secs > 1.0 && dur_secs < 12.0, "unexpected duration {dur_secs}s");
            assert!(peak > 0.05, "synthesized audio is near-silent (peak={peak})");

            if stt.has_real_backend() {
                let pcm_16k = resample_to_16k(&pcm, sr);
                let transcript = stt
                    .transcribe(&pcm_16k)
                    .expect("Local Whisper STT should transcribe synthesized speech");
                println!("  STT ({}) => {:?}", stt.backend_name(), transcript);
                let lower = transcript.to_ascii_lowercase();
                for word in expected_words {
                    assert!(
                        lower.contains(word),
                        "Expected intelligible word {word:?} in transcript {transcript:?} for phrase {phrase:?}"
                    );
                }
            }
        }
    }
}
