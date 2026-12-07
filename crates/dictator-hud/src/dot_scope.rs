//! Authentic macOS `TelegramMessenger/Dictator` `DotScope` phosphor oscilloscope simulator
//! and CPU shader renderer ported from `DotSpring.swift`, `DotScopeAutoLevel.swift`,
//! `DotScopeTuning.swift`, `DotScopeSimulation.swift`, and `DotScopeShaderSource.swift`.

use std::cell::RefCell;
use std::f32::consts::{PI, TAU};

use dictator_protocol::{AccentColor, HudSize};
use tiny_skia::{Pixmap, PremultipliedColorU8};

fn dot_clamp(x: f32, lo: f32, hi: f32) -> f32 {
    x.clamp(lo, hi)
}

fn dot_smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let span = b - a;
    if span.abs() < 1e-6 {
        return if x >= b { 1.0 } else { 0.0 };
    }
    let t = dot_clamp((x - a) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn dot_bump(d: f32, w: f32) -> f32 {
    let r = d / w.max(1e-4);
    (-(r * r)).exp()
}

fn dot_rem_euclid(a: f32, b: f32) -> f32 {
    let abs_b = b.abs().max(1e-6);
    let r = a % abs_b;
    if r < 0.0 {
        r + abs_b
    } else {
        r
    }
}

fn dot_lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn dot_mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        dot_lerp(a[0], b[0], t),
        dot_lerp(a[1], b[1], t),
        dot_lerp(a[2], b[2], t),
    ]
}

fn dot_saturate(c: [f32; 3], amount: f32) -> [f32; 3] {
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    [
        dot_clamp(luma + (c[0] - luma) * amount, 0.0, 1.0),
        dot_clamp(luma + (c[1] - luma) * amount, 0.0, 1.0),
        dot_clamp(luma + (c[2] - luma) * amount, 0.0, 1.0),
    ]
}

fn follow_exp(value: &mut f32, target: f32, time: f32, h: f32) {
    *value += (target - *value) * (1.0 - (-h / time.max(1e-3)).exp());
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DotSpringSpec {
    duration: f32,
    bounce: f32,
}

impl DotSpringSpec {
    const REDUCED_FADE: Self = Self {
        duration: 0.16,
        bounce: 0.0,
    };

    const fn new(duration: f32, bounce: f32) -> Self {
        Self { duration, bounce }
    }

    fn omega(self) -> f32 {
        TAU / self.duration.max(0.01)
    }

    fn zeta(self) -> f32 {
        if self.bounce >= 0.0 {
            (1.0 - self.bounce).max(0.0)
        } else {
            1.0 / (1.0 + self.bounce).max(0.01)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DotSpring {
    x: f32,
    v: f32,
    target: f32,
}

impl DotSpring {
    const CRITICAL_TOL: f32 = 1e-4;

    const fn at(x: f32) -> Self {
        Self { x, v: 0.0, target: x }
    }

    fn jump(&mut self, x: f32) {
        self.x = x;
        self.v = 0.0;
        self.target = x;
    }

    fn step_to(&mut self, target: f32, spec: DotSpringSpec, dt: f32) {
        self.target = target;
        if dt <= 0.0 || !dt.is_finite() {
            return;
        }
        let omega = spec.omega();
        let zeta = spec.zeta();
        let x0 = self.x - self.target;
        let v0 = self.v;
        if zeta < 1.0 - Self::CRITICAL_TOL {
            let decay = zeta * omega;
            let omega_d = omega * (1.0 - zeta * zeta).sqrt();
            let e = (-decay * dt).exp();
            let (s, c) = (omega_d * dt).sin_cos();
            let sin_over_d = s / omega_d;
            self.x = self.target + e * (x0 * (c + decay * sin_over_d) + v0 * sin_over_d);
            self.v = e * (-x0 * omega * omega * sin_over_d + v0 * (c - decay * sin_over_d));
        } else if zeta > 1.0 + Self::CRITICAL_TOL {
            let root = (zeta * zeta - 1.0).sqrt();
            let root_sum = zeta + root;
            let slow_root = -omega / root_sum;
            let fast_root = -omega * root_sum;
            let denom = slow_root - fast_root;
            let slow_exp = (slow_root * dt).exp();
            let fast_exp = (fast_root * dt).exp();
            let p00 = (-fast_root * slow_exp + slow_root * fast_exp) / denom;
            let p01 = (slow_exp - fast_exp) / denom;
            let p10 = slow_root * fast_root * (fast_exp - slow_exp) / denom;
            let p11 = (slow_root * slow_exp - fast_root * fast_exp) / denom;
            self.x = self.target + p00 * x0 + p01 * v0;
            self.v = p10 * x0 + p11 * v0;
        } else {
            let e = (-omega * dt).exp();
            let c = v0 + omega * x0;
            self.x = self.target + (x0 + c * dt) * e;
            self.v = (v0 - omega * c * dt) * e;
        }
    }
}

/// Adaptive dBFS loudness tracker matching `DotScopeAutoLevel.swift`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DotScopeAutoLevel {
    pub peak: f32,
    pub room: f32,
}

impl Default for DotScopeAutoLevel {
    fn default() -> Self {
        Self {
            peak: -30.0,
            room: -55.0,
        }
    }
}

impl DotScopeAutoLevel {
    const MIN_SPAN: f32 = 16.0;
    const RANGE: f32 = 24.0;
    const ROOM_MARGIN: f32 = 5.0;
    const ATTACK: f32 = 0.04;
    const ROOM_FALL: f32 = 0.3;
    const ROOM_RISE: f32 = 6.0;

    pub fn step(&mut self, loudness: f32, h: f32, release: f32, noise_floor: f32) -> f32 {
        let db = loudness.max(-120.0);
        let room_time = if db < self.room {
            Self::ROOM_FALL
        } else {
            Self::ROOM_RISE
        };
        follow_exp(&mut self.room, db, room_time, h);
        let lowest = self.room.max(noise_floor) + Self::MIN_SPAN;
        if db > self.peak {
            follow_exp(&mut self.peak, db, Self::ATTACK, h);
        } else {
            follow_exp(&mut self.peak, lowest, release, h);
        }
        self.peak = self.peak.max(lowest);
        self.level(db, noise_floor)
    }

    pub fn level(&self, loudness: f32, noise_floor: f32) -> f32 {
        let low = (self.room.max(noise_floor) + Self::ROOM_MARGIN).max(self.peak - Self::RANGE);
        ((loudness - low) / (self.peak - low).max(1.0)).clamp(0.0, 1.0)
    }
}

/// Synthetic speech-cadence loudness helper matching `DotScopeLevel.demoLoudness(_:)`.
pub fn demo_level(time: f32) -> f32 {
    let phrase_length = 2.4f32;
    let spoken = 1.7f32;
    let phrase = (time / phrase_length).floor();
    let t = time - phrase * phrase_length;
    if t > spoken {
        return 0.04;
    }
    let shape = (PI * t / spoken).sin().max(0.0).powf(0.4);
    let rate = TAU * (4.3 + 0.6 * (phrase * 1.7).sin());
    let syllable = 0.5 + 0.5 * (rate * t + phrase).sin();
    let stress = 0.75 + 0.25 * (TAU * 1.1 * t + 2.0 * phrase).sin();
    (0.08 + 0.82 * shape * syllable.powf(1.6) * stress).clamp(0.0, 1.0)
}

/// Synthetic demo loudness in dBFS (`-58..-30 dB`).
pub fn demo_loudness(time: f32) -> f32 {
    -58.0 + 28.0 * demo_level(time)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DotScopeStage {
    #[default]
    Recording,
    Processing,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DotScopeProcessing {
    #[default]
    Flow,
    Pulse,
    Sweep,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DotScopeFrame {
    pub stage: DotScopeStage,
    pub visible: bool,
    pub loudness: f32,
    pub reduce_motion: bool,
}

impl Default for DotScopeFrame {
    fn default() -> Self {
        Self {
            stage: DotScopeStage::Recording,
            visible: true,
            loudness: -120.0,
            reduce_motion: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DotScopePose {
    pub width: f32,
    pub height: f32,
    pub opacity: f32,
    pub scale: f32,
    pub softness: f32,
    pub cool: f32,
    pub fail: f32,
    pub glow: f32,
    pub grid: f32,
    pub live: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DotScopeTuning {
    pub columns: usize,
    pub rows: usize,
    pub spacing: f32,
    pub width: f32,
    pub processing_width: f32,
    pub height: f32,
    pub braid_speed: f32,
    pub helix_cycles: f32,
    pub gain: f32,
    pub response: f32,
    pub release: f32,
    pub history_speed: f32,
    pub phosphor: f32,
    pub glow: f32,
    pub saturation: f32,
    pub shimmer_pass: f32,
    pub shimmer: f32,
    pub transition: f32,
    pub bounce: f32,
    pub auto_level: bool,
    pub auto_release: f32,
    pub noise_floor: f32,
    pub processing: DotScopeProcessing,
}

impl Default for DotScopeTuning {
    fn default() -> Self {
        Self {
            columns: 43,
            rows: 9,
            spacing: 2.6,
            width: 112.0,
            processing_width: 76.0,
            height: 26.0,
            braid_speed: 1.0,
            helix_cycles: 1.6,
            gain: 1.0,
            response: 6.5,
            release: 0.15,
            history_speed: 150.0,
            phosphor: 0.6,
            glow: 1.0,
            saturation: 1.0,
            shimmer_pass: 0.55,
            shimmer: 1.0,
            transition: 0.3,
            bounce: 0.15,
            auto_level: true,
            auto_release: 3.0,
            noise_floor: -60.0,
            processing: DotScopeProcessing::Flow,
        }
    }
}

impl DotScopeTuning {
    /// Computes crisp micro-dot grid dimensions sized cleanly for the given HUD size preset.
    pub fn for_hud_size(size: HudSize) -> Self {
        match size {
            HudSize::Compact => Self {
                columns: 39,
                rows: 9,
                spacing: 2.35,
                width: 98.0,
                processing_width: 70.0,
                height: 24.0,
                ..Self::default()
            },
            HudSize::Normal => Self {
                columns: 43,
                rows: 9,
                spacing: 2.6,
                width: 116.0,
                processing_width: 76.0,
                height: 26.5,
                ..Self::default()
            },
            HudSize::Large => Self {
                columns: 45,
                rows: 9,
                spacing: 2.85,
                width: 134.0,
                processing_width: 90.0,
                height: 30.0,
                ..Self::default()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct DotVoice {
    level: f32,
    reservoir: f32,
    energy: f32,
    kick: f32,
    kick_velocity: f32,
    band: f32,
}

impl DotVoice {
    fn step(&mut self, raw: f32, h: f32) {
        let previous = self.level;
        let time = if raw > self.level { 0.035 } else { 0.095 };
        self.level += (raw - self.level) * (1.0 - (-h / time).exp());
        let rise = ((self.level - previous) / h).max(0.0);
        self.reservoir += (1.75 * self.level * self.level - self.reservoir / 1.8) * h;
        self.energy = 1.0 - (-self.reservoir * 1.45).exp();
        let w = TAU * 1.3;
        let z = 0.22f32;
        self.kick_velocity +=
            (-w * w * self.kick - 2.0 * z * w * self.kick_velocity + 15.0 * rise + 2.2 * self.level)
                * h;
        self.kick += self.kick_velocity * h;
        let band_time = if raw > self.band { 0.025 } else { 0.14 };
        self.band += (raw - self.band) * (1.0 - (-h / band_time).exp());
    }
}

#[derive(Debug, Clone)]
struct DotTrace {
    envelope: f32,
    amplitude: f32,
    amplitude_velocity: f32,
    glow_fast: f32,
    glow_spring: f32,
    glow_spring_velocity: f32,
    glow_slow: f32,
    glow: f32,
    phases: [f32; 4],
    history: Vec<f32>,
    head: usize,
}

impl DotTrace {
    const SPEEDS: [f32; 4] = [0.8, 1.25, 1.85, 2.6];
    const BASE: [f32; 4] = [0.55, 0.42, 0.3, 0.2];

    fn new(phases: [f32; 4]) -> Self {
        Self {
            envelope: 0.0,
            amplitude: 0.0,
            amplitude_velocity: 0.0,
            glow_fast: 0.0,
            glow_spring: 0.0,
            glow_spring_velocity: 0.0,
            glow_slow: 0.0,
            glow: 0.0,
            phases,
            history: vec![0.0; DotScopeSimulation::HISTORY * 5],
            head: 0,
        }
    }

    fn tick(
        &mut self,
        voice: &DotVoice,
        live: f32,
        speed: f32,
        tuning: &DotScopeTuning,
        h: f32,
    ) {
        let env_time = if voice.level > self.envelope {
            0.022
        } else {
            tuning.release
        };
        follow_exp(&mut self.envelope, voice.level, env_time, h);

        let w = TAU * tuning.response;
        let z = 0.52f32;
        self.amplitude_velocity +=
            (-w * w * (self.amplitude - self.envelope) - 2.0 * z * w * self.amplitude_velocity) * h;
        self.amplitude += self.amplitude_velocity * h;

        let g_fast_time = if voice.level > self.glow_fast {
            0.045
        } else {
            0.13
        };
        follow_exp(&mut self.glow_fast, voice.level, g_fast_time, h);

        let gw = TAU * 3.6;
        let gz = 0.5f32;
        self.glow_spring_velocity +=
            (-gw * gw * (self.glow_spring - self.glow_fast) - 2.0 * gz * gw * self.glow_spring_velocity)
                * h;
        self.glow_spring += self.glow_spring_velocity * h;

        let g_slow_time = if voice.level > self.glow_slow {
            0.15
        } else {
            0.7
        };
        follow_exp(&mut self.glow_slow, voice.level, g_slow_time, h);

        let swell = 0.8 * (self.glow_spring - 0.25).max(0.0) + 0.04 * voice.kick.max(-0.5);
        self.glow = (swell.max(0.0) + 0.42 * self.glow_slow + 0.2 * voice.energy).min(1.15) * live;

        let go = 0.6 + 1.1 * (self.envelope * 1.6).min(1.0);
        for (phase, spd) in self.phases.iter_mut().zip(Self::SPEEDS.iter()) {
            *phase = (*phase + h * TAU * *spd * go * speed) % TAU;
        }
        let emphasis = 0.35 + 0.65 * (voice.band / (voice.band + 0.06)).min(2.0);
        let offset = self.head * 5;
        let amp = self.amplitude.max(0.0) * live;
        self.history[offset] = amp;
        for c in 0..4 {
            self.history[offset + 1 + c] = amp * Self::BASE[c] * emphasis;
        }
        self.head = (self.head + 1) % DotScopeSimulation::HISTORY;
    }

    fn past(&self, delay: f32, channel: usize) -> f32 {
        let count = DotScopeSimulation::HISTORY;
        let d = (delay / DotScopeSimulation::STEP_LENGTH).min((count - 2) as f32);
        let i = d.floor() as usize;
        let k = d - i as f32;
        let a = (self.head + 2 * count - 1 - i) % count;
        let b = (a + count - 1) % count;
        self.history[a * 5 + channel] * (1.0 - k) + self.history[b * 5 + channel] * k
    }
}

fn dot_hermite(start: f32, speed: f32, end: f32, t: f32) -> f32 {
    let t = dot_clamp(t, 0.0, 1.0);
    let t2 = t * t;
    let t3 = t2 * t;
    (2.0 * t3 - 3.0 * t2 + 1.0) * start
        + (t3 - 2.0 * t2 + t) * DotScopeSimulation::WIPE * speed
        + (3.0 * t2 - 2.0 * t3) * end
}

fn dot_pass_position(p: f32) -> f32 {
    0.5 - 0.5 * (PI * dot_clamp(p, 0.0, 1.0)).cos()
}

#[derive(Debug, Clone, Copy)]
enum DotWorking {
    Flow { offset: f32, spacing: f32 },
    Pulse { time: f32, period: f32, speed: f32 },
}

impl DotWorking {
    fn light(self, x: f32, half_width: f32) -> f32 {
        match self {
            Self::Flow { offset, spacing } => {
                let d = dot_rem_euclid(x - offset + spacing * 0.5, spacing) - spacing * 0.5;
                dot_bump(d, 7.0)
            }
            Self::Pulse {
                time,
                period,
                speed,
            } => {
                let d = x.abs();
                let mut light = 0.0f32;
                let mut age = dot_rem_euclid(time, period);
                while age * speed < half_width + 12.0 && age <= time + 1e-4 {
                    let radius = age * speed;
                    let fade = dot_smoothstep(0.0, DotScopeSimulation::RING_BIRTH, age)
                        * (1.0 - 0.6 * dot_smoothstep(0.3 * half_width, half_width, radius));
                    light += dot_bump(d - radius, 6.0) * fade;
                    age += period;
                }
                light.min(1.0)
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum DotEnvelope {
    Enter { reach: f32, head: f32, unfold: f32 },
    Process { iron: f32, front: f32, head: f32 },
    Work {
        working: DotWorking,
        head: f32,
        swell: f32,
        half_width: f32,
    },
    Clear {
        front: f32,
        head: f32,
        beam: f32,
        beam_at: f32,
        field: f32,
        working: DotWorking,
        glow: f32,
        swell: f32,
        half_width: f32,
    },
}

#[derive(Debug, Clone, Copy)]
struct DotScan {
    helix: f32,
    decay: f32,
    tail: f32,
    grid: f32,
    envelope: DotEnvelope,
}

impl DotScan {
    fn at(self, x: f32) -> (f32, f32, f32) {
        match self.envelope {
            DotEnvelope::Enter {
                reach,
                head,
                unfold,
            } => {
                let d = x.abs();
                let drawn = unfold
                    * (1.0 - dot_smoothstep((reach - 14.0).max(0.0), reach.max(0.001), d));
                let amplitude = drawn
                    * (1.0
                        - dot_smoothstep(
                            (reach - 22.0).max(0.0),
                            (reach - 3.0).max(0.001),
                            d,
                        ));
                let beam = head * dot_bump(d - reach, 6.0);
                let swell =
                    1.8 * unfold * (head / 2.8) * dot_bump(d - (reach - 14.0).max(0.0), 14.0);
                (amplitude, amplitude + beam, swell)
            }
            DotEnvelope::Process { iron, front, head } => {
                (iron, iron + head * dot_bump(x - front, 5.0), 0.0)
            }
            DotEnvelope::Work {
                working,
                head,
                swell,
                half_width,
            } => {
                let light = working.light(x, half_width);
                (1.0, 1.0 + head * light, swell * light)
            }
            DotEnvelope::Clear {
                front,
                head,
                beam,
                beam_at,
                field,
                working,
                glow,
                swell,
                half_width,
            } => {
                let d = x.abs();
                let keep = field * dot_smoothstep(front - 12.0, front - 2.0, d);
                let light = working.light(x, half_width);
                (
                    keep,
                    keep * (1.0 + glow * light)
                        + head * dot_bump(d - front, 6.0)
                        + beam * dot_bump(x - beam_at, 5.0),
                    keep * swell * light,
                )
            }
        }
    }
}

/// Complete 240 Hz phosphor oscilloscope physics simulation matching `DotScopeSimulation.swift`.
#[derive(Debug, Clone)]
pub struct DotScopeSimulation {
    pub tuning: DotScopeTuning,
    stage: DotScopeStage,
    elapsed: f32,
    speed_at_done: f32,
    done_from: f32,
    flow_offset: f32,
    flow_turn: f32,
    auto: DotScopeAutoLevel,
    level: f32,
    voices: [DotVoice; 2],
    traces: [DotTrace; 2],
    live: f32,
    carrier: f32,
    time: f32,
    steps: u64,
    pending: f32,
    reduce_motion: bool,
    pub columns: usize,
    pub rows: usize,
    head: Vec<f32>,
    tail: Vec<f32>,
    /// Packed `(power, fresh)` for each grid cell (`j * columns + i`).
    pub dots: Vec<[f32; 2]>,
    ys: Vec<f32>,
    brightness: Vec<f32>,
    grid: f32,
    width: DotSpring,
    opacity: DotSpring,
    scale: DotSpring,
    softness: DotSpring,
    cool: DotSpring,
    fail: DotSpring,
}

impl Default for DotScopeSimulation {
    fn default() -> Self {
        Self::new(DotScopeTuning::default())
    }
}

impl DotScopeSimulation {
    const STEP_LENGTH: f32 = 1.0 / 240.0;
    const HISTORY: usize = 512;
    const SAMPLES_PER_COLUMN: usize = 3;
    const SPATIAL: [f32; 4] = [1.4, 2.4, 3.8, 5.6];
    const START_WIDTH: f32 = 30.0;
    const ENTER: f32 = 0.42;
    const WIPE: f32 = 0.3;
    const PASS_INSET: f32 = 9.0;
    const PHOSPHOR_HEAD: f32 = 0.15;
    const BREATH_PERIOD: f32 = 5.5;
    const HIDDEN_SCALE: f32 = 0.9;
    const HIDDEN_SOFTNESS: f32 = 3.0;
    const WORK_HELIX: f32 = 2.6;
    const FLOW_SPACING: f32 = 0.7;
    const CARRIER_REST: f32 = 0.14;
    const RING_BIRTH: f32 = 0.15;
    const BEAM_FADE: f32 = 0.14;

    pub fn new(tuning: DotScopeTuning) -> Self {
        let mut sim = Self {
            tuning,
            stage: DotScopeStage::Recording,
            elapsed: 0.0,
            speed_at_done: 0.0,
            done_from: 0.0,
            flow_offset: 0.0,
            flow_turn: 0.0,
            auto: DotScopeAutoLevel::default(),
            level: 0.0,
            voices: [DotVoice::default(), DotVoice::default()],
            traces: [
                DotTrace::new([0.1, 1.7, 3.3, 4.6]),
                DotTrace::new([2.4, 0.6, 5.1, 1.9]),
            ],
            live: 0.0,
            carrier: 0.0,
            time: 0.0,
            steps: 0,
            pending: 0.0,
            reduce_motion: false,
            columns: 0,
            rows: 0,
            head: Vec::new(),
            tail: Vec::new(),
            dots: Vec::new(),
            ys: Vec::new(),
            brightness: Vec::new(),
            grid: 0.0,
            width: DotSpring::at(Self::START_WIDTH),
            opacity: DotSpring::at(0.0),
            scale: DotSpring::at(Self::HIDDEN_SCALE),
            softness: DotSpring::at(Self::HIDDEN_SOFTNESS),
            cool: DotSpring::at(0.0),
            fail: DotSpring::at(0.0),
        };
        sim.resize();
        sim
    }

    pub fn restart(&mut self, reduce_motion: bool) {
        let auto = self.auto;
        let tuning = self.tuning;
        *self = Self::new(tuning);
        self.auto = auto;
        if reduce_motion {
            self.scale.jump(1.0);
            self.softness.jump(0.0);
            self.width.jump(tuning.width);
        }
    }

    pub fn tune(&mut self, tuning: DotScopeTuning) {
        self.tuning = tuning;
        self.resize();
    }

    fn resize(&mut self) {
        let columns = self.tuning.columns.clamp(11, 96);
        let rows = self.tuning.rows.clamp(3, 15);
        if columns == self.columns && rows == self.rows {
            return;
        }
        self.columns = columns;
        self.rows = rows;
        let count = columns * rows;
        let samples = (columns - 1) * Self::SAMPLES_PER_COLUMN + 1;
        self.head = vec![0.0; 2 * count];
        self.tail = vec![0.0; 2 * count];
        self.dots = vec![[0.0, 0.0]; count];
        self.ys = vec![0.0; 2 * samples];
        self.brightness = vec![0.0; 2 * samples];
    }

    pub fn pose(&self) -> DotScopePose {
        DotScopePose {
            width: self.width.x.max(self.tuning.height),
            height: self.tuning.height,
            opacity: dot_clamp(self.opacity.x, 0.0, 1.0),
            scale: self.scale.x.max(0.01),
            softness: dot_clamp(self.softness.x, 0.0, Self::HIDDEN_SOFTNESS),
            cool: dot_clamp(self.cool.x, 0.0, 1.0),
            fail: dot_clamp(self.fail.x, 0.0, 1.0),
            glow: (self.traces[0].glow + self.traces[1].glow) * 0.5 * self.tuning.glow,
            grid: self.grid,
            live: self.live,
        }
    }

    pub fn settled(&self) -> bool {
        self.opacity.target == 0.0 && self.opacity.x < 0.002
    }

    pub fn advance(&mut self, dt: f32, frame: DotScopeFrame) {
        if frame.stage != self.stage {
            if frame.stage == DotScopeStage::Done {
                self.arm_done();
            }
            if frame.stage == DotScopeStage::Processing {
                self.flow_offset = -self.width.x * 0.5 - 4.0;
            }
            self.stage = frame.stage;
            self.elapsed = 0.0;
        }
        self.reduce_motion = frame.reduce_motion;
        self.pending += dot_clamp(dt, 0.0, 0.25);
        while self.pending >= Self::STEP_LENGTH {
            self.pending -= Self::STEP_LENGTH;
            self.step(frame);
        }
    }

    /// Deterministically populates `DotScopeSimulation` for static preview sheets.
    pub fn seed_preview(&mut self, time_s: f32, stage: DotScopeStage, hud_size: HudSize) {
        self.tune(DotScopeTuning::for_hud_size(hud_size));
        self.restart(false);
        let end_t = 0.99 + (time_s - 0.72).clamp(-0.22, 0.23);
        let n = 60usize;
        for i in 0..n {
            let t = (end_t - (n - 1 - i) as f32 / 60.0).max(0.0);
            self.advance(
                1.0 / 60.0,
                DotScopeFrame {
                    stage: DotScopeStage::Recording,
                    visible: true,
                    loudness: demo_loudness(t),
                    reduce_motion: false,
                },
            );
        }
        match stage {
            DotScopeStage::Recording => {}
            DotScopeStage::Processing => {
                for _ in 0..24 {
                    self.advance(
                        1.0 / 60.0,
                        DotScopeFrame {
                            stage: DotScopeStage::Processing,
                            visible: true,
                            loudness: -120.0,
                            reduce_motion: false,
                        },
                    );
                }
            }
            DotScopeStage::Done => {
                for _ in 0..18 {
                    self.advance(
                        1.0 / 60.0,
                        DotScopeFrame {
                            stage: DotScopeStage::Processing,
                            visible: true,
                            loudness: -120.0,
                            reduce_motion: false,
                        },
                    );
                }
                for _ in 0..6 {
                    self.advance(
                        1.0 / 60.0,
                        DotScopeFrame {
                            stage: DotScopeStage::Done,
                            visible: true,
                            loudness: -120.0,
                            reduce_motion: false,
                        },
                    );
                }
            }
            DotScopeStage::Failed => {
                for _ in 0..16 {
                    self.advance(
                        1.0 / 60.0,
                        DotScopeFrame {
                            stage: DotScopeStage::Failed,
                            visible: true,
                            loudness: -120.0,
                            reduce_motion: false,
                        },
                    );
                }
            }
        }
    }

    fn step(&mut self, frame: DotScopeFrame) {
        let h = Self::STEP_LENGTH;
        let tuning = self.tuning;
        let recording = self.stage == DotScopeStage::Recording && frame.visible;
        let level = if recording {
            self.level = if tuning.auto_level {
                self.auto
                    .step(frame.loudness, h, tuning.auto_release, tuning.noise_floor)
            } else {
                ((frame.loudness + 40.0) / 30.0).clamp(0.0, 1.0)
            };
            dot_clamp(self.level * tuning.gain, 0.0, 1.0)
        } else {
            self.level = 0.0;
            0.0
        };

        self.voices[0].step(level, h);
        self.voices[1].step(level * 0.85, h);
        let live_target = if recording { 1.0 } else { 0.0 };
        self.live += (live_target - self.live) * (1.0 - (-h / 0.55).exp());
        let speed = if frame.reduce_motion {
            0.0
        } else {
            tuning.braid_speed
        };
        for k in 0..2 {
            self.traces[k].tick(&self.voices[k], self.live, speed, &tuning, h);
        }

        let energy = self.voices[0].energy.max(self.voices[1].energy);
        let working = matches!(
            self.stage,
            DotScopeStage::Processing | DotScopeStage::Done
        );
        let flowing = working && tuning.processing == DotScopeProcessing::Flow;
        self.flow_turn +=
            ((if flowing { 1.0 } else { 0.0 }) - self.flow_turn) * (1.0 - (-h / 0.25).exp());
        let flow_speed = self.flow_speed();
        if working {
            self.flow_offset += flow_speed * h;
        }
        let rest = Self::CARRIER_REST + 0.22 * energy;
        let turn = rest + (self.flow_turn_hz() - rest) * self.flow_turn;
        self.carrier = (self.carrier + h * TAU * turn * speed) % TAU;

        let target_width = match self.stage {
            DotScopeStage::Recording => tuning.width,
            DotScopeStage::Processing | DotScopeStage::Done => tuning.processing_width,
            DotScopeStage::Failed => self.width.target,
        };
        let cool_target = if working { 1.0 } else { 0.0 };
        let fail_target = if self.stage == DotScopeStage::Failed {
            1.0
        } else {
            0.0
        };
        let shown = if frame.visible { 1.0 } else { 0.0 };
        let fade = DotSpringSpec::new(tuning.transition, 0.0);
        let bouncy = DotSpringSpec::new(tuning.transition, tuning.bounce);
        if frame.reduce_motion {
            self.width.jump(target_width);
            self.scale.jump(1.0);
            self.softness.jump(0.0);
            self.opacity.step_to(shown, DotSpringSpec::REDUCED_FADE, h);
            self.cool
                .step_to(cool_target, DotSpringSpec::REDUCED_FADE, h);
            self.fail
                .step_to(fail_target, DotSpringSpec::REDUCED_FADE, h);
        } else {
            self.width.step_to(target_width, bouncy, h);
            self.opacity.step_to(shown, fade, h);
            self.scale.step_to(
                if frame.visible {
                    1.0
                } else {
                    Self::HIDDEN_SCALE
                },
                bouncy,
                h,
            );
            self.softness.step_to(
                if frame.visible {
                    0.0
                } else {
                    Self::HIDDEN_SOFTNESS
                },
                fade,
                h,
            );
            self.cool.step_to(cool_target, fade, h);
            self.fail.step_to(fail_target, fade, h);
        }

        self.elapsed += h;
        self.time += h;
        self.steps += 1;
        if self.steps.is_multiple_of(2) {
            self.beam(2.0 * h);
        }
    }

    fn work_period(&self) -> f32 {
        2.0 * self.tuning.shimmer_pass.max(0.05)
    }

    fn flow_spacing_width(&self) -> f32 {
        Self::FLOW_SPACING * self.tuning.processing_width
    }

    fn flow_speed(&self) -> f32 {
        self.flow_spacing_width() / self.work_period()
    }

    fn flow_turn_hz(&self) -> f32 {
        self.flow_speed() * self.tuning.helix_cycles / self.width.x.max(1.0)
    }

    fn pulse_speed(&self) -> f32 {
        (self.tuning.processing_width * 0.5 + 12.0) / (1.4 * self.work_period())
    }

    fn working(&self, time: f32) -> DotWorking {
        match self.tuning.processing {
            DotScopeProcessing::Pulse => DotWorking::Pulse {
                time,
                period: self.work_period(),
                speed: self.pulse_speed(),
            },
            DotScopeProcessing::Sweep | DotScopeProcessing::Flow => DotWorking::Flow {
                offset: self.flow_offset,
                spacing: self.flow_spacing_width(),
            },
        }
    }

    fn arm_done(&mut self) {
        self.speed_at_done = 1.5 * self.pulse_speed();
        self.done_from = if self.stage == DotScopeStage::Processing {
            self.elapsed
        } else {
            0.0
        };
    }

    fn process_head(&self, elapsed: f32) -> f32 {
        let pass = self.tuning.shimmer_pass.max(0.05);
        (2.2 + (PI * (elapsed / pass + 0.5)).sin().abs())
            * dot_smoothstep(0.0, 0.14, elapsed)
            * self.tuning.shimmer
    }

    fn process_front(&self, elapsed: f32, width: f32) -> f32 {
        let pass = self.tuning.shimmer_pass.max(0.05);
        let position = 0.5 - 0.5 * (PI * (elapsed / pass + 0.5)).cos();
        -width * 0.5 + Self::PASS_INSET + (width - 2.0 * Self::PASS_INSET) * position
    }

    fn scan(&self, width: f32) -> DotScan {
        let e = self.elapsed;
        let still = |helix: f32| DotScan {
            helix,
            decay: 1.0,
            tail: 1.0,
            grid: 1.0,
            envelope: DotEnvelope::Enter {
                reach: 1e4,
                head: 0.0,
                unfold: 1.0,
            },
        };
        if self.stage == DotScopeStage::Failed || self.reduce_motion {
            return still(1.0);
        }
        match self.stage {
            DotScopeStage::Recording => DotScan {
                helix: 1.0,
                decay: 1.0,
                tail: 1.0,
                grid: (e / 0.3).min(1.0),
                envelope: DotEnvelope::Enter {
                    reach: (width * 0.5 + 12.0) * dot_pass_position(e / Self::ENTER),
                    head: 2.8 * (1.0 - dot_smoothstep(0.08, Self::ENTER, e)),
                    unfold: dot_smoothstep(0.0, 0.1, e),
                },
            },
            DotScopeStage::Processing
                if self.tuning.processing != DotScopeProcessing::Sweep =>
            {
                let enter = dot_smoothstep(0.0, 0.35, e);
                DotScan {
                    helix: 1.0 + (Self::WORK_HELIX - 1.0) * enter,
                    decay: 1.0,
                    tail: 1.0,
                    grid: 1.0,
                    envelope: DotEnvelope::Work {
                        working: self.working(e),
                        head: 2.5 * dot_smoothstep(0.05, 0.3, e) * self.tuning.shimmer,
                        swell: 0.9 * enter,
                        half_width: width * 0.5,
                    },
                }
            }
            DotScopeStage::Done => {
                let target = width * 0.5 + 8.0;
                let front = dot_hermite(0.0, self.speed_at_done, target, e / Self::WIPE);
                let sweep = self.tuning.processing == DotScopeProcessing::Sweep;
                let beam = if sweep && self.done_from > 0.0 {
                    self.process_head(self.done_from + e)
                        * (1.0 - dot_smoothstep(0.0, Self::BEAM_FADE, e))
                } else {
                    0.0
                };
                DotScan {
                    helix: if sweep { 0.0 } else { Self::WORK_HELIX },
                    decay: 1.0 - 0.6 * dot_smoothstep(0.0, 0.12, e),
                    tail: 1.0 - dot_smoothstep(0.0, 0.15, e),
                    grid: 1.0 - dot_smoothstep(0.2, 0.4, e),
                    envelope: DotEnvelope::Clear {
                        front,
                        head: 2.8
                            * dot_smoothstep(0.0, 0.04, e)
                            * (1.0 - dot_smoothstep(0.22, 0.32, e)),
                        beam,
                        beam_at: self.process_front(self.done_from + e, width),
                        field: if sweep { 0.0 } else { 1.0 },
                        working: self.working(self.done_from + e),
                        glow: (if sweep { 0.0 } else { 2.5 })
                            * self.tuning.shimmer
                            * (1.0 - dot_smoothstep(0.0, 0.18, e)),
                        swell: 0.9,
                        half_width: width * 0.5,
                    },
                }
            }
            DotScopeStage::Processing | DotScopeStage::Failed => {
                let iron = 1.0 - dot_smoothstep(0.0, 0.28, e);
                let head = self.process_head(e);
                DotScan {
                    helix: iron,
                    decay: 1.0,
                    tail: 1.0,
                    grid: 1.0,
                    envelope: DotEnvelope::Process {
                        iron,
                        front: self.process_front(e, width),
                        head,
                    },
                }
            }
        }
    }

    fn beam(&mut self, hb: f32) {
        let columns = self.columns;
        let rows = self.rows;
        let sub = Self::SAMPLES_PER_COLUMN;
        let samples = (columns - 1) * sub + 1;
        let pitch = self.tuning.spacing;
        let width = self.width.x.max(self.tuning.height);
        let scan = self.scan(width);
        self.grid = scan.grid;
        let mid = (rows as f32 - 1.0) * 0.5;
        let half = (mid - 0.55).max(0.5);
        let breath = if self.reduce_motion {
            0.5
        } else {
            0.5 + 0.5 * (self.time * TAU / Self::BREATH_PERIOD).sin()
        };
        let rest = (0.55 + 0.35 * breath) * (0.4 + 0.6 * self.live) * scan.helix;
        let half_width = width * 0.5;
        let helix_cycles = self.tuning.helix_cycles;
        let history_speed = self.tuning.history_speed;

        for k in 0..2 {
            let trace = &self.traces[k];
            let sign = if k == 0 { 1.0 } else { -1.0 };
            let base = k * samples;
            for s in 0..samples {
                let x = (s as f32 / sub as f32 - (columns as f32 - 1.0) * 0.5) * pitch;
                if x.abs() > half_width {
                    self.ys[base + s] = mid;
                    self.brightness[base + s] = 0.0;
                    continue;
                }
                let (amplitude, bright, swell) = scan.at(x);
                let own = x.abs();
                let xn = (x + half_width) / width.max(1.0);
                let ends = dot_smoothstep(-half_width + 3.0, -half_width + 17.0, x)
                    .min(dot_smoothstep(-half_width + 3.0, -half_width + 17.0, -x));
                let reach = 1.0 - 0.8 * dot_smoothstep(14.0, half_width.max(15.0), own);
                let delay = own / history_speed;
                let a = trace.past(delay, 0);
                let mut spread = 0.0f32;
                for c in 0..4 {
                    spread += trace.past(delay, 1 + c)
                        * (TAU * Self::SPATIAL[c] * xn - trace.phases[c]).sin();
                }
                let helix = (rest + swell + half * 0.55 * a * reach)
                    * (TAU * helix_cycles * xn - self.carrier).sin();
                let y = half * ((helix + half * 0.7 * spread * reach) / half).tanh() * ends * amplitude;
                self.ys[base + s] = mid - sign * y;
                let spatial = (0.3 + 0.7 * (a * 1.8).min(1.0)) * (0.45 + 0.55 * ends);
                self.brightness[base + s] = spatial * amplitude + 0.36 * (bright - amplitude).max(0.0);
            }
            for s in 0..samples {
                let hi = (s + 1).min(samples - 1);
                let lo = s.saturating_sub(1);
                let slope = (self.ys[base + hi] - self.ys[base + lo]) * sub as f32 * 0.5;
                self.brightness[base + s] *=
                    1.0 - 0.55 + 0.55 / (1.0 + 0.22 * slope * slope).sqrt();
            }
        }

        let head_keep = (-hb / (Self::PHOSPHOR_HEAD * scan.decay).max(1e-4)).exp();
        let tail_keep = (-hb / (self.tuning.phosphor * scan.decay).max(1e-4)).exp();
        let dx = 1.0 / sub as f32;
        let count = columns * rows;

        for i in 0..columns {
            let s0 = i.saturating_sub(3) * sub;
            let s1 = ((i + 3) * sub).min(samples - 1);
            for j in 0..rows {
                let n = j * columns + i;
                let mut now = 0.0f32;
                let mut total = 0.0f32;
                let mut lit = [0.0f32; 2];
                for (k, lit_slot) in lit.iter_mut().enumerate() {
                    let base = k * samples;
                    let mut best = f32::MAX;
                    let mut nearest = i * sub;
                    for s in s0..s1 {
                        let ay = self.ys[base + s];
                        let dy = self.ys[base + s + 1] - ay;
                        let px = i as f32 - s as f32 * dx;
                        let py = j as f32 - ay;
                        let t = dot_clamp((px * dx + py * dy) / (dx * dx + dy * dy), 0.0, 1.0);
                        let ex = px - t * dx;
                        let ey = py - t * dy;
                        let d2 = ex * ex + ey * ey;
                        if d2 < best {
                            best = d2;
                            nearest = s;
                        }
                    }
                    let lightness = self.brightness[base + nearest];
                    let on_beam = (-best / 0.25).exp();
                    let instant = (on_beam + 0.5 * (-best.sqrt() / 0.8).exp()).min(1.2) * lightness;
                    let core = on_beam * lightness;
                    let index = k * count + n;
                    self.head[index] = (self.head[index] * head_keep).max(core);
                    self.tail[index] = (self.tail[index] * tail_keep).max(core);
                    let light = instant
                        .max(self.head[index])
                        .max(0.55 * scan.tail * self.tail[index]);
                    *lit_slot = light;
                    now += instant;
                    total += light;
                }
                let power = 1.0 - (1.0 - lit[0].min(1.0)) * (1.0 - lit[1].min(1.0));
                self.dots[n] = [dot_clamp(power, 0.0, 1.0), (now / total.max(1e-4)).min(1.0)];
            }
        }
    }
}

struct Palette {
    base: [f32; 3],
    core: [f32; 3],
}

fn dot_scope_palette(
    dark: bool,
    pose: &DotScopePose,
    saturation: f32,
    accent: AccentColor,
) -> Palette {
    let (mut you, mut you_core, agent, agent_core, coral, coral_core) = if dark {
        (
            [0.86, 0.83, 0.77],
            [0.98, 0.96, 0.92],
            [0.70, 0.78, 0.90],
            [0.92, 0.95, 1.0],
            [1.0, 0.38, 0.31],
            [1.0, 0.66, 0.60],
        )
    } else {
        (
            [0.36, 0.29, 0.20],
            [0.18, 0.13, 0.08],
            [0.24, 0.33, 0.48],
            [0.12, 0.19, 0.32],
            [0.90, 0.27, 0.21],
            [0.70, 0.18, 0.13],
        )
    };

    // Keep authentic macOS warm-ivory phosphor for default Sky; delicately tint for custom accents.
    if accent != AccentColor::Sky {
        let (ar, ag, ab) = accent.rgb();
        let acc = [ar as f32 / 255.0, ag as f32 / 255.0, ab as f32 / 255.0];
        you = dot_mix3(you, acc, 0.28);
        you_core = dot_mix3(you_core, acc, 0.12);
    }

    let base = dot_mix3(dot_mix3(you, agent, pose.cool), coral, pose.fail);
    let core = dot_mix3(dot_mix3(you_core, agent_core, pose.cool), coral_core, pose.fail);
    Palette {
        base: dot_saturate(base, saturation),
        core: dot_saturate(core, saturation),
    }
}

fn rounded_box_sdf(px: f32, py: f32, hx: f32, hy: f32, radius: f32) -> f32 {
    let qx = px.abs() - hx + radius;
    let qy = py.abs() - hy + radius;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - radius
}

fn coverage(distance: f32, softness: f32) -> f32 {
    dot_smoothstep(softness, -softness, distance)
}

fn composite_rgb(dst: &mut [f32; 4], color: [f32; 3], alpha_in: f32) {
    let alpha = alpha_in.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let inv = 1.0 - alpha;
    dst[0] = color[0] * alpha + dst[0] * inv;
    dst[1] = color[1] * alpha + dst[1] * inv;
    dst[2] = color[2] * alpha + dst[2] * inv;
    dst[3] = alpha + dst[3] * inv;
}

#[derive(Clone, Copy, Default)]
struct PreparedDot {
    active: bool,
    cx: f32,
    cy: f32,
    dot_r: f32,
    dot_outer_sq: f32,
    halo_r: f32,
    halo_outer_sq: f32,
    alpha_masked: f32,
    halo_alpha_masked: f32,
    color: [f32; 3],
}

thread_local! {
    static PREPARED_DOTS: RefCell<Vec<PreparedDot>> = const { RefCell::new(Vec::new()) };
}

/// Renders `sim` pixel-accurately into `(rect_x, rect_y, rect_w, rect_h)` (logical DIPs)
/// mirroring `DotScopeShaderSource.swift`.
#[allow(clippy::too_many_arguments)]
pub fn draw_dot_scope(
    pixmap: &mut Pixmap,
    sim: &DotScopeSimulation,
    accent: AccentColor,
    is_light_glass: bool,
    rect_x: f32,
    rect_y: f32,
    rect_w: f32,
    rect_h: f32,
    alpha_scale: f32,
    dpi_scale: f32,
) {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
    let pose = sim.pose();
    let master_alpha = (alpha_scale * pose.opacity).clamp(0.0, 1.0);
    if master_alpha <= 0.015 || rect_w <= 6.0 || rect_h <= 6.0 || sim.columns == 0 || sim.rows == 0
    {
        return;
    }

    let dark = !is_light_glass;
    let pal = dot_scope_palette(dark, &pose, sim.tuning.saturation, accent);

    let cx = rect_x + rect_w * 0.5;
    let cy = rect_y + rect_h * 0.5;
    let half_w = (pose.width * 0.5).min(rect_w * 0.5).max(4.0);
    let half_h = (pose.height * 0.5).min(rect_h * 0.5).max(4.0);
    let radius = half_h;

    let pose_scale = pose.scale.max(0.01);
    let inv_pose_scale = 1.0 / pose_scale;
    let eff_scale = scale * pose_scale;
    let pixel = 1.0 / eff_scale;
    let aa = pixel * 0.75 + pose.softness.max(0.0) * 0.72;

    let pitch = sim.tuning.spacing;
    let inv_pitch = 1.0 / pitch;
    let cols = sim.columns as i32;
    let rows = sim.rows as i32;
    let center_offset_x = (cols as f32 - 1.0) * 0.5;
    let center_offset_y = (rows as f32 - 1.0) * 0.5;
    let unlit = if dark { 0.07 } else { 0.085 };
    let full = if dark { 0.96 } else { 1.0 };
    let curve = if dark { 0.9 } else { 0.75 };
    let presence = 0.5 + 0.5 * pose.live.max(pose.cool);

    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let x0 = ((cx - half_w * pose_scale - aa - 2.0) * scale)
        .floor()
        .max(0.0) as i32;
    let x1 = ((cx + half_w * pose_scale + aa + 2.0) * scale)
        .ceil()
        .min(pw as f32) as i32;
    let y0 = ((cy - half_h * pose_scale - aa - 2.0) * scale)
        .floor()
        .max(0.0) as i32;
    let y1 = ((cy + half_h * pose_scale + aa + 2.0) * scale)
        .ceil()
        .min(ph as f32) as i32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let glow_active = pose.glow > 0.01;
    let glow_reach = 34.0 + 20.0 * pose.glow;
    let glow_inv_reach = 1.0 / glow_reach;
    let glow_strength = (if dark { 0.30 } else { 0.19 }) * 0.55 * pose.glow.min(1.0);
    let glow_middle = dot_mix3(pal.base, pal.core, 0.5);

    let pixels = pixmap.pixels_mut();
    let dots = &sim.dots;
    let total_dots = (cols * rows) as usize;

    PREPARED_DOTS.with(|cell| {
        let mut prepared = cell.borrow_mut();
        prepared.clear();
        prepared.resize(total_dots, PreparedDot::default());

        for j in 0..rows {
            let center_y = (j as f32 - center_offset_y) * pitch;
            let row_frac = (center_y.abs() / half_h).clamp(0.0, 1.0);
            let floor_alpha =
                unlit * (1.0 - 0.7 * dot_smoothstep(0.35, 0.95, row_frac)) * presence * pose.grid;
            for i in 0..cols {
                let idx = (j * cols + i) as usize;
                let center_x = (i as f32 - center_offset_x) * pitch;
                let cap = -rounded_box_sdf(center_x, center_y, half_w, half_h, radius);
                let mask = dot_smoothstep(1.4, 4.6, cap);
                if mask <= 0.0 {
                    continue;
                }
                let val = dots[idx];
                let power = val[0].max(1e-5);
                let fresh = val[1];
                let alpha =
                    floor_alpha + (full - floor_alpha) * power.powf(curve * dot_lerp(1.4, 1.0, fresh));
                let dot_r = (0.25 + 0.17 * power.powf(0.6))
                    * dot_lerp(
                        1.0,
                        dot_lerp(0.82, 1.0, fresh),
                        dot_smoothstep(0.03, 0.2, power),
                    )
                    * pitch;
                let core_mix =
                    (power * power * 1.1).clamp(0.0, 0.9) * dot_lerp(0.3, 1.0, fresh);
                let color = dot_mix3(pal.base, pal.core, core_mix);
                let halo_alpha_masked = if power > 0.05 {
                    0.132 * power * power * mask
                } else {
                    0.0
                };
                let halo_r = dot_r * 2.0;
                let dot_outer = dot_r + aa;
                let halo_outer = halo_r + aa;
                prepared[idx] = PreparedDot {
                    active: true,
                    cx: center_x,
                    cy: center_y,
                    dot_r,
                    dot_outer_sq: dot_outer * dot_outer,
                    halo_r,
                    halo_outer_sq: halo_outer * halo_outer,
                    alpha_masked: alpha * mask,
                    halo_alpha_masked,
                    color,
                };
            }
        }

        let inv_scale = 1.0 / scale;
        for py_i in y0..y1 {
            let log_y = (py_i as f32 + 0.5) * inv_scale;
            let point_y = (log_y - cy) * inv_pose_scale;
            let py_f = py_i as f32;
            let row_offset = py_i as usize * pw as usize;
            let j0 = (point_y * inv_pitch + center_offset_y).round() as i32;
            let j_min = (j0 - 1).max(0);
            let j_max = (j0 + 1).min(rows - 1);

            for px_i in x0..x1 {
                let log_x = (px_i as f32 + 0.5) * inv_scale;
                let point_x = (log_x - cx) * inv_pose_scale;

                let dist = rounded_box_sdf(point_x, point_y, half_w, half_h, radius);
                let shape = coverage(dist, aa);
                if shape <= 0.002 {
                    continue;
                }

                let mut accum = [0.0f32; 4];

                if glow_active {
                    let t = ((point_x * point_x + point_y * point_y).sqrt() * glow_inv_reach)
                        .clamp(0.0, 1.0);
                    let g_col = dot_mix3(glow_middle, pal.base, t);
                    composite_rgb(&mut accum, g_col, glow_strength * (1.0 - t) * shape);
                }

                let i0 = (point_x * inv_pitch + center_offset_x).round() as i32;
                let i_min = (i0 - 1).max(0);
                let i_max = (i0 + 1).min(cols - 1);

                for j in j_min..=j_max {
                    let base_j = (j * cols) as usize;
                    for i in i_min..=i_max {
                        let d = &prepared[base_j + i as usize];
                        if !d.active {
                            continue;
                        }
                        let dx = point_x - d.cx;
                        let dy = point_y - d.cy;
                        let d2 = dx * dx + dy * dy;
                        let max_sq = if d.halo_alpha_masked > 0.0 {
                            d.halo_outer_sq
                        } else {
                            d.dot_outer_sq
                        };
                        if d2 >= max_sq {
                            continue;
                        }
                        let from_center = d2.sqrt();
                        if d.halo_alpha_masked > 0.0 {
                            composite_rgb(
                                &mut accum,
                                d.color,
                                d.halo_alpha_masked * shape * coverage(from_center - d.halo_r, aa),
                            );
                        }
                        if d2 < d.dot_outer_sq {
                            composite_rgb(
                                &mut accum,
                                d.color,
                                d.alpha_masked * shape * coverage(from_center - d.dot_r, aa),
                            );
                        }
                    }
                }

                let src_a = (accum[3] * master_alpha).clamp(0.0, 1.0);
                if src_a <= 0.002 {
                    continue;
                }

                let px_f = px_i as f32;
                let n1 = (52.982_918_f32 * (px_f * 0.06711056 + py_f * 0.00583715).fract()).fract();
                let n2 = (52.982_918_f32
                    * ((px_f + 17.0) * 0.06711056 + (py_f + 31.0) * 0.00583715).fract())
                .fract();
                let dither = ((n1 - n2) / 255.0) * src_a;

                let src_r = (accum[0] * master_alpha + dither).clamp(0.0, src_a);
                let src_g = (accum[1] * master_alpha + dither).clamp(0.0, src_a);
                let src_b = (accum[2] * master_alpha + dither).clamp(0.0, src_a);

                let idx = row_offset + px_i as usize;
                let dst = pixels[idx];
                let inv = 1.0 - src_a;
                let dr = dst.red() as f32 / 255.0;
                let dg = dst.green() as f32 / 255.0;
                let db = dst.blue() as f32 / 255.0;
                let da = dst.alpha() as f32 / 255.0;

                let out_a = ((src_a + da * inv) * 255.0).round().clamp(0.0, 255.0) as u8;
                let out_r = ((src_r + dr * inv) * 255.0).round().clamp(0.0, out_a as f32) as u8;
                let out_g = ((src_g + dg * inv) * 255.0).round().clamp(0.0, out_a as f32) as u8;
                let out_b = ((src_b + db * inv) * 255.0).round().clamp(0.0, out_a as f32) as u8;
                if let Some(c) = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a) {
                    pixels[idx] = c;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_level_adapts_room_and_peak_within_bounds() {
        let mut auto = DotScopeAutoLevel::default();
        for _ in 0..120 {
            let quiet = auto.step(-65.0, 1.0 / 60.0, 3.0, -60.0);
            assert!((0.0..=1.0).contains(&quiet));
        }
        let room_after_quiet = auto.room;
        assert!(room_after_quiet < -55.0);

        let loud = auto.step(-20.0, 0.04, 3.0, -60.0);
        assert!(loud > 0.5, "loud speech should drive auto-level > 0.5, got {loud}");
        assert!(auto.peak > -30.0);
    }

    #[test]
    fn dot_scope_simulation_and_renderer_work_across_all_stages() {
        let mut sim = DotScopeSimulation::new(DotScopeTuning::for_hud_size(HudSize::Normal));
        for i in 0..45 {
            let t = i as f32 / 60.0;
            sim.advance(
                1.0 / 60.0,
                DotScopeFrame {
                    stage: DotScopeStage::Recording,
                    visible: true,
                    loudness: demo_loudness(t),
                    reduce_motion: false,
                },
            );
        }
        assert!(sim.pose().opacity > 0.8);
        assert!(sim.dots.iter().any(|d| d[0] > 0.3));

        for (stage, dark) in [
            (DotScopeStage::Recording, false),
            (DotScopeStage::Processing, false),
            (DotScopeStage::Done, true),
            (DotScopeStage::Failed, false),
        ] {
            let mut seeded = DotScopeSimulation::default();
            seeded.seed_preview(0.75, stage, HudSize::Normal);
            let mut pm = Pixmap::new(160, 48).unwrap();
            draw_dot_scope(
                &mut pm,
                &seeded,
                AccentColor::Sky,
                dark,
                16.0,
                6.0,
                125.0,
                36.0,
                1.0,
                1.0,
            );
            let lit_px = pm.pixels().iter().filter(|p| p.alpha() > 25).count();
            assert!(lit_px > 200, "stage {stage:?} rendered only {lit_px} pixels");
        }
    }
}
