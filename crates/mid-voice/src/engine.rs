use crate::audio::{AudioOutput, MicCapture, WAVEFORM_BARS, synth_tone_buffer};
use crate::helper::{AutoTextHelper, LocalTextHelper};
use crate::stt::{AutoLocalStt, LocalStt};
use crate::tts::{AutoLocalTts, LocalTts};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tracing::{debug, info};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceState {
    Ready,
    Listening,
    Transcribing,
    Speaking,
}

impl VoiceState {
    pub fn hud_label(self) -> &'static str {
        match self {
            VoiceState::Ready => "READY [V]",
            VoiceState::Listening => "LISTENING... [V]",
            VoiceState::Transcribing => "TRANSCRIBING...",
            VoiceState::Speaking => "SPEAKING...",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ChimeKind {
    Select,
    HurryUp,
    VoiceStart,
    VoiceStop,
    Alert,
}

#[derive(Debug, Clone)]
pub enum VoiceEvent {
    Transcribed {
        target_agent_id: Option<String>,
        text: String,
    },
    SummaryReady {
        agent_id: String,
        summary: String,
    },
    SpeechFinished,
    Error(String),
}

enum VoiceCmd {
    Transcribe {
        target_agent_id: Option<String>,
        samples_16k: Vec<f32>,
    },
    Speak {
        text: String,
        generation: u64,
    },
    CancelSpeech,
    Summarize {
        agent_id: String,
        agent_name: String,
        raw_logs: String,
    },
    PlayChime(ChimeKind),
    SetHum(bool),
}

#[derive(Default)]
struct SpeechQueueState {
    active: bool,
    pending_ambient: Option<String>,
}

/// Non-blocking coordinator for local microphone capture, Whisper STT,
/// local KittenTTS/Piper/Kokoro TTS, local Ollama/rule text helper, and ambient office hum.
pub struct VoiceEngine {
    cmd_tx: Sender<VoiceCmd>,
    ev_rx: Receiver<VoiceEvent>,
    state: Arc<Mutex<VoiceState>>,
    waveform: Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    tts_enabled: Arc<AtomicBool>,
    speech_gen: Arc<AtomicU64>,
    speech_queue: Arc<Mutex<SpeechQueueState>>,
    last_spoken: Arc<Mutex<Option<String>>>,
    spoken_count: Arc<AtomicU64>,
    active_mic: Option<MicCapture>,
    stt_backend: String,
    has_real_stt: bool,
    tts: Arc<AutoLocalTts>,
    helper_backend: String,
    enable_audio_output: bool,
    tts_warmup_started: bool,
    hum_enabled: bool,
}

impl VoiceEngine {
    pub fn start(enable_audio_output: bool) -> Self {
        let stt = Arc::new(AutoLocalStt::discover());
        let tts = Arc::new(AutoLocalTts::discover());
        let helper = Arc::new(AutoTextHelper::discover());

        let stt_backend = stt.backend_name().to_string();
        let has_real_stt = stt.has_real_backend();
        let tts_backend = tts.backend_name().to_string();
        let helper_backend = helper.backend_name().to_string();

        info!(
            stt = %stt_backend,
            tts = %tts_backend,
            helper = %helper_backend,
            "MidMngmnt local voice & UI helper subsystem online"
        );

        let (cmd_tx, cmd_rx) = unbounded::<VoiceCmd>();
        let (ev_tx, ev_rx) = unbounded::<VoiceEvent>();
        let state = Arc::new(Mutex::new(VoiceState::Ready));
        let waveform = Arc::new(Mutex::new([0.0f32; WAVEFORM_BARS]));
        // TTS starts off/muted by default; users can opt in via `[X]` or the HUD toggle.
        let tts_enabled = Arc::new(AtomicBool::new(false));
        let speech_gen = Arc::new(AtomicU64::new(0));
        let speech_queue = Arc::new(Mutex::new(SpeechQueueState::default()));
        let last_spoken = Arc::new(Mutex::new(None));
        let spoken_count = Arc::new(AtomicU64::new(0));

        let w_state = Arc::clone(&state);
        let w_wave = Arc::clone(&waveform);
        let w_tts_enabled = Arc::clone(&tts_enabled);
        let w_speech_gen = Arc::clone(&speech_gen);
        let w_speech_queue = Arc::clone(&speech_queue);
        let w_tts = Arc::clone(&tts);
        thread::Builder::new()
            .name("mid-voice-worker".into())
            .spawn(move || {
                run_voice_worker(
                    cmd_rx,
                    ev_tx,
                    w_state,
                    w_wave,
                    w_tts_enabled,
                    w_speech_gen,
                    w_speech_queue,
                    stt,
                    w_tts,
                    helper,
                    enable_audio_output,
                )
            })
            .ok();

        Self {
            cmd_tx,
            ev_rx,
            state,
            waveform,
            tts_enabled,
            speech_gen,
            speech_queue,
            last_spoken,
            spoken_count,
            active_mic: None,
            stt_backend,
            has_real_stt,
            tts,
            helper_backend,
            enable_audio_output,
            tts_warmup_started: false,
            hum_enabled: enable_audio_output,
        }
    }

    pub fn stt_backend(&self) -> &str {
        &self.stt_backend
    }

    pub fn tts_backend(&self) -> &str {
        self.tts.backend_name()
    }

    pub fn helper_backend(&self) -> &str {
        &self.helper_backend
    }

    pub fn state(&self) -> VoiceState {
        *self.state.lock().unwrap()
    }

    pub fn hum_enabled(&self) -> bool {
        self.hum_enabled
    }

    pub fn set_hum_enabled(&mut self, enabled: bool) {
        self.hum_enabled = enabled;
        let _ = self.cmd_tx.send(VoiceCmd::SetHum(enabled));
    }

    pub fn tts_enabled(&self) -> bool {
        self.tts_enabled.load(Ordering::Acquire)
    }

    /// Enable or mute local TTS playback. Muting cancels any active or pending speech immediately.
    /// Enabling TTS for the first time in an audio-enabled session warms up the built-in neural
    /// voice asynchronously so startup stays silent and lightweight while TTS is off by default.
    pub fn set_tts_enabled(&mut self, enabled: bool) {
        self.tts_enabled.store(enabled, Ordering::Release);
        if enabled {
            if self.enable_audio_output
                && !self.tts_warmup_started
                && self.tts.uses_builtin_neural()
            {
                self.tts_warmup_started = true;
                let warmup_tts = Arc::clone(&self.tts);
                let _ = thread::Builder::new()
                    .name("mid-tts-warmup".into())
                    .spawn(move || warmup_tts.prepare());
            }
        } else {
            self.cancel_speech();
        }
    }

    /// Immediately stop any in-progress TTS playback and discard queued ambient bubble speech.
    pub fn cancel_speech(&self) {
        {
            let mut q = self.speech_queue.lock().unwrap();
            q.pending_ambient = None;
            q.active = false;
            self.speech_gen.fetch_add(1, Ordering::AcqRel);
        }
        let _ = self.cmd_tx.send(VoiceCmd::CancelSpeech);
    }

    pub fn last_spoken_text(&self) -> Option<String> {
        self.last_spoken.lock().unwrap().clone()
    }

    pub fn spoken_count(&self) -> u64 {
        self.spoken_count.load(Ordering::Acquire)
    }

    /// Begin push-to-talk microphone capture (`[V]`).
    pub fn start_listening(&mut self) -> Result<(), String> {
        if self.active_mic.is_some() {
            return Ok(());
        }
        // Stop any active TTS before opening the microphone to avoid speaker-to-mic echo.
        self.cancel_speech();
        let mic = MicCapture::start(Arc::clone(&self.waveform));
        if !mic.has_hardware_mic() && self.has_real_stt {
            let reason = mic
                .open_error()
                .unwrap_or("No hardware microphone available")
                .to_string();
            return Err(reason);
        }
        let _ = self.cmd_tx.send(VoiceCmd::PlayChime(ChimeKind::VoiceStart));
        *self.state.lock().unwrap() = VoiceState::Listening;
        self.active_mic = Some(mic);
        Ok(())
    }

    /// Stop recording and asynchronously transcribe locally via Whisper STT.
    pub fn stop_listening_and_transcribe(&mut self, target_agent_id: Option<String>) {
        let Some(mic) = self.active_mic.take() else {
            return;
        };
        let _ = self.cmd_tx.send(VoiceCmd::PlayChime(ChimeKind::VoiceStop));
        *self.state.lock().unwrap() = VoiceState::Transcribing;
        let samples = mic.finish();
        let _ = self.cmd_tx.send(VoiceCmd::Transcribe {
            target_agent_id,
            samples_16k: samples,
        });
    }

    pub fn is_listening(&self) -> bool {
        self.active_mic.is_some()
    }

    /// Speak a priority agent response or announcement through local TTS, interrupting any
    /// lower-priority ambient chat bubble speech. Returns `false` if TTS is muted or text is empty.
    pub fn speak(&self, text: impl Into<String>) -> bool {
        if !self.tts_enabled() {
            return false;
        }
        let text = text.into();
        if text.trim().is_empty() {
            return false;
        }
        *self.last_spoken.lock().unwrap() = Some(text.clone());
        self.spoken_count.fetch_add(1, Ordering::AcqRel);
        let generation = {
            let mut q = self.speech_queue.lock().unwrap();
            q.pending_ambient = None;
            q.active = true;
            self.speech_gen.fetch_add(1, Ordering::AcqRel) + 1
        };
        let _ = self.cmd_tx.send(VoiceCmd::Speak { text, generation });
        true
    }

    /// Speak an ambient chat bubble (e.g. random deadpan office chatter) through local TTS.
    /// Does not interrupt active speech; at most one latest ambient line is buffered so
    /// multiple concurrent bubbles never pile up a stale audio backlog.
    pub fn speak_bubble(&self, text: impl Into<String>) -> bool {
        if !self.tts_enabled() {
            return false;
        }
        let text = text.into();
        if text.trim().is_empty() {
            return false;
        }
        *self.last_spoken.lock().unwrap() = Some(text.clone());
        self.spoken_count.fetch_add(1, Ordering::AcqRel);
        let maybe_generation = {
            let mut q = self.speech_queue.lock().unwrap();
            if q.active {
                q.pending_ambient = Some(text.clone());
                None
            } else {
                q.active = true;
                Some(self.speech_gen.load(Ordering::Acquire))
            }
        };
        if let Some(generation) = maybe_generation {
            let _ = self.cmd_tx.send(VoiceCmd::Speak { text, generation });
        }
        true
    }

    /// Request a local corporate-speak executive summary of raw terminal logs.
    pub fn summarize_logs(
        &self,
        agent_id: impl Into<String>,
        agent_name: impl Into<String>,
        raw_logs: impl Into<String>,
    ) {
        let _ = self.cmd_tx.send(VoiceCmd::Summarize {
            agent_id: agent_id.into(),
            agent_name: agent_name.into(),
            raw_logs: raw_logs.into(),
        });
    }

    pub fn play_chime(&self, kind: ChimeKind) {
        let _ = self.cmd_tx.send(VoiceCmd::PlayChime(kind));
    }

    pub fn poll_events(&self) -> Vec<VoiceEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.ev_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Return 32 normalized [0..1] waveform amplitudes for the bottom-left HUD.
    pub fn waveform_bars(&self, time_secs: f32) -> [f32; WAVEFORM_BARS] {
        let state = self.state();
        let mut bars = *self.waveform.lock().unwrap();
        match state {
            VoiceState::Ready => {
                for (i, b) in bars.iter_mut().enumerate() {
                    let x = i as f32 / WAVEFORM_BARS as f32;
                    let env = (-((x - 0.35) * 3.8).powi(2)).exp() * 0.55 + 0.14;
                    let osc = ((time_secs * 2.4 + i as f32 * 0.85).sin() * 0.5 + 0.5)
                        * ((time_secs * 5.1 + i as f32 * 1.9).cos().abs());
                    *b = (env * (0.18 + 0.72 * osc)).clamp(0.05, 0.85);
                }
            }
            VoiceState::Listening => {
                let has_hw_mic = self
                    .active_mic
                    .as_ref()
                    .is_some_and(MicCapture::has_hardware_mic);
                if has_hw_mic {
                    for b in bars.iter_mut() {
                        *b = (*b).max(0.04);
                    }
                } else {
                    for (i, b) in bars.iter_mut().enumerate() {
                        *b = 0.22 + 0.55 * ((time_secs * 8.0 + i as f32 * 0.55).sin().abs());
                    }
                }
            }
            VoiceState::Transcribing => {
                for (i, b) in bars.iter_mut().enumerate() {
                    let wave = ((time_secs * 10.0 - i as f32 * 0.35).sin() * 0.5 + 0.5).powi(2);
                    *b = 0.10 + 0.65 * wave;
                }
            }
            VoiceState::Speaking => {}
        }
        bars
    }
}

#[allow(clippy::too_many_arguments)]
fn run_voice_worker(
    cmd_rx: Receiver<VoiceCmd>,
    ev_tx: Sender<VoiceEvent>,
    state: Arc<Mutex<VoiceState>>,
    waveform: Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    tts_enabled: Arc<AtomicBool>,
    speech_gen: Arc<AtomicU64>,
    speech_queue: Arc<Mutex<SpeechQueueState>>,
    stt: Arc<AutoLocalStt>,
    tts: Arc<AutoLocalTts>,
    helper: Arc<AutoTextHelper>,
    enable_audio_output: bool,
) {
    let audio_out = if enable_audio_output {
        Some(AudioOutput::open_with_controls(
            true,
            Arc::clone(&tts_enabled),
        ))
    } else {
        None
    };

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            VoiceCmd::Transcribe {
                target_agent_id,
                samples_16k,
            } => {
                *state.lock().unwrap() = VoiceState::Transcribing;
                let secs = samples_16k.len() as f32 / 16_000.0;
                info!(
                    backend = stt.backend_name(),
                    samples = samples_16k.len(),
                    duration_secs = format_args!("{secs:.2}"),
                    "Running local voice transcription"
                );
                match stt.transcribe(&samples_16k) {
                    Ok(text) => {
                        info!(transcript = %text, "Local voice transcription complete");
                        let _ = ev_tx.send(VoiceEvent::Transcribed {
                            target_agent_id,
                            text,
                        });
                    }
                    Err(e) => {
                        info!(error = %e, "Local voice transcription returned no directive");
                        let _ = ev_tx.send(VoiceEvent::Error(format!("Local STT: {e}")));
                    }
                }
                *state.lock().unwrap() = VoiceState::Ready;
            }
            VoiceCmd::Speak { text, generation } => {
                let mut current = Some(text);
                while let Some(line) = current {
                    if !tts_enabled.load(Ordering::Acquire)
                        || speech_gen.load(Ordering::Acquire) != generation
                    {
                        break;
                    }
                    *state.lock().unwrap() = VoiceState::Speaking;
                    let cleaned = helper.clean_for_tts(&line);
                    let should_continue = || {
                        tts_enabled.load(Ordering::Acquire)
                            && speech_gen.load(Ordering::Acquire) == generation
                    };
                    if let Err(e) = tts.speak_cancellable(
                        &cleaned,
                        audio_out.as_ref(),
                        &waveform,
                        &should_continue,
                    ) {
                        debug!("TTS speak warning: {e}");
                    }

                    let mut q = speech_queue.lock().unwrap();
                    if !tts_enabled.load(Ordering::Acquire)
                        || speech_gen.load(Ordering::Acquire) != generation
                    {
                        break;
                    }
                    if let Some(next_line) = q.pending_ambient.take() {
                        current = Some(next_line);
                    } else {
                        q.active = false;
                        current = None;
                    }
                }
                if speech_gen.load(Ordering::Acquire) == generation {
                    if let Ok(mut st) = state.lock()
                        && *st == VoiceState::Speaking
                    {
                        *st = VoiceState::Ready;
                    }
                    let _ = ev_tx.send(VoiceEvent::SpeechFinished);
                }
            }
            VoiceCmd::CancelSpeech => {
                if let Some(out) = &audio_out {
                    out.clear_voice();
                }
                if let Ok(mut wf) = waveform.lock() {
                    *wf = [0.0; WAVEFORM_BARS];
                }
                if let Ok(mut st) = state.lock()
                    && *st == VoiceState::Speaking
                {
                    *st = VoiceState::Ready;
                }
            }
            VoiceCmd::Summarize {
                agent_id,
                agent_name,
                raw_logs,
            } => {
                let summary = helper.summarize_terminal_logs(&agent_name, &raw_logs);
                let _ = ev_tx.send(VoiceEvent::SummaryReady { agent_id, summary });
            }
            VoiceCmd::PlayChime(kind) => {
                if let Some(out) = &audio_out {
                    let pattern: &[(f32, u32)] = match kind {
                        ChimeKind::Select => &[(520.0, 35)],
                        ChimeKind::HurryUp => &[(440.0, 55), (0.0, 20), (660.0, 75)],
                        ChimeKind::VoiceStart => &[(580.0, 40), (780.0, 50)],
                        ChimeKind::VoiceStop => &[(680.0, 40), (460.0, 55)],
                        ChimeKind::Alert => &[(310.0, 90), (0.0, 35), (275.0, 110)],
                    };
                    let pcm = synth_tone_buffer(pattern, 0.06);
                    out.push_sfx(&pcm, 22_050);
                }
            }
            VoiceCmd::SetHum(enabled) => {
                if let Some(out) = &audio_out {
                    out.set_hum_enabled(enabled);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn tts_defaults_off_even_when_audio_output_is_enabled() {
        let mut engine = VoiceEngine::start(true);
        assert!(
            !engine.tts_enabled(),
            "TTS must default to off even when audio output is enabled"
        );
        assert!(
            engine.hum_enabled(),
            "ambient hum should remain enabled when audio output is enabled"
        );
        assert!(!engine.tts_warmup_started);
        assert!(!engine.speak("Quarterly synergy update."));
        assert!(!engine.speak_bubble("Checking the break room carafe."));
        assert_eq!(engine.spoken_count(), 0);
        engine.set_hum_enabled(false);
    }

    #[test]
    fn tts_mute_blocks_speech_and_unmute_allows_bubbles() {
        let mut engine = VoiceEngine::start(false);
        assert!(!engine.tts_enabled());
        assert!(!engine.speak_bubble("Heading to the break room for lukewarm coffee."));
        assert_eq!(engine.spoken_count(), 0);
        assert_eq!(engine.last_spoken_text(), None);

        engine.set_tts_enabled(true);
        assert!(engine.tts_enabled());
        assert!(engine.speak_bubble("Pouring Compliance Roast."));
        assert_eq!(engine.spoken_count(), 1);
        assert_eq!(
            engine.last_spoken_text().as_deref(),
            Some("Pouring Compliance Roast.")
        );

        // Wait briefly for the worker to drain the silent headless speech command.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut finished = false;
        while Instant::now() < deadline {
            if engine
                .poll_events()
                .iter()
                .any(|ev| matches!(ev, VoiceEvent::SpeechFinished))
            {
                finished = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(finished, "expected SpeechFinished event after speak_bubble");

        // Muting again prevents further speech and rejects empty lines too.
        engine.set_tts_enabled(false);
        assert!(!engine.tts_enabled());
        assert!(!engine.speak("Acknowledged."));
        assert!(!engine.speak_bubble("Back at desk."));
        assert_eq!(engine.spoken_count(), 1);

        // Unmuting rejects blank text.
        engine.set_tts_enabled(true);
        assert!(!engine.speak_bubble("   "));
        assert_eq!(engine.spoken_count(), 1);
    }
}
