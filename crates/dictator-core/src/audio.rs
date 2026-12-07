use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use windows::Win32::Media::Audio::{
    eCapture, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, DEVICE_STATE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

use crate::asr::AsrCommand;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;
pub const HOP_SAMPLES: usize = 256; // 16 ms = 62.5 Hz at 16 kHz
pub const FFT_SIZE: usize = 512;
pub const CHUNK_SAMPLES: usize = 640; // 40 ms at 16 kHz for tinyasr
pub const NUM_BANDS: usize = 9;
const RINGBUF_CAPACITY: usize = TARGET_SAMPLE_RATE as usize * 60; // 60 seconds

const BAND_RANGES: [(usize, usize); NUM_BANDS] = [
    (3, 5),
    (6, 9),
    (10, 14),
    (15, 22),
    (23, 34),
    (35, 51),
    (52, 77),
    (78, 115),
    (116, 176),
];

/// Converts raw RMS amplitude (`0.0..=1.0+`) to dBFS matching macOS `DotScopeLevel.loudness(rms:)`.
pub fn raw_rms_to_dbfs(raw_rms: f32) -> f32 {
    20.0 * (raw_rms.max(0.0) + 1e-6).log10()
}

/// Real-time audio metrics emitted at 62.5 Hz during dictation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioMetrics {
    pub level: f32,
    pub db: f32,
    pub bands: [f32; NUM_BANDS],
}

impl Default for AudioMetrics {
    fn default() -> Self {
        Self {
            level: 0.0,
            db: -120.0,
            bands: [0.0; NUM_BANDS],
        }
    }
}

/// Zero-dependency 512-pt Radix-2 Cooley-Tukey FFT + Hann-windowed 9-band voice analyzer.
pub struct SpectrumAnalyzer {
    rolling: [f32; FFT_SIZE],
    hann: [f32; FFT_SIZE],
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
    smoothed_rms: f32,
    smoothed_bands: [f32; NUM_BANDS],
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpectrumAnalyzer {
    pub fn new() -> Self {
        let mut hann = [0.0f32; FFT_SIZE];
        let denom = FFT_SIZE as f32;
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (TAU * i as f32 / denom).cos());
        }
        Self {
            rolling: [0.0; FFT_SIZE],
            hann,
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
            smoothed_rms: 0.0,
            smoothed_bands: [0.0; NUM_BANDS],
        }
    }

    /// Consumes a hop (up to `HOP_SAMPLES` / `FFT_SIZE` samples) over the 50%-overlap
    /// rolling 512-sample buffer and returns smoothed `level` + 9 voice spectrum bands.
    pub fn process_hop(&mut self, hop: &[f32]) -> AudioMetrics {
        if !hop.is_empty() {
            let take = hop.len().min(FFT_SIZE);
            let slice = &hop[hop.len() - take..];
            self.rolling.copy_within(take.., 0);
            self.rolling[FFT_SIZE - take..].copy_from_slice(slice);
        }

        let raw_rms = raw_rms_f32(hop);
        let db = raw_rms_to_dbfs(raw_rms);
        let rms = compute_rms(hop);
        self.smoothed_rms = (self.smoothed_rms * 0.55 + rms * 0.45).clamp(0.0, 1.0);

        for i in 0..FFT_SIZE {
            self.re[i] = self.rolling[i] * self.hann[i];
            self.im[i] = 0.0;
        }
        fft_radix2_512(&mut self.re, &mut self.im);

        let scale = 2.0 / FFT_SIZE as f32;
        for (i, &(b_start, b_end)) in BAND_RANGES.iter().enumerate() {
            let count = (b_end - b_start + 1) as f32;
            let mut sum_sq = 0.0f32;
            for k in b_start..=b_end {
                let r = self.re[k] * scale;
                let im = self.im[k] * scale;
                sum_sq += r * r + im * im;
            }
            let mag = (sum_sq / count).sqrt();
            let db = 20.0 * (mag + 1e-6).log10();
            let norm = ((db - (-58.0)) / (-12.0 - (-58.0))).clamp(0.0, 1.0);
            let tilted = (norm * (1.0 + 0.08 * i as f32)).clamp(0.0, 1.0);
            let target = tilted.powf(0.85).clamp(0.0, 1.0);
            let alpha = if target > self.smoothed_bands[i] {
                0.65
            } else {
                0.25
            };
            self.smoothed_bands[i] =
                (self.smoothed_bands[i] + alpha * (target - self.smoothed_bands[i])).clamp(0.0, 1.0);
        }

        AudioMetrics {
            level: self.smoothed_rms,
            db,
            bands: self.smoothed_bands,
        }
    }
}

/// In-place 512-point Radix-2 Cooley-Tukey complex FFT.
fn fft_radix2_512(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    // Bit-reversal permutation (9 bits for 512)
    let mut j = 0usize;
    for i in 1..FFT_SIZE {
        let mut bit = FFT_SIZE >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterfly stages
    let mut len = 2usize;
    while len <= FFT_SIZE {
        let half = len >> 1;
        let ang_step = -TAU / len as f32;
        for start in (0..FFT_SIZE).step_by(len) {
            for k in 0..half {
                let ang = ang_step * k as f32;
                let (sin_a, cos_a) = ang.sin_cos();
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let vr = re[v_idx] * cos_a - im[v_idx] * sin_a;
                let vi = re[v_idx] * sin_a + im[v_idx] * cos_a;
                let ur = re[u_idx];
                let ui = im[u_idx];
                re[u_idx] = ur + vr;
                im[u_idx] = ui + vi;
                re[v_idx] = ur - vr;
                im[v_idx] = ui - vi;
            }
        }
        len <<= 1;
    }
}

/// Lists available WASAPI audio input device names.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices.filter_map(|d| d.name().ok()).collect()
}

/// Computes normalized RMS energy scaled and clamped to `0.0..=1.0`.
pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    (rms * 4.0).clamp(0.0, 1.0)
}

/// Stateful linear-interpolation resampler and multi-channel-to-mono downmixer to 16 kHz `f32`.
pub struct AudioResampler {
    src_rate: u32,
    channels: usize,
    step: f64,
    pos: f64,
    buf: Vec<f32>,
}

impl AudioResampler {
    pub fn new(src_rate: u32, channels: u16) -> Self {
        let src_rate = src_rate.max(1);
        let channels = channels.max(1) as usize;
        Self {
            src_rate,
            channels,
            step: f64::from(src_rate) / f64::from(TARGET_SAMPLE_RATE),
            pos: 0.0,
            buf: Vec::new(),
        }
    }

    /// Downmixes interleaved `f32` samples and appends resampled 16 kHz mono samples to `out`.
    pub fn process_f32(&mut self, interleaved: &[f32], out: &mut Vec<f32>) {
        if self.src_rate == TARGET_SAMPLE_RATE && self.channels == 1 {
            out.extend_from_slice(interleaved);
            return;
        }
        self.downmix_f32(interleaved);
        self.resample_buffered(out);
    }

    /// Downmixes interleaved `i16` samples and appends resampled 16 kHz mono samples to `out`.
    pub fn process_i16(&mut self, interleaved: &[i16], out: &mut Vec<f32>) {
        let frame_count = interleaved.len() / self.channels;
        if frame_count == 0 {
            return;
        }
        let inv_ch = 1.0 / (self.channels as f32);
        let start = self.buf.len();
        self.buf.reserve(frame_count);
        for frame in interleaved.chunks_exact(self.channels) {
            let sum: f32 = frame.iter().map(|&s| f32::from(s) / 32768.0).sum();
            self.buf.push((sum * inv_ch).clamp(-1.0, 1.0));
        }
        if self.src_rate == TARGET_SAMPLE_RATE {
            out.extend_from_slice(&self.buf[start..]);
            self.buf.truncate(start);
        } else {
            self.resample_buffered(out);
        }
    }

    /// Downmixes interleaved `u16` samples and appends resampled 16 kHz mono samples to `out`.
    pub fn process_u16(&mut self, interleaved: &[u16], out: &mut Vec<f32>) {
        let frame_count = interleaved.len() / self.channels;
        if frame_count == 0 {
            return;
        }
        let inv_ch = 1.0 / (self.channels as f32);
        let start = self.buf.len();
        self.buf.reserve(frame_count);
        for frame in interleaved.chunks_exact(self.channels) {
            let sum: f32 = frame
                .iter()
                .map(|&s| (f32::from(s) - 32768.0) / 32768.0)
                .sum();
            self.buf.push((sum * inv_ch).clamp(-1.0, 1.0));
        }
        if self.src_rate == TARGET_SAMPLE_RATE {
            out.extend_from_slice(&self.buf[start..]);
            self.buf.truncate(start);
        } else {
            self.resample_buffered(out);
        }
    }

    fn downmix_f32(&mut self, interleaved: &[f32]) {
        let frame_count = interleaved.len() / self.channels;
        if frame_count == 0 {
            return;
        }
        let inv_ch = 1.0 / (self.channels as f32);
        self.buf.reserve(frame_count);
        if self.channels == 1 {
            self.buf.extend_from_slice(interleaved);
        } else {
            for frame in interleaved.chunks_exact(self.channels) {
                let sum: f32 = frame.iter().copied().sum();
                self.buf.push((sum * inv_ch).clamp(-1.0, 1.0));
            }
        }
    }

    fn resample_buffered(&mut self, out: &mut Vec<f32>) {
        if self.src_rate == TARGET_SAMPLE_RATE {
            out.extend_from_slice(&self.buf);
            self.buf.clear();
            self.pos = 0.0;
            return;
        }

        while (self.pos.floor() as usize) + 1 < self.buf.len() {
            let idx = self.pos.floor() as usize;
            let frac = (self.pos - idx as f64) as f32;
            let s0 = self.buf[idx];
            let s1 = self.buf[idx + 1];
            out.push(s0 + (s1 - s0) * frac);
            self.pos += self.step;
        }

        let drop_count = (self.pos.floor() as usize).min(self.buf.len());
        if drop_count > 0 {
            self.buf.drain(0..drop_count);
            self.pos -= drop_count as f64;
        }
    }

    /// Flushes any final fractional tail sample at end-of-stream.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.src_rate == TARGET_SAMPLE_RATE {
            out.extend_from_slice(&self.buf);
            self.buf.clear();
            self.pos = 0.0;
            return;
        }
        let idx = self.pos.floor() as usize;
        if idx < self.buf.len() {
            let s0 = self.buf[idx];
            let s1 = self.buf.get(idx + 1).copied().unwrap_or(s0);
            let frac = (self.pos - idx as f64) as f32;
            out.push(s0 + (s1 - s0) * frac);
        }
        self.buf.clear();
        self.pos = 0.0;
    }
}

fn resolve_input_device(
    preferred_device: Option<&str>,
) -> Result<(cpal::Device, String, cpal::SupportedStreamConfig), String> {
    let host = cpal::default_host();
    let device = if let Some(wanted) = preferred_device.filter(|s| !s.trim().is_empty()) {
        let found = host
            .input_devices()
            .ok()
            .and_then(|mut devs| devs.find(|d| d.name().ok().as_deref() == Some(wanted)));
        match found {
            Some(d) => d,
            None => {
                log::warn!(
                    "Preferred microphone '{wanted}' not found; falling back to default input device"
                );
                host.default_input_device()
                    .ok_or_else(|| "No default audio input device found".to_string())?
            }
        }
    } else {
        host.default_input_device()
            .ok_or_else(|| "No default audio input device found".to_string())?
    };

    let dev_name = device.name().unwrap_or_else(|_| "unknown".to_string());
    let supported_cfg = device
        .default_input_config()
        .map_err(|e| format!("Failed to get default input config for '{dev_name}': {e}"))?;

    Ok((device, dev_name, supported_cfg))
}

/// Active WASAPI capture stream draining 16 kHz mono `f32` chunks into `AsrEngine`.
pub struct AudioRecorder {
    stream: Option<cpal::Stream>,
    stop_flag: Arc<AtomicBool>,
    flush_on_stop: Arc<AtomicBool>,
    captured_samples: Arc<AtomicU64>,
    reader_thread: Option<JoinHandle<()>>,
}

impl AudioRecorder {
    /// Opens the selected (or default) WASAPI input device, emits 62.5 Hz `AudioMetrics`
    /// over a 512-pt 50%-overlap Hann-windowed FFT, and streams 40 ms chunks to `asr_tx`.
    pub fn start(
        preferred_device: Option<&str>,
        asr_tx: Sender<AsrCommand>,
        metrics_cb: Arc<dyn Fn(AudioMetrics) + Send + Sync>,
        on_stream_lost: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let (device, dev_name, supported_cfg) = resolve_input_device(preferred_device)?;

        let sample_format = supported_cfg.sample_format();
        let src_rate = supported_cfg.sample_rate().0;
        let channels = supported_cfg.channels();
        let stream_cfg: cpal::StreamConfig = supported_cfg.into();

        log::info!(
            "Opening audio input '{dev_name}' ({src_rate} Hz, {channels} ch, {sample_format:?})"
        );

        let rb = HeapRb::<f32>::new(RINGBUF_CAPACITY);
        let (mut prod, mut cons) = rb.split();
        let captured_samples = Arc::new(AtomicU64::new(0));
        let captured_for_cb = Arc::clone(&captured_samples);
        let mut resampler = AudioResampler::new(src_rate, channels);
        let mut scratch = Vec::<f32>::with_capacity(2048);

        let lost_fired = Arc::new(AtomicBool::new(false));
        let err_cb = move |err| {
            log::error!("Audio input stream error: {err}");
            if !lost_fired.swap(true, Ordering::AcqRel) {
                on_stream_lost();
            }
        };

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                &stream_cfg,
                move |data: &[f32], _| {
                    scratch.clear();
                    resampler.process_f32(data, &mut scratch);
                    if !scratch.is_empty() {
                        let pushed = prod.push_slice(&scratch);
                        captured_for_cb.fetch_add(pushed as u64, Ordering::Relaxed);
                    }
                },
                err_cb,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[i16], _| {
                    scratch.clear();
                    resampler.process_i16(data, &mut scratch);
                    if !scratch.is_empty() {
                        let pushed = prod.push_slice(&scratch);
                        captured_for_cb.fetch_add(pushed as u64, Ordering::Relaxed);
                    }
                },
                err_cb,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                &stream_cfg,
                move |data: &[u16], _| {
                    scratch.clear();
                    resampler.process_u16(data, &mut scratch);
                    if !scratch.is_empty() {
                        let pushed = prod.push_slice(&scratch);
                        captured_for_cb.fetch_add(pushed as u64, Ordering::Relaxed);
                    }
                },
                err_cb,
                None,
            ),
            other => {
                return Err(format!("Unsupported audio sample format: {other:?}"));
            }
        }
        .map_err(|e| format!("Failed to build input stream for '{dev_name}': {e}"))?;

        stream
            .play()
            .map_err(|e| format!("Failed to start input stream for '{dev_name}': {e}"))?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let flush_on_stop = Arc::new(AtomicBool::new(true));
        let stop_for_thread = Arc::clone(&stop_flag);
        let flush_for_thread = Arc::clone(&flush_on_stop);

        let reader_thread = thread::Builder::new()
            .name("dictator-audio-reader".to_string())
            .spawn(move || {
                let mut hop_buf = vec![0.0f32; HOP_SAMPLES];
                let mut asr_accum = Vec::<f32>::with_capacity(CHUNK_SAMPLES + HOP_SAMPLES);
                let mut analyzer = SpectrumAnalyzer::new();

                loop {
                    let avail = cons.occupied_len();
                    if avail >= HOP_SAMPLES {
                        let n = cons.pop_slice(&mut hop_buf);
                        if n > 0 {
                            let hop = &hop_buf[..n];
                            let metrics = analyzer.process_hop(hop);
                            metrics_cb(metrics);
                            asr_accum.extend_from_slice(hop);
                            while asr_accum.len() >= CHUNK_SAMPLES {
                                let chunk: Vec<f32> = asr_accum.drain(0..CHUNK_SAMPLES).collect();
                                let _ = asr_tx.send(AsrCommand::PushAudio(chunk));
                            }
                        }
                        continue;
                    }

                    if stop_for_thread.load(Ordering::Acquire) {
                        if flush_for_thread.load(Ordering::Acquire) {
                            let rem = cons.occupied_len();
                            if rem > 0 {
                                let mut tail = vec![0.0f32; rem];
                                let n = cons.pop_slice(&mut tail);
                                asr_accum.extend_from_slice(&tail[..n]);
                            }
                            if !asr_accum.is_empty() {
                                let _ = asr_tx.send(AsrCommand::PushAudio(std::mem::take(
                                    &mut asr_accum,
                                )));
                            }
                        }
                        break;
                    }

                    thread::sleep(Duration::from_millis(4));
                }
            })
            .map_err(|e| format!("Failed to spawn audio reader thread: {e}"))?;

        Ok(Self {
            stream: Some(stream),
            stop_flag,
            flush_on_stop,
            captured_samples,
            reader_thread: Some(reader_thread),
        })
    }

    /// Approximate captured duration in milliseconds at 16 kHz.
    pub fn captured_ms(&self) -> u32 {
        let samples = self.captured_samples.load(Ordering::Relaxed);
        ((samples * 1000) / u64::from(TARGET_SAMPLE_RATE)) as u32
    }

    /// Stops capture immediately, drops the WASAPI stream (turning off Windows mic indicator),
    /// and optionally flushes remaining buffered samples into ASR. Returns captured duration (ms).
    pub fn stop(&mut self, flush_to_asr: bool) -> u32 {
        // Drop the cpal stream first so no new samples arrive and Windows mic indicator turns off.
        drop(self.stream.take());
        self.flush_on_stop.store(flush_to_asr, Ordering::Release);
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        self.captured_ms()
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop(false);
    }
}

enum HotplugMsg {
    Changed,
    Shutdown,
}

#[windows_core::implement(IMMNotificationClient)]
struct HotplugClient {
    notify_tx: Sender<HotplugMsg>,
}

impl IMMNotificationClient_Impl for HotplugClient_Impl {
    fn OnDeviceStateChanged(
        &self,
        _pwstrdeviceid: &windows_core::PCWSTR,
        _dwnewstate: DEVICE_STATE,
    ) -> windows_core::Result<()> {
        let _ = self.notify_tx.send(HotplugMsg::Changed);
        Ok(())
    }

    fn OnDeviceAdded(&self, _pwstrdeviceid: &windows_core::PCWSTR) -> windows_core::Result<()> {
        let _ = self.notify_tx.send(HotplugMsg::Changed);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _pwstrdeviceid: &windows_core::PCWSTR) -> windows_core::Result<()> {
        let _ = self.notify_tx.send(HotplugMsg::Changed);
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        _role: ERole,
        _pwstrdefaultdeviceid: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        if flow == eCapture {
            let _ = self.notify_tx.send(HotplugMsg::Changed);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _pwstrdeviceid: &windows_core::PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows_core::Result<()> {
        Ok(())
    }
}

/// Watches Windows WASAPI audio endpoint hot-plug / default capture changes on an MTA COM thread
/// and invokes `on_change` on a 300 ms debouncer thread (never calling `cpal`/WASAPI inside COM).
pub struct AudioHotplugMonitor {
    stop_tx: Option<Sender<()>>,
    notify_tx: Sender<HotplugMsg>,
    com_thread: Option<JoinHandle<()>>,
    debounce_thread: Option<JoinHandle<()>>,
}

impl AudioHotplugMonitor {
    pub fn start(on_change: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        let (notify_tx, notify_rx) = mpsc::channel::<HotplugMsg>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let notify_for_com = notify_tx.clone();
        let com_thread = thread::Builder::new()
            .name("dictator-audio-hotplug".to_string())
            .spawn(move || unsafe {
                let co_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                let should_uninit = co_hr.is_ok();
                if co_hr.is_err() {
                    let _ = init_tx.send(Err(format!("CoInitializeEx failed: {co_hr:?}")));
                    return;
                }

                let init_res = (|| -> Result<(IMMDeviceEnumerator, IMMNotificationClient), String> {
                    let enumerator: IMMDeviceEnumerator =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                            .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator) failed: {e}"))?;
                    let client: IMMNotificationClient = HotplugClient {
                        notify_tx: notify_for_com,
                    }
                    .into();
                    enumerator
                        .RegisterEndpointNotificationCallback(&client)
                        .map_err(|e| {
                            format!("RegisterEndpointNotificationCallback failed: {e}")
                        })?;
                    Ok((enumerator, client))
                })();

                match init_res {
                    Ok((enumerator, client)) => {
                        let _ = init_tx.send(Ok(()));
                        let _ = stop_rx.recv();
                        let _ = enumerator.UnregisterEndpointNotificationCallback(&client);
                        drop(client);
                        drop(enumerator);
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                    }
                }

                if should_uninit {
                    CoUninitialize();
                }
            })
            .map_err(|e| format!("Failed to spawn audio hotplug COM thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = com_thread.join();
                return Err(err);
            }
            Err(_) => {
                let _ = com_thread.join();
                return Err("Audio hotplug COM thread exited before init".to_string());
            }
        }

        let debounce_thread = thread::Builder::new()
            .name("dictator-audio-debounce".to_string())
            .spawn(move || {
                while let Ok(msg) = notify_rx.recv() {
                    if matches!(msg, HotplugMsg::Shutdown) {
                        break;
                    }
                    let mut shutting_down = false;
                    loop {
                        match notify_rx.recv_timeout(Duration::from_millis(300)) {
                            Ok(HotplugMsg::Changed) => continue,
                            Ok(HotplugMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                                shutting_down = true;
                                break;
                            }
                            Err(RecvTimeoutError::Timeout) => break,
                        }
                    }
                    if shutting_down {
                        break;
                    }
                    on_change();
                }
            })
            .map_err(|e| format!("Failed to spawn audio hotplug debouncer thread: {e}"))?;

        Ok(Self {
            stop_tx: Some(stop_tx),
            notify_tx,
            com_thread: Some(com_thread),
            debounce_thread: Some(debounce_thread),
        })
    }

    pub fn shutdown(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.notify_tx.send(HotplugMsg::Shutdown);
        if let Some(h) = self.com_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.debounce_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioHotplugMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn raw_rms_f32(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

fn raw_rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s) / 32768.0;
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

fn raw_rms_u16(samples: &[u16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = (f64::from(s) - 32768.0) / 32768.0;
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Computes `(normalized_level, db)` from raw RMS (`0.0..=1.0`).
pub fn rms_to_level_db(raw_rms: f32) -> (f32, f32) {
    let rms = raw_rms.clamp(0.0, 1.0);
    let level = (rms * 4.0).clamp(0.0, 1.0);
    let db = (20.0 * rms.max(1e-4).log10()).clamp(-80.0, 0.0);
    (level, db)
}

/// Lightweight on-demand microphone level monitor for the Settings live mic test.
/// Owns its `cpal::Stream` on a dedicated worker thread so `MicLevelMonitor` is `Send + Sync`,
/// and never touches `AsrEngine`.
pub struct MicLevelMonitor {
    stop_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl MicLevelMonitor {
    pub fn start(
        preferred_device: Option<&str>,
        level_cb: Arc<dyn Fn(f32, f32) + Send + Sync>,
    ) -> Result<Self, String> {
        let preferred = preferred_device.map(str::to_string);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let worker = thread::Builder::new()
            .name("dictator-mic-test".to_string())
            .spawn(move || {
                let rms_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
                let open_res = (|| -> Result<cpal::Stream, String> {
                    let (device, dev_name, supported_cfg) =
                        resolve_input_device(preferred.as_deref())?;
                    let sample_format = supported_cfg.sample_format();
                    let stream_cfg: cpal::StreamConfig = supported_cfg.into();
                    let rms_for_cb = Arc::clone(&rms_bits);
                    let err_cb = |err| {
                        log::warn!("Mic test input stream error: {err}");
                    };

                    let stream = match sample_format {
                        SampleFormat::F32 => device.build_input_stream(
                            &stream_cfg,
                            move |data: &[f32], _| {
                                rms_for_cb.store(raw_rms_f32(data).to_bits(), Ordering::Relaxed);
                            },
                            err_cb,
                            None,
                        ),
                        SampleFormat::I16 => device.build_input_stream(
                            &stream_cfg,
                            move |data: &[i16], _| {
                                rms_for_cb.store(raw_rms_i16(data).to_bits(), Ordering::Relaxed);
                            },
                            err_cb,
                            None,
                        ),
                        SampleFormat::U16 => device.build_input_stream(
                            &stream_cfg,
                            move |data: &[u16], _| {
                                rms_for_cb.store(raw_rms_u16(data).to_bits(), Ordering::Relaxed);
                            },
                            err_cb,
                            None,
                        ),
                        other => {
                            return Err(format!("Unsupported audio sample format: {other:?}"));
                        }
                    }
                    .map_err(|e| format!("Failed to build mic test stream for '{dev_name}': {e}"))?;

                    stream
                        .play()
                        .map_err(|e| format!("Failed to start mic test stream for '{dev_name}': {e}"))?;
                    Ok(stream)
                })();

                let stream = match open_res {
                    Ok(s) => {
                        let _ = init_tx.send(Ok(()));
                        s
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };

                let mut smoothed_level = 0.0f32;
                loop {
                    match stop_rx.recv_timeout(Duration::from_millis(33)) {
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {
                            let raw_rms = f32::from_bits(
                                rms_bits.swap(0.0f32.to_bits(), Ordering::AcqRel),
                            );
                            let (target_level, db) = rms_to_level_db(raw_rms);
                            let alpha = if target_level > smoothed_level {
                                0.6
                            } else {
                                0.3
                            };
                            smoothed_level = (smoothed_level + alpha * (target_level - smoothed_level))
                                .clamp(0.0, 1.0);
                            level_cb(smoothed_level, db);
                        }
                    }
                }
                drop(stream);
            })
            .map_err(|e| format!("Failed to spawn mic test thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_tx: Some(stop_tx),
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err("Mic test thread exited before init".to_string())
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MicLevelMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn resampler_exact_count_and_dc_preservation() {
        // 48 kHz stereo -> 16 kHz mono: 1 second = 48000 frames -> 16000 output samples
        let mut resampler = AudioResampler::new(48_000, 2);
        let mut input = Vec::with_capacity(48_000 * 2);
        for _ in 0..48_000 {
            input.push(0.25);
            input.push(0.75); // avg = 0.5
        }

        let mut out = Vec::new();
        for chunk in input.chunks(480 * 2) {
            resampler.process_f32(chunk, &mut out);
        }
        assert_eq!(out.len(), 16_000);
        for &s in &out {
            assert!((s - 0.5).abs() < 1e-5, "expected 0.5, got {s}");
        }
    }

    #[test]
    fn resampler_preserves_sine_wave_across_chunks() {
        let src_rate = 44_100u32;
        let freq = 440.0f32;
        let mut resampler = AudioResampler::new(src_rate, 1);

        let mut input = Vec::with_capacity(src_rate as usize);
        for n in 0..src_rate as usize {
            let t = n as f32 / src_rate as f32;
            input.push(0.6 * (TAU * freq * t).sin());
        }

        let mut out = Vec::new();
        for chunk in input.chunks(441) {
            resampler.process_f32(chunk, &mut out);
        }
        assert_eq!(out.len(), 16_000);

        for (i, &actual) in out.iter().enumerate() {
            let t = i as f32 / TARGET_SAMPLE_RATE as f32;
            let expected = 0.6 * (TAU * freq * t).sin();
            assert!(
                (actual - expected).abs() < 0.02,
                "sine mismatch at sample {i}: actual={actual}, expected={expected}"
            );
        }
    }

    #[test]
    fn compute_rms_bounds_and_scaling() {
        assert_eq!(compute_rms(&[]), 0.0);
        assert_eq!(compute_rms(&[0.0; 100]), 0.0);
        assert_eq!(compute_rms(&[1.0; 100]), 1.0);
        let mid = compute_rms(&[0.1, -0.1, 0.1, -0.1]);
        assert!((mid - 0.4).abs() < 1e-5);
    }

    fn run_sine_through_analyzer(freq_hz: f32, amp: f32, hops: usize) -> AudioMetrics {
        let mut analyzer = SpectrumAnalyzer::new();
        let mut out = AudioMetrics::default();
        let mut sample_idx = 0usize;
        for _ in 0..hops {
            let mut hop = [0.0f32; HOP_SAMPLES];
            for s in &mut hop {
                let t = sample_idx as f32 / TARGET_SAMPLE_RATE as f32;
                *s = amp * (TAU * freq_hz * t).sin();
                sample_idx += 1;
            }
            out = analyzer.process_hop(&hop);
        }
        out
    }

    #[test]
    fn spectrum_440hz_and_2500hz_peak_in_expected_bands_and_bounded() {
        let m440 = run_sine_through_analyzer(440.0, 0.25, 10);
        assert!((0.0..=1.0).contains(&m440.level));
        for &b in &m440.bands {
            assert!((0.0..=1.0).contains(&b), "band out of bounds: {b}");
        }
        let peak_440 = m440
            .bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap();
        // 440 Hz @ 16kHz/512 = bin 14.08 -> band 2 (10..=14) or adjacent band 3 (15..=22)
        assert!(
            (2..=3).contains(&peak_440),
            "expected 440 Hz to peak in lower-mid band 2..=3, got band {peak_440} ({:?})",
            m440.bands
        );
        assert!(m440.bands[peak_440] > 0.4);
        assert!(m440.bands[peak_440] > m440.bands[7] + 0.3);

        let m2500 = run_sine_through_analyzer(2500.0, 0.25, 10);
        assert!((0.0..=1.0).contains(&m2500.level));
        for &b in &m2500.bands {
            assert!((0.0..=1.0).contains(&b), "band out of bounds: {b}");
        }
        let peak_2500 = m2500
            .bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap();
        // 2500 Hz @ 16kHz/512 = bin 80 -> band 7 (78..=115)
        assert!(
            (6..=8).contains(&peak_2500),
            "expected 2500 Hz to peak in high band 6..=8, got band {peak_2500} ({:?})",
            m2500.bands
        );
        assert!(m2500.bands[peak_2500] > 0.4);
        assert!(m2500.bands[peak_2500] > m2500.bands[2] + 0.3);
    }

    #[test]
    fn spectrum_silence_stays_zero() {
        let mut analyzer = SpectrumAnalyzer::new();
        let m = analyzer.process_hop(&[0.0; HOP_SAMPLES]);
        assert_eq!(m.level, 0.0);
        assert_eq!(m.bands, [0.0; NUM_BANDS]);
    }

    #[test]
    fn rms_to_level_db_maps_silence_and_signal_bounds() {
        let (lvl0, db0) = rms_to_level_db(0.0);
        assert_eq!(lvl0, 0.0);
        assert!((db0 - (-80.0)).abs() < 1e-4);

        let (lvl_mid, db_mid) = rms_to_level_db(0.1);
        assert!((lvl_mid - 0.4).abs() < 1e-5);
        assert!((db_mid - (-20.0)).abs() < 1e-3);

        let (lvl_max, db_max) = rms_to_level_db(1.5);
        assert_eq!(lvl_max, 1.0);
        assert_eq!(db_max, 0.0);
    }

    #[test]
    fn audio_metrics_default_and_raw_rms_to_dbfs_match_macos() {
        assert_eq!(AudioMetrics::default().db, -120.0);
        assert!((raw_rms_to_dbfs(0.0) - (-120.0)).abs() < 1e-4);
        assert!((raw_rms_to_dbfs(0.5) - (-6.0206)).abs() < 0.01);

        let mut analyzer = SpectrumAnalyzer::new();
        let silence = analyzer.process_hop(&[0.0; HOP_SAMPLES]);
        assert!((silence.db - (-120.0)).abs() < 1e-4);
    }
}
