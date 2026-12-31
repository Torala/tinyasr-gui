use anyhow::{Context, Result, anyhow};
use cpal::SampleFormat;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicDeviceInfo {
    pub id: String,
    pub label: String,
    pub is_default: bool,
}

fn dev_name(dev: &cpal::Device) -> String {
    let s = dev.to_string();
    if s.trim().is_empty() {
        dev.description()
            .map(|d| d.to_string())
            .unwrap_or_else(|_| "Audio Input".to_string())
    } else {
        s
    }
}

pub fn list_microphones() -> Vec<MicDeviceInfo> {
    let host = cpal::default_host();
    let default_name = host.default_input_device().map(|d| dev_name(&d));
    let mut list = Vec::new();

    if let Ok(devices) = host.input_devices() {
        for dev in devices {
            if dev.default_input_config().is_err() {
                continue;
            }
            let name = dev_name(&dev);
            // Skip noisy ALSA null/oss pseudo-devices when real devices exist
            if matches!(
                name.as_str(),
                "null" | "lavrate" | "samplerate" | "speexrate" | "upmix" | "vdownmix"
            ) {
                continue;
            }
            let is_default = default_name.as_deref() == Some(name.as_str());
            let label = if is_default {
                format!("{name} (系统默认)")
            } else {
                name.clone()
            };
            if !list.iter().any(|d: &MicDeviceInfo| d.id == name) {
                list.push(MicDeviceInfo {
                    id: name,
                    label,
                    is_default,
                });
            }
        }
    }

    // Sort so default input appears near the top
    list.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.label.cmp(&b.label))
    });
    list
}

/// Stateful streaming resampler converting arbitrary input sample rate to 16 kHz mono `f32`,
/// emitting 640-sample (40 ms) chunks matching `tinyasr`'s frame size.
pub struct Resampler16k {
    step: f64,
    phase: f64,
    prev_raw: f32,
    prev_filt: f32,
    out_buf: Vec<f32>,
}

impl Resampler16k {
    pub const FRAME_SAMPLES: usize = 640; // 40 ms @ 16 kHz

    pub fn new(input_sample_rate: u32) -> Self {
        let rate = input_sample_rate.max(8_000) as f64;
        Self {
            step: rate / (tinyasr::SAMPLE_RATE as f64),
            phase: 0.0,
            prev_raw: 0.0,
            prev_filt: 0.0,
            out_buf: Vec::with_capacity(Self::FRAME_SAMPLES * 2),
        }
    }

    pub fn push_mono(&mut self, mono: &[f32], mut on_frame: impl FnMut(Vec<f32>)) {
        if mono.is_empty() {
            return;
        }
        if (self.step - 1.0).abs() < 1e-6 {
            self.out_buf.extend_from_slice(mono);
        } else {
            let n = mono.len();
            let mut filt = vec![0.0f32; n];
            let lowpass = self.step >= 1.8;
            for j in 0..n {
                if lowpass {
                    let a = if j > 0 { mono[j - 1] } else { self.prev_raw };
                    let b = mono[j];
                    let c = if j + 1 < n { mono[j + 1] } else { mono[j] };
                    filt[j] = (a + b + c) / 3.0;
                } else {
                    filt[j] = mono[j];
                }
            }

            let mut t = self.phase;
            while t < (n as f64 - 1.0) {
                let k = t.floor() as isize;
                let frac = (t - k as f64) as f32;
                let a = if k < 0 {
                    self.prev_filt
                } else {
                    filt[k as usize]
                };
                let b = filt[(k + 1) as usize];
                self.out_buf.push(a + (b - a) * frac);
                t += self.step;
            }
            self.phase = t - n as f64;
            self.prev_raw = mono[n - 1];
            self.prev_filt = filt[n - 1];
        }

        while self.out_buf.len() >= Self::FRAME_SAMPLES {
            let chunk: Vec<f32> = self.out_buf.drain(..Self::FRAME_SAMPLES).collect();
            on_frame(chunk);
        }
    }

    pub fn flush(&mut self) -> Option<Vec<f32>> {
        if self.out_buf.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.out_buf))
        }
    }
}

/// Dynamic live parameters shared lock-free with the real-time audio callback.
pub struct LiveAudioParams {
    gain_bits: AtomicU32,
    gate_linear_bits: AtomicU32,
    level_rms_bits: AtomicU32,
}

impl LiveAudioParams {
    pub fn new(gain: f32, noise_gate_db: f32) -> Arc<Self> {
        let gate_lin = db_to_linear(noise_gate_db);
        Arc::new(Self {
            gain_bits: AtomicU32::new(gain.to_bits()),
            gate_linear_bits: AtomicU32::new(gate_lin.to_bits()),
            level_rms_bits: AtomicU32::new(0.0f32.to_bits()),
        })
    }

    pub fn set_gain_and_gate(&self, gain: f32, noise_gate_db: f32) {
        self.gain_bits
            .store(gain.clamp(0.1, 6.0).to_bits(), Ordering::Relaxed);
        self.gate_linear_bits
            .store(db_to_linear(noise_gate_db).to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    pub fn gate_linear(&self) -> f32 {
        f32::from_bits(self.gate_linear_bits.load(Ordering::Relaxed))
    }

    pub fn current_rms(&self) -> f32 {
        f32::from_bits(self.level_rms_bits.load(Ordering::Relaxed))
    }
}

fn db_to_linear(db: f32) -> f32 {
    if db <= -79.5 {
        0.0
    } else {
        10.0f32.powf(db / 20.0)
    }
}

pub struct ActiveMicCapture {
    pub _stream: cpal::Stream,
    pub device_name: String,
    pub sample_rate: u32,
}

fn require_microphone(mic: Option<cpal::Device>) -> Result<cpal::Device> {
    mic.context("未找到可用麦克风。请在「音频输入」中重新选择，或改用文件识别、系统音频。")
}

pub fn start_capture(
    system: bool,
    selected_mic: Option<&str>,
    params: Arc<LiveAudioParams>,
    frame_tx: Option<Sender<Vec<f32>>>,
) -> Result<ActiveMicCapture> {
    let host = cpal::default_host();
    let device = if system {
        host.default_output_device()
            .context("未找到默认播放设备，请连接音箱或耳机。")?
    } else {
        let mic = match selected_mic.filter(|s| !s.is_empty()) {
            Some(wanted) => host.input_devices()?.find(|d| dev_name(d) == wanted),
            None => host.default_input_device(),
        };
        require_microphone(mic)?
    };

    let device_name = dev_name(&device);
    let supported_cfg = if system {
        device.default_output_config()
    } else {
        device.default_input_config()
    }
    .with_context(|| format!("无法读取音频设备配置 {device_name}"))?;

    let sample_format = supported_cfg.sample_format();
    let config: cpal::StreamConfig = supported_cfg.into();
    let sample_rate = config.sample_rate;
    let channels = config.channels.max(1);

    let mut resampler = Resampler16k::new(sample_rate);
    let mut mono_scratch = Vec::with_capacity(2048);

    let err_fn = move |err| {
        eprintln!("[tinyasr-gui] Microphone stream warning: {err}");
    };

    let mut process_f32 = move |interleaved: &[f32]| {
        let ch = channels as usize;
        let gain = params.gain();
        let gate = params.gate_linear();

        mono_scratch.clear();
        let mut sum_sq = 0.0f32;
        for frame in interleaved.chunks(ch) {
            let avg = frame.iter().copied().sum::<f32>() / (frame.len() as f32);
            let amplified = (avg * gain).clamp(-1.0, 1.0);
            sum_sq += amplified * amplified;
            mono_scratch.push(amplified);
        }

        let rms = if mono_scratch.is_empty() {
            0.0
        } else {
            (sum_sq / mono_scratch.len() as f32).sqrt()
        };
        // Smooth attack/release envelope for UI meter
        let prev = params.current_rms();
        let smoothed = if rms > prev {
            prev * 0.35 + rms * 0.65
        } else {
            prev * 0.78 + rms * 0.22
        };
        params
            .level_rms_bits
            .store(smoothed.to_bits(), Ordering::Relaxed);

        if gate > 0.0 && rms < gate {
            // Soft noise gate attenuation rather than hard digital zeros to preserve natural VAD floor
            let scale = (rms / gate).clamp(0.05, 1.0);
            for s in &mut mono_scratch {
                *s *= scale;
            }
        }

        if let Some(tx) = &frame_tx {
            resampler.push_mono(&mono_scratch, |chunk| {
                let _ = tx.send(chunk);
            });
        }
    };

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _: &_| process_f32(data),
            err_fn,
            None,
        )?,
        SampleFormat::I16 => {
            let mut conv = Vec::with_capacity(4096);
            device.build_input_stream(
                config,
                move |data: &[i16], _: &_| {
                    conv.clear();
                    conv.extend(data.iter().map(|&s| s as f32 / 32768.0));
                    process_f32(&conv);
                },
                err_fn,
                None,
            )?
        }
        SampleFormat::U16 => {
            let mut conv = Vec::with_capacity(4096);
            device.build_input_stream(
                config,
                move |data: &[u16], _: &_| {
                    conv.clear();
                    conv.extend(data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0));
                    process_f32(&conv);
                },
                err_fn,
                None,
            )?
        }
        SampleFormat::I32 => {
            let mut conv = Vec::with_capacity(4096);
            device.build_input_stream(
                config,
                move |data: &[i32], _: &_| {
                    conv.clear();
                    conv.extend(data.iter().map(|&s| (s as f64 / 2147483648.0) as f32));
                    process_f32(&conv);
                },
                err_fn,
                None,
            )?
        }
        other => {
            return Err(anyhow!("不支持的音频采样格式: {other:?}"));
        }
    };

    stream
        .play()
        .with_context(|| format!("启动采集失败 {device_name}"))?;

    Ok(ActiveMicCapture {
        _stream: stream,
        device_name,
        sample_rate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_default_input_returns_actionable_error() {
        assert!(
            require_microphone(None)
                .err()
                .unwrap()
                .to_string()
                .contains("文件识别")
        );
    }

    #[test]
    fn resampler_48k_to_16k_produces_exact_frame_rate() {
        let mut r = Resampler16k::new(48_000);
        let mut total_out = 0usize;
        // 1 second of 48 kHz audio in 10 ms callbacks (480 samples)
        for _ in 0..100 {
            let input = vec![0.25f32; 480];
            r.push_mono(&input, |frame| {
                assert_eq!(frame.len(), 640);
                total_out += frame.len();
            });
        }
        if let Some(rem) = r.flush() {
            total_out += rem.len();
        }
        // Should be within 1 sample of 16,000
        assert!((total_out as isize - 16_000).abs() <= 2, "got {total_out}");
    }

    #[test]
    fn resampler_16k_passthrough_and_44100_to_16k_preserve_frames() {
        let mut r16 = Resampler16k::new(16_000);
        let mut frames = Vec::new();
        r16.push_mono(&vec![0.5f32; 1280], |f| frames.push(f));
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), 640);
        assert!((frames[0][0] - 0.5).abs() < 1e-6);
        assert!(r16.flush().is_none());

        let mut r44 = Resampler16k::new(44_100);
        let mut out_44 = 0usize;
        for _ in 0..100 {
            r44.push_mono(&vec![0.1f32; 441], |f| {
                assert_eq!(f.len(), 640);
                out_44 += f.len();
            });
        }
        if let Some(rem) = r44.flush() {
            out_44 += rem.len();
        }
        assert!((out_44 as isize - 16_000).abs() <= 3, "got {out_44}");
    }

    #[test]
    fn live_audio_params_clamps_gain_and_converts_noise_gate_db() {
        let p = LiveAudioParams::new(1.0, -80.0);
        assert_eq!(p.gain(), 1.0);
        assert_eq!(p.gate_linear(), 0.0);

        p.set_gain_and_gate(10.0, -40.0);
        assert_eq!(p.gain(), 6.0);
        assert!((p.gate_linear() - 0.01).abs() < 1e-5);

        p.set_gain_and_gate(0.01, -90.0);
        assert_eq!(p.gain(), 0.1);
        assert_eq!(p.gate_linear(), 0.0);
    }
}
