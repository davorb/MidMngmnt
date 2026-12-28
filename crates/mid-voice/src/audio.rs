use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{debug, warn};

/// Number of vertical bars rendered in the bottom-left voice waveform HUD.
pub const WAVEFORM_BARS: usize = 32;

/// Live microphone recorder capturing mono PCM and resampling cleanly to 16kHz for local STT.
pub struct MicCapture {
    _stream: Option<cpal::Stream>,
    samples_raw: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
    waveform: Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    has_hardware_mic: bool,
    open_error: Option<String>,
}

impl MicCapture {
    pub fn start(waveform: Arc<Mutex<[f32; WAVEFORM_BARS]>>) -> Self {
        let samples_raw = Arc::new(Mutex::new(Vec::<f32>::with_capacity(48_000 * 10)));
        if let Ok(mut wf) = waveform.lock() {
            *wf = [0.0; WAVEFORM_BARS];
        }
        match Self::try_open_stream(Arc::clone(&samples_raw), Arc::clone(&waveform)) {
            Ok((stream, sample_rate)) => {
                debug!(sample_rate, "Opened cpal microphone capture stream");
                Self {
                    _stream: Some(stream),
                    samples_raw,
                    sample_rate,
                    waveform,
                    has_hardware_mic: true,
                    open_error: None,
                }
            }
            Err(e) => {
                let err_msg = format!("{e:#}");
                warn!("No hardware microphone available ({err_msg}); using silent capture fallback");
                Self {
                    _stream: None,
                    samples_raw,
                    sample_rate: 16_000,
                    waveform,
                    has_hardware_mic: false,
                    open_error: Some(err_msg),
                }
            }
        }
    }

    pub fn has_hardware_mic(&self) -> bool {
        self.has_hardware_mic
    }

    pub fn open_error(&self) -> Option<&str> {
        self.open_error.as_deref()
    }

    fn try_open_stream(
        samples_raw: Arc<Mutex<Vec<f32>>>,
        waveform: Arc<Mutex<[f32; WAVEFORM_BARS]>>,
    ) -> Result<(cpal::Stream, u32)> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("No default audio input device"))?;
        let config = device
            .default_input_config()
            .context("Failed to query default input config")?;
        let channels = config.channels() as usize;
        let sample_rate = config.sample_rate();
        let max_samples = (sample_rate as usize).saturating_mul(60);

        let err_fn = |err| warn!("cpal input stream error: {err}");

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[f32], _| {
                        ingest_mono_f32(data, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::F64 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[f64], _| {
                        let converted: Vec<f32> = data.iter().map(|&s| s as f32).collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::I16 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[i16], _| {
                        let converted: Vec<f32> =
                            data.iter().map(|&s| s as f32 / 32768.0).collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::U16 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[u16], _| {
                        let converted: Vec<f32> =
                            data.iter().map(|&s| (s as f32 / 32768.0) - 1.0).collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::I32 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[i32], _| {
                        let converted: Vec<f32> =
                            data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::U32 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[u32], _| {
                        let converted: Vec<f32> = data
                            .iter()
                            .map(|&s| (s as f32 / 2_147_483_648.0) - 1.0)
                            .collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::I8 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[i8], _| {
                        let converted: Vec<f32> = data.iter().map(|&s| s as f32 / 128.0).collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::U8 => {
                let buf = Arc::clone(&samples_raw);
                let wf = Arc::clone(&waveform);
                device.build_input_stream(
                    config.into(),
                    move |data: &[u8], _| {
                        let converted: Vec<f32> =
                            data.iter().map(|&s| (s as f32 / 128.0) - 1.0).collect();
                        ingest_mono_f32(&converted, channels, max_samples, &buf, &wf);
                    },
                    err_fn,
                    None,
                )?
            }
            other => return Err(anyhow!("Unsupported mic sample format: {other:?}")),
        };

        stream.play().context("Failed to start mic stream")?;
        Ok((stream, sample_rate))
    }

    /// Stop recording and return captured 16kHz mono PCM samples.
    pub fn finish(self) -> Vec<f32> {
        drop(self._stream);
        if let Ok(mut wf) = self.waveform.lock() {
            *wf = [0.0; WAVEFORM_BARS];
        }
        let raw = self
            .samples_raw
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        resample_to_16k(&raw, self.sample_rate)
    }
}

fn ingest_mono_f32(
    data: &[f32],
    channels: usize,
    max_samples: usize,
    out: &Arc<Mutex<Vec<f32>>>,
    waveform: &Arc<Mutex<[f32; WAVEFORM_BARS]>>,
) {
    if channels == 0 || data.is_empty() {
        return;
    }
    let frames = data.len() / channels;
    let mut sum_sq = 0.0f32;
    let mut mono_chunk = Vec::with_capacity(frames);

    for f in 0..frames {
        let mut mono = 0.0f32;
        for c in 0..channels {
            mono += data[f * channels + c];
        }
        mono = (mono / channels as f32).clamp(-1.0, 1.0);
        sum_sq += mono * mono;
        mono_chunk.push(mono);
    }

    if let Ok(mut guard) = out.lock() {
        let remaining = max_samples.saturating_sub(guard.len());
        if remaining > 0 {
            let take = mono_chunk.len().min(remaining);
            guard.extend_from_slice(&mono_chunk[..take]);
        }
    }

    let rms = (sum_sq / frames.max(1) as f32).sqrt();
    let visual_level = (rms * 10.0).clamp(0.04, 1.0);
    if let Ok(mut wf) = waveform.lock() {
        wf.rotate_left(1);
        wf[WAVEFORM_BARS - 1] = visual_level;
    }
}

/// Resample mono `f32` PCM from `src_rate` to 16,000 Hz using area-averaged downsampling
/// (prevents aliasing when downsampling from 44.1kHz/48kHz) or linear interpolation when upsampling.
pub fn resample_to_16k(input: &[f32], src_rate: u32) -> Vec<f32> {
    const DST_RATE: u32 = 16_000;
    if input.is_empty() || src_rate == 0 {
        return Vec::new();
    }
    if src_rate == DST_RATE {
        return input.to_vec();
    }
    if src_rate < DST_RATE {
        return resample_linear(input, src_rate, DST_RATE);
    }

    let ratio = src_rate as f64 / DST_RATE as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let start = i as f64 * ratio;
        let end = ((i + 1) as f64 * ratio).min(input.len() as f64);
        let first_idx = start.floor() as usize;
        let last_idx = (end.ceil() as usize).min(input.len());

        let mut acc = 0.0f64;
        let mut weight_sum = 0.0f64;
        for (idx, &val) in input.iter().enumerate().take(last_idx).skip(first_idx) {
            let s0 = (idx as f64).max(start);
            let s1 = ((idx + 1) as f64).min(end);
            let w = (s1 - s0).max(0.0);
            acc += val as f64 * w;
            weight_sum += w;
        }
        let sample = if weight_sum > 0.0 {
            (acc / weight_sum) as f32
        } else {
            0.0
        };
        out.push(sample.clamp(-1.0, 1.0));
    }
    out
}

/// Lightweight `cpal` output mixer supporting ambient fluorescent ballast hum,
/// UI chimes, and local TTS PCM/WAV playback with zero extra dependencies.
pub struct AudioOutput {
    _stream: Option<cpal::Stream>,
    state: Arc<Mutex<MixerState>>,
    sample_rate: u32,
}

struct MixerState {
    hum_enabled: bool,
    hum_phase: f32,
    hum_gain: f32,
    voice_enabled: Arc<AtomicBool>,
    sfx_queue: VecDeque<f32>,
    voice_queue: VecDeque<f32>,
}

impl AudioOutput {
    pub fn open(enable_hum: bool) -> Self {
        Self::open_with_controls(enable_hum, Arc::new(AtomicBool::new(true)))
    }

    pub fn open_with_controls(enable_hum: bool, voice_enabled: Arc<AtomicBool>) -> Self {
        let state = Arc::new(Mutex::new(MixerState {
            hum_enabled: enable_hum,
            hum_phase: 0.0,
            hum_gain: 0.011,
            voice_enabled,
            sfx_queue: VecDeque::new(),
            voice_queue: VecDeque::new(),
        }));

        match Self::try_open(Arc::clone(&state)) {
            Ok((stream, sample_rate)) => {
                debug!(sample_rate, "Opened cpal audio output mixer");
                Self {
                    _stream: Some(stream),
                    state,
                    sample_rate,
                }
            }
            Err(e) => {
                debug!("No hardware audio output available ({e}); running silent");
                Self {
                    _stream: None,
                    state,
                    sample_rate: 44_100,
                }
            }
        }
    }

    fn try_open(state: Arc<Mutex<MixerState>>) -> Result<(cpal::Stream, u32)> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("No default audio output device"))?;
        let config = device
            .default_output_config()
            .context("Failed to query default output config")?;
        let channels = config.channels() as usize;
        let sample_rate = config.sample_rate();
        let err_fn = |err| warn!("cpal output stream error: {err}");

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                let st = Arc::clone(&state);
                device.build_output_stream(
                    config.into(),
                    move |data: &mut [f32], _| fill_output_f32(data, channels, sample_rate, &st),
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::I16 => {
                let st = Arc::clone(&state);
                device.build_output_stream(
                    config.into(),
                    move |data: &mut [i16], _| {
                        let mut tmp = vec![0.0f32; data.len()];
                        fill_output_f32(&mut tmp, channels, sample_rate, &st);
                        for (dst, src) in data.iter_mut().zip(tmp.iter()) {
                            *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            other => return Err(anyhow!("Unsupported output sample format: {other:?}")),
        };
        stream.play().context("Failed to start output stream")?;
        Ok((stream, sample_rate))
    }

    pub fn set_hum_enabled(&self, enabled: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.hum_enabled = enabled;
        }
    }

    pub fn push_sfx(&self, mono_pcm: &[f32], src_rate: u32) {
        let resampled = resample_linear(mono_pcm, src_rate, self.sample_rate);
        if let Ok(mut st) = self.state.lock() {
            st.sfx_queue.extend(resampled);
        }
    }

    pub fn push_voice(&self, mono_pcm: &[f32], src_rate: u32) {
        let resampled = resample_linear(mono_pcm, src_rate, self.sample_rate);
        if let Ok(mut st) = self.state.lock() {
            st.voice_queue.clear();
            if st.voice_enabled.load(Ordering::Acquire) {
                st.voice_queue.extend(resampled);
            }
        }
    }

    pub fn clear_voice(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.voice_queue.clear();
        }
    }
}

fn fill_output_f32(
    data: &mut [f32],
    channels: usize,
    sample_rate: u32,
    state: &Arc<Mutex<MixerState>>,
) {
    let dt = 1.0 / sample_rate.max(1) as f32;
    let Ok(mut st) = state.lock() else {
        data.fill(0.0);
        return;
    };

    for frame in data.chunks_mut(channels.max(1)) {
        let mut sample = 0.0f32;
        if st.hum_enabled {
            st.hum_phase = (st.hum_phase + dt) % 60.0;
            let t = st.hum_phase;
            let mod_amp = 0.92 + 0.08 * (t * 2.3 * std::f32::consts::TAU).sin();
            let hum = 0.55 * (t * 60.0 * std::f32::consts::TAU).sin()
                + 0.35 * (t * 120.0 * std::f32::consts::TAU).sin()
                + 0.10 * (t * 240.0 * std::f32::consts::TAU).sin();
            sample += hum * mod_amp * st.hum_gain;
        }
        if let Some(s) = st.sfx_queue.pop_front() {
            sample += s;
        }
        if st.voice_enabled.load(Ordering::Relaxed) {
            if let Some(v) = st.voice_queue.pop_front() {
                sample += v;
            }
        } else if !st.voice_queue.is_empty() {
            st.voice_queue.clear();
        }
        let clamped = sample.clamp(-0.95, 0.95);
        for ch in frame.iter_mut() {
            *ch = clamped;
        }
    }
}

fn resample_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return input.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).ceil() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let a = input.get(idx).copied().unwrap_or(0.0);
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// Decode a standard PCM16 WAV byte slice into mono `f32` samples and sample rate.
pub fn decode_wav_pcm16(bytes: &[u8]) -> Result<(Vec<f32>, u32)> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(anyhow!("Not a valid RIFF/WAVE file"));
    }
    let mut pos = 12usize;
    let mut channels = 1u16;
    let mut sample_rate = 22_050u32;
    let mut bits_per_sample = 16u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        if pos + size > bytes.len() {
            break;
        }
        if id == b"fmt " && size >= 16 {
            channels = u16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
            sample_rate = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
            bits_per_sample = u16::from_le_bytes(bytes[pos + 14..pos + 16].try_into().unwrap());
        } else if id == b"data" {
            data_slice = Some(&bytes[pos..pos + size]);
            break;
        }
        pos += size + (size & 1);
    }

    let raw = data_slice.ok_or_else(|| anyhow!("WAV missing data chunk"))?;
    if bits_per_sample != 16 {
        return Err(anyhow!("Unsupported WAV bit depth: {bits_per_sample}"));
    }
    let ch = channels.max(1) as usize;
    let frame_bytes = ch * 2;
    let mut out = Vec::with_capacity(raw.len() / frame_bytes);
    for frame in raw.chunks_exact(frame_bytes) {
        let mut sum = 0.0f32;
        for c in 0..ch {
            let s = i16::from_le_bytes([frame[c * 2], frame[c * 2 + 1]]) as f32 / 32768.0;
            sum += s;
        }
        out.push(sum / ch as f32);
    }
    Ok((out, sample_rate))
}

/// Write a standard 16kHz mono 16-bit PCM WAV file for local CLI STT tools (`whisper-cli`).
pub fn write_wav_16k_mono(samples: &[f32], path: &Path) -> Result<()> {
    let mut file = std::fs::File::create(path)
        .with_context(|| format!("Failed to create WAV file {}", path.display()))?;
    let sample_rate: u32 = 16_000;
    let num_channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * num_channels as u32 * (bits_per_sample as u32 / 8);
    let block_align = num_channels * (bits_per_sample / 8);
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;

    file.write_all(b"RIFF")?;
    file.write_all(&riff_size.to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&num_channels.to_le_bytes())?;
    file.write_all(&sample_rate.to_le_bytes())?;
    file.write_all(&byte_rate.to_le_bytes())?;
    file.write_all(&block_align.to_le_bytes())?;
    file.write_all(&bits_per_sample.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())?;

    for &s in samples {
        let clamped = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        file.write_all(&clamped.to_le_bytes())?;
    }
    Ok(())
}

/// Synthesize a short retro corporate intercom / CRT chime as 22.05kHz mono PCM.
pub fn synth_tone_buffer(freqs_ms: &[(f32, u32)], volume: f32) -> Vec<f32> {
    let sr = 22_050.0f32;
    let mut out = Vec::new();
    for &(freq, ms) in freqs_ms {
        let count = ((ms as f32 / 1000.0) * sr) as usize;
        for i in 0..count {
            let t = i as f32 / sr;
            let env = if i < 80 {
                i as f32 / 80.0
            } else if i + 120 > count {
                (count - i) as f32 / 120.0
            } else {
                1.0
            };
            let s = if freq <= 1.0 {
                0.0
            } else {
                let sine = (t * freq * std::f32::consts::TAU).sin();
                let tri = (t * freq * 2.0 * std::f32::consts::TAU).sin() * 0.22;
                (sine + tri) * env * volume
            };
            out.push(s);
        }
    }
    out
}

/// Synthesize deadpan 90s retro formant speech bursts matching the cadence of `text`.
/// Used as a built-in zero-dependency local TTS fallback when Piper/Kokoro/espeak aren't installed.
pub fn synth_retro_intercom_speech(text: &str) -> Vec<f32> {
    let sr = 22_050.0f32;
    let mut out = Vec::new();
    let words: Vec<&str> = text.split_whitespace().take(18).collect();
    for (w_idx, word) in words.iter().enumerate() {
        let syllables = word.len().clamp(2, 7);
        for s_idx in 0..syllables {
            let b = word.as_bytes()[s_idx % word.len()] as f32;
            let f0 = 118.0 + ((b + (w_idx as f32) * 7.0) % 28.0);
            let f1 = 420.0 + (b % 5.0) * 95.0;
            let dur_samples = (sr * 0.068) as usize;
            for i in 0..dur_samples {
                let t = i as f32 / sr;
                let env = (std::f32::consts::PI * (i as f32 / dur_samples as f32)).sin();
                let carrier = (t * f0 * std::f32::consts::TAU).sin()
                    + 0.45 * (t * f0 * 2.0 * std::f32::consts::TAU).sin()
                    + 0.25 * (t * f1 * std::f32::consts::TAU).sin();
                out.push(carrier * env * 0.12);
            }
            out.resize(out.len() + (sr * 0.015) as usize, 0.0);
        }
        out.resize(out.len() + (sr * 0.055) as usize, 0.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_write_and_decode_roundtrip() {
        let p = std::env::temp_dir().join("midmngmnt-test-wav.wav");
        let samples = vec![0.0f32, 0.5, -0.5, 0.25];
        write_wav_16k_mono(&samples, &p).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let (decoded, sr) = decode_wav_pcm16(&bytes).unwrap();
        assert_eq!(sr, 16_000);
        assert_eq!(decoded.len(), samples.len());
        assert!((decoded[1] - 0.5).abs() < 0.002);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn resamples_48k_and_44k1_and_8k_to_16k() {
        let src_48k = vec![0.25f32; 48_000];
        let dst = resample_to_16k(&src_48k, 48_000);
        assert_eq!(dst.len(), 16_000);
        assert!((dst[100] - 0.25).abs() < 1e-4);

        let src_44k = vec![-0.4f32; 44_100];
        let dst_44k = resample_to_16k(&src_44k, 44_100);
        assert_eq!(dst_44k.len(), 16_000);
        assert!((dst_44k[100] + 0.4).abs() < 1e-4);

        let src_8k = vec![0.6f32; 8_000];
        let dst_8k = resample_to_16k(&src_8k, 8_000);
        assert_eq!(dst_8k.len(), 16_000);
        assert!((dst_8k[100] - 0.6).abs() < 1e-4);
    }
}
