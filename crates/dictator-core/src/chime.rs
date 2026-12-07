use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use dictator_protocol::SoundPreset;
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

const SAMPLE_RATE: u32 = 44_100;
const MAX_CHIME_GAIN: f32 = 0.24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChimeKind {
    Start,
    Stop,
    Cancel,
}

struct ActiveSoundState {
    preset: SoundPreset,
    volume: u8,
    start: Box<[u8]>,
    stop: Box<[u8]>,
    cancel: Box<[u8]>,
}

static ACTIVE_AUDIO: OnceLock<Mutex<ActiveSoundState>> = OnceLock::new();

fn active_audio() -> &'static Mutex<ActiveSoundState> {
    ACTIVE_AUDIO.get_or_init(|| {
        let preset = SoundPreset::SoftPop;
        let volume = 70;
        Mutex::new(ActiveSoundState {
            preset,
            volume,
            start: synthesize_wav(preset, ChimeKind::Start, volume),
            stop: synthesize_wav(preset, ChimeKind::Stop, volume),
            cancel: synthesize_wav(preset, ChimeKind::Cancel, volume),
        })
    })
}

fn preset_to_u8(preset: SoundPreset) -> u8 {
    match preset {
        SoundPreset::SoftPop => 0,
        SoundPreset::WoodClick => 1,
        SoundPreset::Crystal => 2,
    }
}

fn preset_from_u8(raw: u8) -> SoundPreset {
    match raw {
        1 => SoundPreset::WoodClick,
        2 => SoundPreset::Crystal,
        _ => SoundPreset::SoftPop,
    }
}

fn perceptual_gain(volume: u8) -> f32 {
    let clamped = volume.min(100) as f32 / 100.0;
    clamped.powf(1.6) * MAX_CHIME_GAIN
}

fn fade_envelope(idx: usize, count: usize) -> f32 {
    if count <= 1 || idx == 0 || idx + 1 >= count {
        return 0.0;
    }
    let fade_in = ((SAMPLE_RATE as usize * 2) / 1000).min(count / 2).max(1);
    let fade_out = ((SAMPLE_RATE as usize * 4) / 1000).min(count / 2).max(1);

    if idx < fade_in {
        0.5 * (1.0 - (PI * idx as f32 / fade_in as f32).cos())
    } else if idx >= count - fade_out {
        let rem = count - 1 - idx;
        0.5 * (1.0 - (PI * rem as f32 / fade_out as f32).cos())
    } else {
        1.0
    }
}

fn encode_wav(samples: &[i16]) -> Box<[u8]> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32 + data_bytes;
    let byte_rate = SAMPLE_RATE * 2;

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav.into_boxed_slice()
}

fn synthesize_wav(preset: SoundPreset, kind: ChimeKind, volume: u8) -> Box<[u8]> {
    let gain = perceptual_gain(volume);
    let mut samples = Vec::<i16>::new();

    let notes: &[(f32, u32)] = match (preset, kind) {
        (SoundPreset::SoftPop, ChimeKind::Start) => &[(523.25, 38), (698.46, 52)],
        (SoundPreset::SoftPop, ChimeKind::Stop) => &[(659.25, 38), (523.25, 52)],
        (SoundPreset::SoftPop, ChimeKind::Cancel) => &[(392.00, 44), (311.13, 56)],

        (SoundPreset::WoodClick, ChimeKind::Start) => &[(760.0, 26), (1020.0, 34)],
        (SoundPreset::WoodClick, ChimeKind::Stop) => &[(960.0, 24), (700.0, 34)],
        (SoundPreset::WoodClick, ChimeKind::Cancel) => &[(460.0, 32), (340.0, 42)],

        (SoundPreset::Crystal, ChimeKind::Start) => &[(880.0, 45), (1174.66, 70)],
        (SoundPreset::Crystal, ChimeKind::Stop) => &[(1174.66, 45), (880.0, 70)],
        (SoundPreset::Crystal, ChimeKind::Cancel) => &[(659.25, 48), (493.88, 72)],
    };

    for &(freq_hz, duration_ms) in notes {
        let count = (SAMPLE_RATE as usize * duration_ms as usize) / 1000;
        if count == 0 {
            continue;
        }
        for i in 0..count {
            let t = i as f32 / SAMPLE_RATE as f32;
            let env = fade_envelope(i, count);
            let wave = match preset {
                SoundPreset::SoftPop => {
                    let decay = (-t * 14.0).exp();
                    (TAU * freq_hz * t).sin() * (0.65 + 0.35 * decay)
                }
                SoundPreset::WoodClick => {
                    let fundamental = (TAU * freq_hz * t).sin() * (-t * 85.0).exp();
                    let overtone = (TAU * (freq_hz * 2.75) * t).sin() * (-t * 150.0).exp();
                    (fundamental * 0.78 + overtone * 0.22).clamp(-1.0, 1.0)
                }
                SoundPreset::Crystal => {
                    let h1 = (TAU * freq_hz * t).sin() * (-t * 24.0).exp();
                    let h2 = (TAU * (freq_hz * 2.0) * t).sin() * (-t * 42.0).exp();
                    let h3 = (TAU * (freq_hz * 3.0) * t).sin() * (-t * 65.0).exp();
                    (h1 * 0.68 + h2 * 0.22 + h3 * 0.10).clamp(-1.0, 1.0)
                }
            };
            let val = (wave * env * gain * f32::from(i16::MAX))
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            samples.push(val);
        }
    }

    encode_wav(&samples)
}

/// Non-blocking WAV chime player supporting 3 tactile presets and memory-safe async volume switching.
pub struct ChimePlayer {
    enabled: AtomicBool,
    preset: AtomicU8,
    volume: AtomicU8,
}

impl ChimePlayer {
    pub fn new(enabled: bool, preset: SoundPreset, volume: u8) -> Self {
        let volume = volume.min(100);
        let _ = active_audio();
        Self {
            enabled: AtomicBool::new(enabled),
            preset: AtomicU8::new(preset_to_u8(preset)),
            volume: AtomicU8::new(volume),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_preset(&self, preset: SoundPreset) {
        self.preset.store(preset_to_u8(preset), Ordering::Relaxed);
    }

    pub fn preset(&self) -> SoundPreset {
        preset_from_u8(self.preset.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, volume: u8) {
        self.volume.store(volume.min(100), Ordering::Relaxed);
    }

    pub fn volume(&self) -> u8 {
        self.volume.load(Ordering::Relaxed)
    }

    pub fn play(&self, kind: ChimeKind) {
        if !self.is_enabled() {
            return;
        }
        let volume = self.volume();
        if volume == 0 {
            return;
        }
        self.play_internal(kind, self.preset(), volume);
    }

    /// Plays a short sound preview at the current preset and volume.
    pub fn preview(&self) {
        let volume = self.volume();
        if volume == 0 {
            return;
        }
        self.play_internal(ChimeKind::Start, self.preset(), volume);
    }

    fn play_internal(&self, kind: ChimeKind, preset: SoundPreset, volume: u8) {
        let mut guard = active_audio()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.preset != preset || guard.volume != volume {
            // Stop any active WinMM playback BEFORE replacing the Box<[u8]> memory buffers.
            unsafe {
                let _ = PlaySoundW(PCWSTR::null(), None, Default::default());
            }
            guard.start = synthesize_wav(preset, ChimeKind::Start, volume);
            guard.stop = synthesize_wav(preset, ChimeKind::Stop, volume);
            guard.cancel = synthesize_wav(preset, ChimeKind::Cancel, volume);
            guard.preset = preset;
            guard.volume = volume;
        }
        let buf: &[u8] = match kind {
            ChimeKind::Start => &guard.start,
            ChimeKind::Stop => &guard.stop,
            ChimeKind::Cancel => &guard.cancel,
        };
        unsafe {
            let _ = PlaySoundW(
                PCWSTR(buf.as_ptr() as *const u16),
                None,
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_presets_and_kinds_have_valid_wav_headers_exact_zero_edges_and_no_clipping() {
        for &preset in SoundPreset::all() {
            for kind in [ChimeKind::Start, ChimeKind::Stop, ChimeKind::Cancel] {
                let wav = synthesize_wav(preset, kind, 100);
                assert!(wav.len() > 44);
                assert_eq!(&wav[0..4], b"RIFF");
                assert_eq!(&wav[8..12], b"WAVE");
                assert_eq!(&wav[12..16], b"fmt ");
                assert_eq!(&wav[36..40], b"data");
                let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
                let bits = u16::from_le_bytes([wav[34], wav[35]]);
                assert_eq!(sample_rate, 44_100);
                assert_eq!(bits, 16);

                let pcm: Vec<i16> = wav[44..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| i16::from_le_bytes(c))
                    .collect();
                assert_eq!(*pcm.first().unwrap(), 0);
                assert_eq!(*pcm.last().unwrap(), 0);

                let max_abs = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
                assert!(
                    max_abs > 100 && max_abs <= 9000,
                    "unexpected peak amplitude {max_abs} for {preset:?}/{kind:?}"
                );
            }
        }
    }
}
