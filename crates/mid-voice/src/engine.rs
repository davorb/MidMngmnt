use crate::audio::{AudioOutput, MicCapture, WAVEFORM_BARS, synth_tone_buffer};
use crate::helper::{AutoTextHelper, LocalTextHelper};
use crate::stt::{AutoLocalStt, LocalStt};
use crate::tts::{AutoLocalTts, LocalTts};
use crossbeam_channel::{Receiver, Sender, unbounded};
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
    },
    Summarize {
        agent_id: String,
        agent_name: String,
        raw_logs: String,
    },
    PlayChime(ChimeKind),
    SetHum(bool),
}

/// Non-blocking coordinator for local microphone capture, Whisper STT,
/// local Piper/Kokoro/Retro TTS, local Ollama/rule text helper, and ambient office hum.
pub struct VoiceEngine {
    cmd_tx: Sender<VoiceCmd>,
    ev_rx: Receiver<VoiceEvent>,
    state: Arc<Mutex<VoiceState>>,
    waveform: Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    active_mic: Option<MicCapture>,
    stt_backend: String,
    has_real_stt: bool,
    tts_backend: String,
    helper_backend: String,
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

        let w_state = Arc::clone(&state);
        let w_wave = Arc::clone(&waveform);
        thread::Builder::new()
            .name("mid-voice-worker".into())
            .spawn(move || {
                run_voice_worker(
                    cmd_rx,
                    ev_tx,
                    w_state,
                    w_wave,
                    stt,
                    tts,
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
            active_mic: None,
            stt_backend,
            has_real_stt,
            tts_backend,
            helper_backend,
            hum_enabled: enable_audio_output,
        }
    }

    pub fn stt_backend(&self) -> &str {
        &self.stt_backend
    }

    pub fn tts_backend(&self) -> &str {
        &self.tts_backend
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

    /// Begin push-to-talk microphone capture (`[V]`).
    pub fn start_listening(&mut self) -> Result<(), String> {
        if self.active_mic.is_some() {
            return Ok(());
        }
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

    /// Speak an agent response or corporate announcement through local TTS.
    pub fn speak(&self, text: impl Into<String>) {
        let _ = self.cmd_tx.send(VoiceCmd::Speak { text: text.into() });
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
    stt: Arc<AutoLocalStt>,
    tts: Arc<AutoLocalTts>,
    helper: Arc<AutoTextHelper>,
    enable_audio_output: bool,
) {
    let audio_out = if enable_audio_output {
        Some(AudioOutput::open(true))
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
            VoiceCmd::Speak { text } => {
                *state.lock().unwrap() = VoiceState::Speaking;
                let cleaned = helper.clean_for_tts(&text);
                if let Err(e) = tts.speak(&cleaned, audio_out.as_ref(), &waveform) {
                    debug!("TTS speak warning: {e}");
                }
                *state.lock().unwrap() = VoiceState::Ready;
                let _ = ev_tx.send(VoiceEvent::SpeechFinished);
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
