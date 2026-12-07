//! Authentic macOS `TelegramMessenger/Dictator` word-flight, motion-smear,
//! electric lightning strike, and glyph-dust dissolution overlay ported from
//! `DictationFlight.swift`, `DictationLightning.swift`, and `DictationFlightOverlay.swift`.

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::mem::size_of;
use std::sync::Once;
use std::time::{Duration, Instant};

use dictator_protocol::AccentColor;
use fontdue::Font;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, Mask, Paint, PathBuilder, Pixmap,
    PixmapPaint, Point, PremultipliedColorU8, RadialGradient, SpreadMode, Transform,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    MonitorFromPoint, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, HDC, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, RegisterClassExW,
    SetWindowPos, ShowWindow, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST,
    MA_NOACTIVATE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_MOUSEACTIVATE,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::renderer::{cached_semibold_font, cached_system_font, measure_text_width};
use crate::waveform::rounded_rect_path;
use crate::window::{swizzle_rgba_to_bgra, DibCache};

const FLIGHT_CLASS_NAME: PCWSTR = w!("DictatorFlightOverlayWindow");

pub const FLIGHT_STAGGER_S: f32 = 0.04;
pub const FLIGHT_MAX_WORDS: usize = 8;
pub const FLIGHT_HANDOFF_S: f32 = 0.11;
pub const FLIGHT_LANDING_SHARE: f32 = 0.92;

const LIGHTNING_STEP_S: f32 = 1.0 / 60.0;
const LIGHTNING_STEPS: usize = 14;
const LIGHTNING_LIFE_S: f32 = LIGHTNING_STEPS as f32 * LIGHTNING_STEP_S;
const LIGHTNING_DEPTH: usize = 2;
const ACROSS_SHARE: f32 = 0.22;
const ARC_SHARE: f32 = 0.46;
const BLINK_STEPS: [f32; 5] = [1.0, 0.3, 0.65, 0.15, 0.0];
const SMEAR: [(f32, f32); 5] = [
    (0.0025, 0.34),
    (0.0050, 0.26),
    (0.0075, 0.18),
    (0.0100, 0.11),
    (0.0125, 0.06),
];
const DUST_STEPS: usize = 18;
const MAX_ACTIVE_WORDS: usize = 16;

const ICE_STOPS: [(f32, f32, f32); 4] = [
    (0.36, 0.60, 0.98),
    (0.56, 0.74, 1.00),
    (0.78, 0.88, 1.00),
    (0.96, 0.98, 1.00),
];

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let span = b - a;
    if span.abs() < 1e-6 {
        return if x >= b { 1.0 } else { 0.0 };
    }
    let t = ((x - a) / span).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hypot(dx: f32, dy: f32) -> f32 {
    (dx * dx + dy * dy).sqrt()
}

/// Deterministic PRNG matching macOS `DictationFlightPath.random`.
pub fn flight_random(seed: i64, a: f32, b: f32) -> f32 {
    let v = ((seed as f64 * 78.233 + 1.7).sin() * 43_758.545).fract().abs() as f32;
    lerp(a, b, v)
}

/// Maps speech loudness (`dBFS`) to normalized flight intensity in `0.12..=0.92`.
pub fn flight_intensity(dbfs: f32) -> f32 {
    ((dbfs + 50.0) / 35.0).clamp(0.0, 1.0) * 0.8 + 0.12
}

/// Computes snappy distance-based flight duration matching macOS `DictationFlightPath.duration`.
pub fn flight_duration(distance_logical: f32, intensity: f32) -> f32 {
    let i = intensity.clamp(0.0, 1.0);
    (distance_logical / lerp(760.0, 2200.0, i)).clamp(0.22, 0.70)
}

/// Splits text into pieces preserving leading whitespace on each word (`DictationFlight.pieces`).
pub fn split_flight_pieces(text: &str) -> Vec<String> {
    let mut pieces: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if in_word {
                pieces.push(std::mem::take(&mut current));
                in_word = false;
            }
            current.push(ch);
        } else {
            in_word = true;
            current.push(ch);
        }
    }
    if !current.is_empty() {
        if in_word || pieces.is_empty() {
            pieces.push(current);
        } else if let Some(last) = pieces.last_mut() {
            last.push_str(&current);
        }
    }
    pieces
}

/// Truncates a single flying word safely to avoid oversized sprites.
fn clamp_flight_word(word: &str) -> String {
    let mut chars = word.chars();
    let head: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlightWordPiece {
    pub word: String,
    pub leading_spaces: usize,
}

impl FlightWordPiece {
    pub fn from_piece(piece: &str) -> Self {
        let leading_spaces = piece.chars().take_while(|&c| c == ' ' || c == '\t').count();
        let word = clamp_flight_word(piece.trim());
        Self {
            word,
            leading_spaces,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlightPath {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub intensity: f32,
    pub bend: f32,
    pub duration: f32,
    pub back: f32,
}

impl FlightPath {
    const FRAME_DT: f32 = 1.0 / 120.0;
    const LAUNCH_SPEED_LOGICAL: f32 = 920.0;

    pub fn new(
        from: (f32, f32),
        to: (f32, f32),
        intensity: f32,
        index: i64,
        dpi_scale: f32,
        duration_override: Option<f32>,
    ) -> Self {
        let i = intensity.clamp(0.0, 1.0);
        let side = if index.rem_euclid(2) == 0 { -1.0 } else { 1.0 };
        let bend = side * lerp(0.10, 0.24, i) * flight_random(index, 0.55, 1.0);
        let distance_px = hypot(to.0 - from.0, to.1 - from.1);
        let distance_logical = distance_px / dpi_scale.max(0.5);
        let duration = duration_override
            .filter(|d| d.is_finite() && *d > 0.05)
            .unwrap_or_else(|| flight_duration(distance_logical, i));
        let back = ((22.0 * lerp(1.6, 3.2, i)) / (4.0 * distance_logical.max(60.0))).cbrt();
        Self {
            from,
            to,
            intensity: i,
            bend,
            duration,
            back,
        }
    }

    pub fn ease(&self, u: f32) -> f32 {
        let x = 1.0 - u.clamp(0.0, 1.0);
        1.0 - (self.back + 1.0) * x * x * x + self.back * x * x
    }

    pub fn point(&self, age: f32) -> (f32, f32) {
        let u = (age / self.duration).clamp(0.0, 1.0);
        let s = self.ease(u);
        let dx = self.to.0 - self.from.0;
        let dy = self.to.1 - self.from.1;
        let ctrl = (
            self.from.0 + dx * 0.5 - dy * self.bend,
            self.from.1 + dy * 0.5 + dx * self.bend,
        );
        let a = (1.0 - s) * (1.0 - s);
        let b = 2.0 * (1.0 - s) * s;
        let c = s * s;
        (
            a * self.from.0 + b * ctrl.0 + c * self.to.0,
            a * self.from.1 + b * ctrl.1 + c * self.to.1,
        )
    }

    pub fn velocity(&self, age: f32) -> (f32, f32) {
        if age < Self::FRAME_DT * 0.5 {
            let dx = self.to.0 - self.from.0;
            let dy = self.to.1 - self.from.1;
            let d = hypot(dx, dy).max(1e-3);
            return (
                dx / d * Self::LAUNCH_SPEED_LOGICAL,
                dy / d * Self::LAUNCH_SPEED_LOGICAL,
            );
        }
        let p0 = self.point((age - Self::FRAME_DT).max(0.0));
        let p1 = self.point(age);
        (
            (p1.0 - p0.0) / Self::FRAME_DT,
            (p1.1 - p0.1) / Self::FRAME_DT,
        )
    }

    pub fn angle(&self, age: f32) -> f32 {
        let v = self.velocity(age);
        let mut angle = v.1.atan2(v.0);
        if angle > FRAC_PI_2 {
            angle -= PI;
        }
        if angle < -FRAC_PI_2 {
            angle += PI;
        }
        let e = smoothstep(0.15, 0.85, (age / self.duration).clamp(0.0, 1.0));
        lerp(angle * 0.22, 0.0, e)
    }

    pub fn heat(&self, age: f32) -> f32 {
        let start_heat = lerp(0.08, 0.9, self.intensity);
        let e = smoothstep(0.15, 0.85, (age / self.duration).clamp(0.0, 1.0));
        lerp(start_heat, start_heat.max(0.75), e)
    }

    pub fn scale(&self, age: f32, land_scale: f32) -> f32 {
        let u = (age / self.duration).clamp(0.0, 1.0);
        let grow = (age * 10.0).min(1.0);
        let e = smoothstep(0.15, 0.85, u);
        lerp(0.3, 1.0, grow) * lerp(1.0, land_scale, e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightningPalette {
    pub core: (f32, f32, f32),
    pub hot: (f32, f32, f32),
    pub glow: (f32, f32, f32),
}

pub fn flight_tone(heat: f32, accent: AccentColor) -> (f32, f32, f32) {
    let scaled = heat.clamp(0.0, 1.0) * 3.0;
    let index = (scaled.floor() as usize).min(2);
    let t = scaled - index as f32;

    let stops = if accent == AccentColor::Sky {
        ICE_STOPS
    } else {
        let (ar, ag, ab) = accent.rgb();
        let base = (ar as f32 / 255.0, ag as f32 / 255.0, ab as f32 / 255.0);
        let mix = |scale: f32, white: f32| {
            (
                (base.0 * scale + (1.0 - base.0 * scale) * white).min(1.0),
                (base.1 * scale + (1.0 - base.1 * scale) * white).min(1.0),
                (base.2 * scale + (1.0 - base.2 * scale) * white).min(1.0),
            )
        };
        [
            mix(0.8, 0.0),
            mix(1.0, 0.0),
            mix(1.0, 0.5),
            mix(1.0, 0.9),
        ]
    };

    let a = stops[index];
    let b = stops[index + 1];
    (lerp(a.0, b.0, t), lerp(a.1, b.1, t), lerp(a.2, b.2, t))
}

pub fn lightning_palette(accent: AccentColor) -> LightningPalette {
    LightningPalette {
        core: flight_tone(1.0, accent),
        hot: flight_tone(2.0 / 3.0, accent),
        glow: flight_tone(0.0, accent),
    }
}

fn to_u8_rgb(c: (f32, f32, f32)) -> (u8, u8, u8) {
    (
        (c.0 * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.1 * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.2 * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

fn ink_color(heat: f32, dark: bool, accent: AccentColor) -> (u8, u8, u8) {
    let heat = heat.clamp(0.0, 1.0);
    if dark {
        let cool = flight_tone(0.82, accent);
        to_u8_rgb((
            0.93 + (cool.0 - 0.93) * heat,
            0.93 + (cool.1 - 0.93) * heat,
            0.94 + (cool.2 - 0.94) * heat,
        ))
    } else {
        let blue = flight_tone(0.45, accent);
        let mix = heat * 0.65;
        to_u8_rgb((
            0.10 + (blue.0 - 0.10) * mix,
            0.10 + (blue.1 - 0.10) * mix,
            0.12 + (blue.2 - 0.12) * mix,
        ))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LightningBolt {
    pub points: Vec<(f32, f32)>,
    pub weight: f32,
}

pub fn jag(
    a: (f32, f32),
    b: (f32, f32),
    roughness: f32,
    depth: usize,
    seed: i64,
) -> Vec<(f32, f32)> {
    let mut points = vec![a, b];
    let mut offset = hypot(b.0 - a.0, b.1 - a.1) * roughness;
    for level in 0..depth {
        let mut next = Vec::with_capacity(points.len() * 2 - 1);
        next.push(points[0]);
        for index in 0..(points.len() - 1) {
            let p = points[index];
            let q = points[index + 1];
            let dx = q.0 - p.0;
            let dy = q.1 - p.1;
            let span = hypot(dx, dy).max(1e-3);
            let s = seed
                .wrapping_mul(31)
                .wrapping_add((level as i64).wrapping_mul(977))
                .wrapping_add((index as i64).wrapping_mul(7));
            let shift = flight_random(s, -1.0, 1.0) * offset;
            next.push((
                (p.0 + q.0) * 0.5 - dy / span * shift,
                (p.1 + q.1) * 0.5 + dx / span * shift,
            ));
            next.push(q);
        }
        points = next;
        offset *= 0.55;
    }
    points
}

pub fn perimeter(
    u: f32,
    centre: (f32, f32),
    width: f32,
    height: f32,
    dpi_scale: f32,
) -> ((f32, f32), (f32, f32)) {
    let a = width * 0.5 + 1.5 * dpi_scale;
    let b = height * 0.5 + 1.0 * dpi_scale;
    let mut s = (u - u.floor()) * 4.0 * (a + b);
    if s < 2.0 * a {
        return ((centre.0 - a + s, centre.1 + b), (0.0, 1.0));
    }
    s -= 2.0 * a;
    if s < 2.0 * b {
        return ((centre.0 + a, centre.1 + b - s), (1.0, 0.0));
    }
    s -= 2.0 * b;
    if s < 2.0 * a {
        return ((centre.0 + a - s, centre.1 - b), (0.0, -1.0));
    }
    s -= 2.0 * a;
    ((centre.0 - a, centre.1 - b + s), (-1.0, 0.0))
}

pub fn lightning_brightness(step: usize) -> f32 {
    if step >= LIGHTNING_STEPS {
        return 0.0;
    }
    let pulse = if step % 3 == 1 { 0.45 } else { 1.0 };
    let tail = if step < LIGHTNING_STEPS - 4 {
        1.0
    } else if step < LIGHTNING_STEPS - 2 {
        0.7
    } else {
        0.4
    };
    pulse * tail
}

pub fn lightning_count(step: usize, total: usize) -> usize {
    let frac = (step.min(LIGHTNING_STEPS) as f32) / (LIGHTNING_STEPS as f32);
    ((total as f32) * (1.0 - 0.55 * frac)).round().max(2.0) as usize
}

pub fn generate_sparks(
    centre: (f32, f32),
    width: f32,
    height: f32,
    count: usize,
    seed: i64,
    step: usize,
    dpi_scale: f32,
) -> Vec<LightningBolt> {
    let shape = seed
        .wrapping_mul(7919)
        .wrapping_add((step as i64).wrapping_mul(104_729));
    let scale = (height / (18.0 * dpi_scale.max(0.5))).clamp(0.7, 1.6) * dpi_scale;

    (0..count)
        .map(|index| {
            let n = shape
                .wrapping_mul(31)
                .wrapping_add((index as i64).wrapping_mul(97));
            let u = flight_random(n, 0.0, 1.0);
            let (p, normal) = perimeter(u, centre, width, height, dpi_scale);
            let kind = flight_random(n + 1, 0.0, 1.0);
            if kind < ACROSS_SHARE {
                let a = (
                    centre.0 + flight_random(n + 2, -0.46, 0.3) * width,
                    centre.1 + flight_random(n + 3, -0.4, 0.4) * height,
                );
                let tilt = flight_random(n + 6, -0.5, 0.5);
                let span = (flight_random(n + 7, 8.0, 18.0) * scale).min(width * 0.9);
                let b = (
                    (a.0 + tilt.cos() * span).min(centre.0 + width * 0.5),
                    a.1 + tilt.sin() * span * 0.6,
                );
                return LightningBolt {
                    points: jag(a, b, 0.5, LIGHTNING_DEPTH, n + 4),
                    weight: flight_random(n + 5, 0.5, 0.75),
                };
            }
            if kind < ARC_SHARE {
                let (q, other) = perimeter(
                    u + flight_random(n + 2, 0.03, 0.09),
                    centre,
                    width,
                    height,
                    dpi_scale,
                );
                let lift = flight_random(n + 3, 2.0, 5.0) * scale;
                let bow = (normal.0 + other.0, normal.1 + other.1);
                let length = hypot(bow.0, bow.1).max(1e-3);
                let raw = jag(p, q, 0.5, LIGHTNING_DEPTH, n + 4);
                let last = (raw.len().saturating_sub(1)).max(1) as f32;
                let points = raw
                    .into_iter()
                    .enumerate()
                    .map(|(offset, pt)| {
                        let k = (PI * offset as f32 / last).sin() * lift;
                        (pt.0 + bow.0 / length * k, pt.1 + bow.1 / length * k)
                    })
                    .collect();
                return LightningBolt {
                    points,
                    weight: flight_random(n + 5, 0.55, 0.8),
                };
            }
            let turn = flight_random(n + 2, -0.7, 0.7);
            let (st, ct) = turn.sin_cos();
            let dir = (
                normal.0 * ct - normal.1 * st,
                normal.0 * st + normal.1 * ct,
            );
            let reach = flight_random(n + 3, 4.0, 13.0) * scale;
            let start = (p.0 - dir.0 * dpi_scale, p.1 - dir.1 * dpi_scale);
            let end = (p.0 + dir.0 * reach, p.1 + dir.1 * reach);
            LightningBolt {
                points: jag(start, end, 0.48, LIGHTNING_DEPTH, n + 4),
                weight: flight_random(n + 5, 0.6, 1.0),
            }
        })
        .collect()
}

pub fn ribbon_outline(points: &[(f32, f32)], width: f32, taper: f32) -> Vec<(f32, f32)> {
    if points.len() <= 1 {
        return Vec::new();
    }
    let last = (points.len() - 1) as f32;
    let mut left = Vec::with_capacity(points.len());
    let mut right = Vec::with_capacity(points.len());
    for (index, &pt) in points.iter().enumerate() {
        let prev = points[index.saturating_sub(1)];
        let next = points[(index + 1).min(points.len() - 1)];
        let dx = next.0 - prev.0;
        let dy = next.1 - prev.1;
        let span = hypot(dx, dy).max(1e-3);
        let half = width * (1.0 - taper * (index as f32) / last) * 0.5;
        left.push((pt.0 - dy / span * half, pt.1 + dx / span * half));
        right.push((pt.0 + dy / span * half, pt.1 - dx / span * half));
    }
    left.extend(right.into_iter().rev());
    left
}

#[derive(Debug, Clone)]
struct DustGrain {
    track: Vec<(f32, f32, f32, f32)>, // (x, y, vx, vy)
    life: f32,
    radius: f32,
    color_idx: usize,
    bounds: (f32, f32, f32, f32),
}

impl DustGrain {
    fn from_initial(
        start: (f32, f32),
        mut vel: (f32, f32),
        life: f32,
        radius: f32,
        color_idx: usize,
        dpi_scale: f32,
    ) -> Self {
        let mut pos = start;
        let mut track = Vec::with_capacity(DUST_STEPS + 1);
        track.push((pos.0, pos.1, vel.0, vel.1));
        let mut min_x = pos.0;
        let mut min_y = pos.1;
        let mut max_x = pos.0;
        let mut max_y = pos.1;

        let dt = life / DUST_STEPS as f32;
        let substeps = 4usize;
        let inv_dpi = 1.0 / dpi_scale.max(0.5);
        for _ in 0..DUST_STEPS {
            for _ in 0..substeps {
                let h = dt / substeps as f32;
                let speed_logical = hypot(vel.0, vel.1) * inv_dpi;
                let drag = (-(2.4 + speed_logical * 0.011) * h).exp();
                vel.0 *= drag;
                vel.1 *= drag;
                pos.0 += vel.0 * h;
                pos.1 += vel.1 * h;
                min_x = min_x.min(pos.0);
                min_y = min_y.min(pos.1);
                max_x = max_x.max(pos.0);
                max_y = max_y.max(pos.1);
            }
            track.push((pos.0, pos.1, vel.0, vel.1));
        }

        let pad = radius * 3.5 + 2.0 * dpi_scale;
        Self {
            track,
            life,
            radius,
            color_idx,
            bounds: (min_x - pad, min_y - pad, max_x + pad, max_y + pad),
        }
    }

    fn sample(&self, age: f32) -> Option<(f32, f32, f32, f32, f32)> {
        if age < 0.0 || age >= self.life {
            return None;
        }
        let u = (age / self.life).clamp(0.0, 1.0);
        let alpha = (1.0 - u * u).max(0.0);
        if alpha <= 0.01 {
            return None;
        }
        let f = u * DUST_STEPS as f32;
        let i0 = (f.floor() as usize).min(DUST_STEPS - 1);
        let k = f - i0 as f32;
        let a = self.track[i0];
        let b = self.track[i0 + 1];
        Some((
            lerp(a.0, b.0, k),
            lerp(a.1, b.1, k),
            lerp(a.2, b.2, k),
            lerp(a.3, b.3, k),
            alpha,
        ))
    }
}

fn dissolve_dust(
    centre: (f32, f32),
    width: f32,
    height: f32,
    count: usize,
    seed: i64,
    dpi_scale: f32,
) -> Vec<DustGrain> {
    (0..count)
        .map(|index| {
            let n = seed
                .wrapping_mul(131)
                .wrapping_add((index as i64).wrapping_mul(7));
            let x = flight_random(n, -0.48, 0.48) * width;
            let y = flight_random(n + 1, -0.32, 0.32) * height;
            let away = (y * 1.6).atan2(x) + flight_random(n + 2, -0.5, 0.5);
            let speed = (60.0 + flight_random(n + 3, 0.0, 1.0).powf(1.5) * 260.0) * dpi_scale;
            // Windows screen Y points downward, so upward drift is negative.
            let vel = (away.cos() * speed, away.sin() * speed * 0.7 - 30.0 * dpi_scale);
            let life = flight_random(n + 4, 0.22, 0.36);
            let radius = flight_random(n + 5, 0.55, 1.05) * dpi_scale;
            DustGrain::from_initial(
                (centre.0 + x, centre.1 + y),
                vel,
                life,
                radius,
                index % 3,
                dpi_scale,
            )
        })
        .collect()
}

#[derive(Debug, Clone)]
struct WordSprite {
    width: u32,
    height: u32,
    alpha_mask: Vec<u8>,
    glow_mask: Vec<u8>,
}

impl WordSprite {
    fn rasterize(word: &str, font: &Font, sprite_px: f32, dpi_scale: f32) -> Option<Self> {
        let mut cursor_x = 0.0f32;
        let mut glyphs = Vec::with_capacity(word.chars().count());
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;

        for ch in word.chars() {
            let (metrics, bitmap) = font.rasterize(ch, sprite_px);
            if metrics.width > 0 && metrics.height > 0 {
                let gx0 = (cursor_x + metrics.xmin as f32).floor() as i32;
                let gy1 = -(metrics.ymin);
                let gy0 = gy1 - metrics.height as i32;
                let gx1 = gx0 + metrics.width as i32;
                min_x = min_x.min(gx0);
                min_y = min_y.min(gy0);
                max_x = max_x.max(gx1);
                max_y = max_y.max(gy1);
                glyphs.push((gx0, gy0, metrics.width, metrics.height, bitmap));
            }
            cursor_x += metrics.advance_width;
        }

        if glyphs.is_empty() || min_x >= max_x || min_y >= max_y {
            return None;
        }

        let pad = (4.5 * dpi_scale).ceil().clamp(3.0, 14.0) as i32;
        let w = ((max_x - min_x + pad * 2) as u32).clamp(4, 1024);
        let h = ((max_y - min_y + pad * 2) as u32).clamp(4, 512);
        let len = (w * h) as usize;
        let mut alpha_mask = vec![0u8; len];

        for (gx0, gy0, gw, gh, bitmap) in glyphs {
            let ox = gx0 - min_x + pad;
            let oy = gy0 - min_y + pad;
            for row in 0..gh {
                let py = oy + row as i32;
                if py < 0 || py >= h as i32 {
                    continue;
                }
                for col in 0..gw {
                    let px = ox + col as i32;
                    if px < 0 || px >= w as i32 {
                        continue;
                    }
                    let cov = bitmap[row * gw + col];
                    if cov == 0 {
                        continue;
                    }
                    let idx = py as usize * w as usize + px as usize;
                    alpha_mask[idx] = alpha_mask[idx].max(cov);
                }
            }
        }

        let radius = (3.0 * dpi_scale).round().clamp(2.0, 8.0) as usize;
        let glow_mask = separable_box_blur(&alpha_mask, w as usize, h as usize, radius);

        Some(Self {
            width: w,
            height: h,
            alpha_mask,
            glow_mask,
        })
    }
}

fn separable_box_blur(src: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    let mut temp = vec![0u8; src.len()];
    let mut dst = vec![0u8; src.len()];
    box_blur_h(src, &mut temp, w, h, radius);
    box_blur_v(&temp, &mut dst, w, h, radius);
    box_blur_h(&dst, &mut temp, w, h, radius);
    box_blur_v(&temp, &mut dst, w, h, radius);
    dst
}

fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    let r_i = r as isize;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut sum = 0u32;
            let x_i = x as isize;
            for k in -r_i..=r_i {
                let sx = (x_i + k).clamp(0, (w - 1) as isize) as usize;
                sum += src[row + sx] as u32;
            }
            dst[row + x] = (sum / win).min(255) as u8;
        }
    }
}

fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    let r_i = r as isize;
    for y in 0..h {
        let y_i = y as isize;
        for x in 0..w {
            let mut sum = 0u32;
            for k in -r_i..=r_i {
                let sy = (y_i + k).clamp(0, (h - 1) as isize) as usize;
                sum += src[sy * w + x] as u32;
            }
            dst[y * w + x] = (sum / win).min(255) as u8;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tinted_mask(
    dst: &mut Pixmap,
    scratch: &mut Option<Pixmap>,
    mask: &[u8],
    sw: u32,
    sh: u32,
    rgb: (u8, u8, u8),
    opacity: f32,
    xform: Transform,
    clip_mask: Option<&Mask>,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.01 || sw == 0 || sh == 0 {
        return;
    }
    let needs_alloc = scratch
        .as_ref()
        .is_none_or(|pm| pm.width() != sw || pm.height() != sh);
    if needs_alloc {
        *scratch = Pixmap::new(sw, sh);
    }
    let Some(src) = scratch.as_mut() else {
        return;
    };
    let pixels = src.pixels_mut();
    let (r, g, b) = (rgb.0 as u16, rgb.1 as u16, rgb.2 as u16);
    for (dst_px, &cov) in pixels.iter_mut().zip(mask.iter()) {
        if cov == 0 {
            *dst_px = PremultipliedColorU8::TRANSPARENT;
        } else {
            let c = cov as u16;
            let pr = ((r * c + 127) / 255) as u8;
            let pg = ((g * c + 127) / 255) as u8;
            let pb = ((b * c + 127) / 255) as u8;
            *dst_px = PremultipliedColorU8::from_rgba(pr.min(cov), pg.min(cov), pb.min(cov), cov)
                .unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
    }

    let paint = PixmapPaint {
        opacity,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, xform, clip_mask);
}

fn build_rect_clip_mask(
    w: u32,
    h: u32,
    clip_rect: (f32, f32, f32, f32),
    win_x: f32,
    win_y: f32,
) -> Option<Mask> {
    let mut mask = Mask::new(w, h)?;
    let x0 = (clip_rect.0 - win_x).floor().clamp(0.0, w as f32) as usize;
    let y0 = (clip_rect.1 - win_y).floor().clamp(0.0, h as f32) as usize;
    let x1 = (clip_rect.2 - win_x).ceil().clamp(0.0, w as f32) as usize;
    let y1 = (clip_rect.3 - win_y).ceil().clamp(0.0, h as f32) as usize;
    if x1 > x0 && y1 > y0 {
        let uw = w as usize;
        let data = mask.data_mut();
        for py in y0..y1 {
            let off = py * uw;
            data[off + x0..off + x1].fill(255);
        }
    }
    Some(mask)
}

#[derive(Debug, Clone)]
struct ActiveFlightWord {
    path: FlightPath,
    sprite: Option<WordSprite>,
    land_scale: f32,
    accent: AccentColor,
    dark: bool,
    dpi_scale: f32,
    started_at: Instant,
    land_center: (f32, f32),
    land_width: f32,
    clip_rect: Option<(f32, f32, f32, f32)>,
    strike_frames: Vec<Vec<LightningBolt>>,
    strike_bounds: (f32, f32, f32, f32),
    dust: Vec<DustGrain>,
    spray_dust: Vec<DustGrain>,
    total_life_s: f32,
}

impl ActiveFlightWord {
    #[allow(clippy::too_many_arguments)]
    fn new(
        word: &str,
        from: (f32, f32),
        land_center: (f32, f32),
        land_width: f32,
        land_height: f32,
        target_font_px: f32,
        intensity: f32,
        duration_override: Option<f32>,
        seed_index: i64,
        crowd: usize,
        accent: AccentColor,
        dark: bool,
        dpi_scale: f32,
        started_at: Instant,
        spray: bool,
        clip_rect: Option<(f32, f32, f32, f32)>,
    ) -> Self {
        let path = FlightPath::new(from, land_center, intensity, seed_index, dpi_scale, duration_override);
        let sprite_logical_px = lerp(16.0, 30.0, intensity.powf(1.2));
        let sprite_px = sprite_logical_px * dpi_scale;
        let land_scale = (target_font_px / sprite_logical_px).clamp(0.35, 1.4);

        let sprite = cached_semibold_font()
            .or_else(cached_system_font)
            .and_then(|f| WordSprite::rasterize(word, f, sprite_px, dpi_scale));

        let total_bolts = if crowd > 3 { 8 } else { 13 };
        let strike_frames: Vec<Vec<LightningBolt>> = (0..LIGHTNING_STEPS)
            .map(|step| {
                generate_sparks(
                    land_center,
                    land_width,
                    land_height,
                    lightning_count(step, total_bolts),
                    seed_index,
                    step,
                    dpi_scale,
                )
            })
            .collect();

        let flash_rx = land_width * 0.55 + 18.0 * dpi_scale;
        let flash_ry = flash_rx * 0.62;
        let mut s_min_x = land_center.0 - flash_rx - 4.0 * dpi_scale;
        let mut s_max_x = land_center.0 + flash_rx + 4.0 * dpi_scale;
        let mut s_min_y = land_center.1 - flash_ry - 4.0 * dpi_scale;
        let mut s_max_y = land_center.1 + flash_ry + 4.0 * dpi_scale;
        let bolt_margin = 8.0 * dpi_scale;
        for frame in &strike_frames {
            for bolt in frame {
                for &(bx, by) in &bolt.points {
                    s_min_x = s_min_x.min(bx - bolt_margin);
                    s_max_x = s_max_x.max(bx + bolt_margin);
                    s_min_y = s_min_y.min(by - bolt_margin);
                    s_max_y = s_max_y.max(by + bolt_margin);
                }
            }
        }

        let dust = dissolve_dust(
            land_center,
            land_width,
            land_height,
            if crowd > 3 { 9 } else { 16 },
            seed_index,
            dpi_scale,
        );
        let spray_dust = if spray {
            spray_dust(from, if crowd > 3 { 6 } else { 10 }, seed_index, dpi_scale)
        } else {
            Vec::new()
        };

        let max_dust = dust.iter().map(|g| g.life).fold(0.0f32, f32::max);
        let max_spray = spray_dust.iter().map(|g| g.life).fold(0.0f32, f32::max);
        let total_life_s = (path.duration + FLIGHT_HANDOFF_S)
            .max(path.duration + LIGHTNING_LIFE_S + LIGHTNING_STEP_S)
            .max(path.duration + max_dust)
            .max(max_spray);

        Self {
            path,
            sprite,
            land_scale,
            accent,
            dark,
            dpi_scale,
            started_at,
            land_center,
            land_width,
            clip_rect,
            strike_frames,
            strike_bounds: (s_min_x, s_min_y, s_max_x, s_max_y),
            dust,
            spray_dust,
            total_life_s,
        }
    }

    fn bounds_at(&self, age: f32) -> Option<(f32, f32, f32, f32)> {
        if age < 0.0 || age >= self.total_life_s {
            return None;
        }
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;

        let clip_box = |b: (f32, f32, f32, f32)| -> Option<(f32, f32, f32, f32)> {
            if let Some(cr) = self.clip_rect {
                let x0 = b.0.max(cr.0);
                let y0 = b.1.max(cr.1);
                let x1 = b.2.min(cr.2);
                let y1 = b.3.min(cr.3);
                (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
            } else {
                Some(b)
            }
        };

        let flight_end = self.path.duration + FLIGHT_HANDOFF_S;
        if age < flight_end {
            let pad = self
                .sprite
                .as_ref()
                .map(|s| 0.55 * hypot(s.width as f32, s.height as f32))
                .unwrap_or(28.0 * self.dpi_scale)
                + 12.0 * self.dpi_scale;
            let p = self.path.point(age.min(self.path.duration));
            let mut f_min_x = p.0 - pad;
            let mut f_min_y = p.1 - pad;
            let mut f_max_x = p.0 + pad;
            let mut f_max_y = p.1 + pad;
            for &(delay, _) in &SMEAR {
                let sa = age - delay;
                if sa >= 0.0 && sa <= self.path.duration + FLIGHT_HANDOFF_S {
                    let sp = self.path.point(sa.min(self.path.duration));
                    f_min_x = f_min_x.min(sp.0 - pad);
                    f_min_y = f_min_y.min(sp.1 - pad);
                    f_max_x = f_max_x.max(sp.0 + pad);
                    f_max_y = f_max_y.max(sp.1 + pad);
                }
            }
            let boxed = if age >= self.path.duration {
                clip_box((f_min_x, f_min_y, f_max_x, f_max_y))
            } else {
                Some((f_min_x, f_min_y, f_max_x, f_max_y))
            };
            if let Some(fb) = boxed {
                min_x = min_x.min(fb.0);
                min_y = min_y.min(fb.1);
                max_x = max_x.max(fb.2);
                max_y = max_y.max(fb.3);
            }
        }

        for grain in &self.spray_dust {
            if age < grain.life {
                min_x = min_x.min(grain.bounds.0);
                min_y = min_y.min(grain.bounds.1);
                max_x = max_x.max(grain.bounds.2);
                max_y = max_y.max(grain.bounds.3);
            }
        }

        let strike_age = age - self.path.duration;
        if strike_age >= 0.0 {
            if strike_age < LIGHTNING_LIFE_S + LIGHTNING_STEP_S {
                if let Some(sb) = clip_box(self.strike_bounds) {
                    min_x = min_x.min(sb.0);
                    min_y = min_y.min(sb.1);
                    max_x = max_x.max(sb.2);
                    max_y = max_y.max(sb.3);
                }
            }
            for grain in &self.dust {
                if strike_age < grain.life {
                    if let Some(gb) = clip_box(grain.bounds) {
                        min_x = min_x.min(gb.0);
                        min_y = min_y.min(gb.1);
                        max_x = max_x.max(gb.2);
                        max_y = max_y.max(gb.3);
                    }
                }
            }
        }

        if min_x < max_x && min_y < max_y {
            Some((min_x, min_y, max_x, max_y))
        } else {
            None
        }
    }

    fn draw_at(
        &self,
        pixmap: &mut Pixmap,
        scratch: &mut Option<Pixmap>,
        age: f32,
        win_x: f32,
        win_y: f32,
    ) {
        if age < 0.0 || age >= self.total_life_s {
            return;
        }
        let palette = lightning_palette(self.accent);
        let pal_hot = to_u8_rgb(palette.hot);
        let strike_clip = if age >= self.path.duration {
            self.clip_rect
                .and_then(|cr| build_rect_clip_mask(pixmap.width(), pixmap.height(), cr, win_x, win_y))
        } else {
            None
        };
        let handoff_clip = strike_clip.as_ref();

        // 1. Optional launch spray dust from mascot/bubble
        if !self.spray_dust.is_empty() {
            let spray_colors = [
                to_u8_rgb(flight_tone(0.95, self.accent)),
                to_u8_rgb(flight_tone(0.65, self.accent)),
                to_u8_rgb(flight_tone(0.35, self.accent)),
            ];
            draw_dust_list(
                pixmap,
                &self.spray_dust,
                age,
                &spray_colors,
                self.dpi_scale,
                win_x,
                win_y,
                None,
            );
        }

        // 2. Motion-smeared ember trails + rotating glowing word sprite
        if let Some(sprite) = &self.sprite {
            let total = self.path.duration + FLIGHT_HANDOFF_S;
            if age < total {
                // Draw back-to-front smears (longest delay first)
                for &(delay, peak) in SMEAR.iter().rev() {
                    let sa = age - delay;
                    if sa < 0.0 || sa >= total {
                        continue;
                    }
                    let u = sa / total;
                    let landing = self.path.duration / total;
                    let smear_alpha = if u < 0.04 {
                        peak * (u / 0.04)
                    } else if u <= landing {
                        peak
                    } else {
                        peak * (1.0 - (u - landing) / (1.0 - landing).max(1e-4))
                    }
                    .clamp(0.0, 1.0);
                    if smear_alpha <= 0.01 {
                        continue;
                    }
                    let sample_age = sa.min(self.path.duration);
                    let pos = self.path.point(sample_age);
                    let k = self.path.scale(sample_age, self.land_scale);
                    let angle_deg = self.path.angle(sample_age).to_degrees();
                    let heat = self.path.heat(sample_age);
                    let ember_rgb = to_u8_rgb(flight_tone(0.45 + heat * 0.4, self.accent));
                    let xf = Transform::from_translate(pos.0 - win_x, pos.1 - win_y)
                        .pre_rotate(angle_deg)
                        .pre_scale(k, k)
                        .pre_translate(-(sprite.width as f32) * 0.5, -(sprite.height as f32) * 0.5);

                    draw_tinted_mask(
                        pixmap,
                        scratch,
                        &sprite.glow_mask,
                        sprite.width,
                        sprite.height,
                        ember_rgb,
                        smear_alpha * 0.48,
                        xf,
                        handoff_clip,
                    );
                    draw_tinted_mask(
                        pixmap,
                        scratch,
                        &sprite.alpha_mask,
                        sprite.width,
                        sprite.height,
                        ember_rgb,
                        smear_alpha,
                        xf,
                        handoff_clip,
                    );
                }

                // Main word layer with discrete lightning blink during handoff
                let main_alpha = if age < self.path.duration {
                    (age / (total * 0.04)).clamp(0.0, 1.0)
                } else {
                    let handoff_idx =
                        ((age - self.path.duration) / LIGHTNING_STEP_S).floor() as usize;
                    *BLINK_STEPS.get(handoff_idx).unwrap_or(&0.0)
                };
                if main_alpha > 0.01 {
                    let sample_age = age.min(self.path.duration);
                    let pos = self.path.point(sample_age);
                    let k = self.path.scale(sample_age, self.land_scale);
                    let angle_deg = self.path.angle(sample_age).to_degrees();
                    let heat = self.path.heat(sample_age);
                    let glow_rgb = to_u8_rgb(flight_tone(0.3, self.accent));
                    let text_rgb = ink_color(heat, self.dark, self.accent);
                    let glow_alpha = (heat * 1.1).min(1.0) * main_alpha;
                    let xf = Transform::from_translate(pos.0 - win_x, pos.1 - win_y)
                        .pre_rotate(angle_deg)
                        .pre_scale(k, k)
                        .pre_translate(-(sprite.width as f32) * 0.5, -(sprite.height as f32) * 0.5);

                    draw_tinted_mask(
                        pixmap,
                        scratch,
                        &sprite.glow_mask,
                        sprite.width,
                        sprite.height,
                        glow_rgb,
                        glow_alpha * 0.85,
                        xf,
                        handoff_clip,
                    );
                    draw_tinted_mask(
                        pixmap,
                        scratch,
                        &sprite.alpha_mask,
                        sprite.width,
                        sprite.height,
                        text_rgb,
                        main_alpha,
                        xf,
                        handoff_clip,
                    );
                }
            }
        }

        // 3. Landing electric lightning strike + radial flash + glyph dust
        let strike_age = age - self.path.duration;
        if strike_age >= 0.0 {
            draw_lightning_strike(
                pixmap,
                &self.strike_frames,
                self.land_center,
                self.land_width,
                strike_age,
                palette,
                self.dark,
                self.dpi_scale,
                win_x,
                win_y,
                strike_clip.as_ref(),
            );

            let ink_final = ink_color(1.0, self.dark, self.accent);
            let dust_colors = [ink_final, ink_final, pal_hot];
            draw_dust_list(
                pixmap,
                &self.dust,
                strike_age,
                &dust_colors,
                self.dpi_scale,
                win_x,
                win_y,
                strike_clip.as_ref(),
            );
        }
    }
}

fn spray_dust(
    mouth: (f32, f32),
    count: usize,
    seed: i64,
    dpi_scale: f32,
) -> Vec<DustGrain> {
    (0..count)
        .map(|index| {
            let n = seed
                .wrapping_mul(131)
                .wrapping_add((index as i64).wrapping_mul(7))
                .wrapping_add(3);
            let angle = flight_random(n, 0.0, TAU);
            let speed = (70.0 + flight_random(n + 1, 0.0, 1.0).powf(1.4) * 230.0) * dpi_scale;
            DustGrain::from_initial(
                (
                    mouth.0 + flight_random(n + 2, -2.0, 2.0) * dpi_scale,
                    mouth.1 + flight_random(n + 3, -2.0, 2.0) * dpi_scale,
                ),
                (angle.cos() * speed, angle.sin() * speed),
                flight_random(n + 4, 0.3, 0.55),
                flight_random(n + 5, 0.9, 1.7) * dpi_scale,
                index % 3,
                dpi_scale,
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn draw_lightning_strike(
    pixmap: &mut Pixmap,
    frames: &[Vec<LightningBolt>],
    centre: (f32, f32),
    word_width: f32,
    strike_age: f32,
    palette: LightningPalette,
    dark: bool,
    dpi_scale: f32,
    win_x: f32,
    win_y: f32,
    clip_mask: Option<&Mask>,
) {
    let lx = centre.0 - win_x;
    let ly = centre.1 - win_y;

    // 3-step discrete radial flash
    let flash_step = (strike_age / LIGHTNING_STEP_S).floor() as usize;
    if flash_step < 3 {
        let flash_alpha = [1.0f32, 0.45, 0.0][flash_step];
        if flash_alpha > 0.01 {
            let rx = word_width * 0.55 + 18.0 * dpi_scale;
            let ry = rx * 0.62;
            let c_core = to_u8_rgb(palette.core);
            let c_glow = to_u8_rgb(palette.glow);
            if let Some(oval) = PathBuilder::from_circle(0.0, 0.0, 1.0) {
                let xf = Transform::from_translate(lx, ly).pre_scale(rx, ry);
                if let Some(shader) = RadialGradient::new(
                    Point::from_xy(0.0, 0.0),
                    Point::from_xy(0.0, 0.0),
                    1.0,
                    vec![
                        GradientStop::new(
                            0.0,
                            Color::from_rgba8(
                                c_core.0,
                                c_core.1,
                                c_core.2,
                                (0.55 * 255.0 * flash_alpha) as u8,
                            ),
                        ),
                        GradientStop::new(
                            0.35,
                            Color::from_rgba8(
                                c_glow.0,
                                c_glow.1,
                                c_glow.2,
                                (0.22 * 255.0 * flash_alpha) as u8,
                            ),
                        ),
                        GradientStop::new(1.0, Color::from_rgba8(c_glow.0, c_glow.1, c_glow.2, 0)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let paint = Paint {
                        shader,
                        anti_alias: true,
                        ..Default::default()
                    };
                    pixmap.fill_path(&oval, &paint, FillRule::Winding, xf, clip_mask);
                }
            }
        }
    }

    // 14-step jagged tapered electric lightning ribbons
    let step = (strike_age / LIGHTNING_STEP_S).floor() as usize;
    if step >= frames.len() {
        return;
    }
    let brightness = lightning_brightness(step);
    if brightness <= 0.01 {
        return;
    }

    let tones = if dark {
        (palette.core, palette.hot, palette.glow)
    } else {
        (palette.glow, palette.glow, palette.glow)
    };
    let strands = [
        (6.2 * dpi_scale, to_u8_rgb(tones.2), 0.22 * brightness),
        (4.0 * dpi_scale, to_u8_rgb(tones.2), 0.52 * brightness),
        (2.0 * dpi_scale, to_u8_rgb(tones.1), 0.95 * brightness),
        (0.9 * dpi_scale, to_u8_rgb(tones.0), 1.00 * brightness),
    ];

    let frame = &frames[step];
    for &(strand_w, rgb, alpha) in &strands {
        let a_u8 = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        if a_u8 == 0 {
            continue;
        }
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, a_u8);
        for bolt in frame {
            let outline = ribbon_outline(&bolt.points, strand_w * bolt.weight, 0.75);
            if outline.len() < 3 {
                continue;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(outline[0].0 - win_x, outline[0].1 - win_y);
            for &(ox, oy) in &outline[1..] {
                pb.line_to(ox - win_x, oy - win_y);
            }
            pb.close();
            if let Some(path) = pb.finish() {
                pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), clip_mask);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dust_list(
    pixmap: &mut Pixmap,
    dust: &[DustGrain],
    age: f32,
    colors: &[(u8, u8, u8); 3],
    dpi_scale: f32,
    win_x: f32,
    win_y: f32,
    clip_mask: Option<&Mask>,
) {
    let inv_dpi = 1.0 / dpi_scale.max(0.5);
    for grain in dust {
        let Some((x, y, vx, vy, alpha)) = grain.sample(age) else {
            continue;
        };
        let speed_logical = hypot(vx, vy) * inv_dpi;
        let stretch = (1.0 + speed_logical / 220.0).min(3.2);
        let r = grain.radius;
        let Some(capsule) = rounded_rect_path(-r * stretch, -r, r * 2.0 * stretch, r * 2.0, r)
        else {
            continue;
        };
        let angle_deg = vy.atan2(vx).to_degrees();
        let xf = Transform::from_translate(x - win_x, y - win_y).pre_rotate(angle_deg);
        let rgb = colors[grain.color_idx % colors.len()];
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, (alpha * 255.0).round() as u8);
        pixmap.fill_path(&capsule, &paint, FillRule::Winding, xf, clip_mask);
    }
}

/// Deterministic helper used by `renderer::render_demo_frames` to render macOS flight + lightning.
pub(crate) struct DemoFlightWord {
    item: ActiveFlightWord,
}

impl DemoFlightWord {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        word: &str,
        from: (f32, f32),
        land_center: (f32, f32),
        land_width: f32,
        land_height: f32,
        target_font_px: f32,
        accent: AccentColor,
        seed_index: i64,
    ) -> Self {
        let item = ActiveFlightWord::new(
            word,
            from,
            land_center,
            land_width,
            land_height,
            target_font_px,
            0.78,
            Some(0.36),
            seed_index,
            1,
            accent,
            true,
            1.0,
            Instant::now(),
            false,
            None,
        );
        Self { item }
    }

    pub(crate) fn draw_at(&self, pixmap: &mut Pixmap, elapsed_s: f32) {
        let mut scratch = None;
        self.item.draw_at(pixmap, &mut scratch, elapsed_s, 0.0, 0.0);
    }
}

pub(crate) fn query_dpi_scale_at_point(x: i32, y: i32, fallback: f32) -> f32 {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut dx: u32 = 0;
        let mut dy: u32 = 0;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            (dx as f32 / 96.0).clamp(0.5, 4.0)
        } else {
            fallback.clamp(0.5, 4.0)
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LastLanding {
    batch_start_x: f32,
    cursor_x: f32,
    cursor_y: f32,
    typed_at: Instant,
    exact_until: Instant,
    approx_until: Instant,
    target_bounds: Option<(f32, f32, f32, f32)>,
}

#[allow(clippy::too_many_arguments)]
fn resolve_flight_cursor(
    last: Option<LastLanding>,
    now: Instant,
    tx: f32,
    ty: f32,
    caret_h: f32,
    dst_dpi: f32,
    line_left: f32,
    line_right: f32,
    target_bounds: Option<(f32, f32, f32, f32)>,
    caret_exact: bool,
) -> (f32, f32, f32) {
    let sx = tx.clamp(line_left, line_right);
    if let Some(last) = last {
        let same_line = (ty - last.cursor_y).abs() <= caret_h * 0.45;
        let same_box = match (last.target_bounds, target_bounds) {
            (Some(a), Some(b)) => {
                (a.0 - b.0).abs() <= 16.0 * dst_dpi
                    && (a.1 - b.1).abs() <= 16.0 * dst_dpi
                    && (a.2 - b.2).abs() <= 24.0 * dst_dpi
                    && (a.3 - b.3).abs() <= 24.0 * dst_dpi
            }
            _ => true,
        };
        if same_line && same_box {
            if !caret_exact {
                if now < last.approx_until && (tx - last.batch_start_x).abs() <= 24.0 * dst_dpi {
                    return (last.batch_start_x, last.cursor_x, last.cursor_y);
                }
            } else if now < last.typed_at
                && tx >= last.batch_start_x - 24.0 * dst_dpi
                && tx <= last.cursor_x + 12.0 * dst_dpi
            {
                return (last.batch_start_x, last.cursor_x.max(sx), last.cursor_y);
            } else if now < last.exact_until
                && (tx - last.batch_start_x).abs() <= 4.0 * dst_dpi
                && last.cursor_x > last.batch_start_x + 4.0 * dst_dpi
            {
                return (last.batch_start_x, last.cursor_x, last.cursor_y);
            }
        }
    }
    (sx, sx, ty)
}

/// Click-through, non-activating overlay hosting flying glowing words, smear trails,
/// electric lightning strikes, and dissolving glyph dust at the caret.
pub struct FlightOverlay {
    hwnd: HWND,
    flights: Vec<ActiveFlightWord>,
    visible: bool,
    dib: DibCache,
    last_landing: Option<LastLanding>,
    flight_seq: i64,
}

impl FlightOverlay {
    pub fn new(hinstance: HINSTANCE) -> Self {
        let hwnd = match ensure_flight_class_registered() {
            Ok(()) => unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    FLIGHT_CLASS_NAME,
                    &HSTRING::from("awoo Flight"),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    HWND::default(),
                    None,
                    hinstance,
                    None,
                )
                .unwrap_or_default()
            },
            Err(err) => {
                log::warn!("Flight overlay class registration failed: {err}");
                HWND::default()
            }
        };

        Self {
            hwnd,
            flights: Vec::new(),
            visible: false,
            dib: DibCache::default(),
            last_landing: None,
            flight_seq: 0,
        }
    }

    pub fn has_active_flights(&self) -> bool {
        !self.flights.is_empty()
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn clear_landing_anchor(&mut self) {
        self.last_landing = None;
    }

    /// Launches up to `FLIGHT_MAX_WORDS` staggered word flights from `origins` to the caret.
    #[allow(clippy::too_many_arguments)]
    pub fn launch_words(
        &mut self,
        text: &str,
        origins: &[(f32, f32)],
        fallback_origin: (f32, f32),
        target_x: i32,
        target_y: i32,
        caret_height: Option<i32>,
        dbfs: Option<f32>,
        duration_override: Option<f32>,
        target_bounds: Option<(i32, i32, i32, i32)>,
        caret_exact: bool,
        accent: AccentColor,
        is_light_glass: bool,
        dpi_scale: f32,
    ) {
        if self.hwnd.is_invalid() {
            return;
        }
        let raw_pieces = split_flight_pieces(text);
        let pieces: Vec<FlightWordPiece> = raw_pieces
            .into_iter()
            .map(|p| FlightWordPiece::from_piece(&p))
            .filter(|p| !p.word.is_empty())
            .take(FLIGHT_MAX_WORDS)
            .collect();
        if pieces.is_empty() {
            return;
        }

        let (vx, vy, vw, vh) = virtual_screen_bounds();
        let screen_bounds = (
            vx as f32,
            vy as f32,
            (vx + vw) as f32,
            (vy + vh) as f32,
        );
        let tx = (target_x as f32).clamp(screen_bounds.0 + 12.0, screen_bounds.2 - 12.0);
        let ty = (target_y as f32).clamp(screen_bounds.1 + 12.0, screen_bounds.3 - 12.0);
        let dst_dpi = query_dpi_scale_at_point(tx.round() as i32, ty.round() as i32, dpi_scale);
        let avg_dpi = 0.5 * (dpi_scale.clamp(0.5, 4.0) + dst_dpi);
        let caret_h = caret_height
            .map(|h| (h as f32).clamp(12.0 * dst_dpi, 64.0 * dst_dpi))
            .unwrap_or(18.0 * dst_dpi);
        let target_font_px = (caret_h / dst_dpi * 0.86).clamp(11.0, 30.0);
        let intensity = dbfs.map(flight_intensity).unwrap_or(0.62);

        let clamped_target_bounds = target_bounds.and_then(|(l, t, r, b)| {
            let x0 = (l as f32).max(screen_bounds.0);
            let y0 = (t as f32).max(screen_bounds.1);
            let x1 = (r as f32).min(screen_bounds.2);
            let y1 = (b as f32).min(screen_bounds.3);
            (x1 - x0 >= 32.0 * dst_dpi && y1 - y0 >= 14.0 * dst_dpi).then_some((x0, y0, x1, y1))
        });
        let effective_bounds = clamped_target_bounds.unwrap_or(screen_bounds);
        let line_left = effective_bounds.0 + 6.0 * dst_dpi;
        let line_right = (effective_bounds.2 - 6.0 * dst_dpi).max(line_left + 12.0 * dst_dpi);
        let is_multiline = (effective_bounds.3 - effective_bounds.1) >= caret_h * 2.1;
        let clip_rect = clamped_target_bounds.map(|eb| {
            (
                eb.0,
                (eb.1 - 10.0 * dst_dpi).max(screen_bounds.1),
                eb.2,
                (eb.3 + 10.0 * dst_dpi).min(screen_bounds.3),
            )
        });

        let now = Instant::now();
        let font = cached_system_font();
        let space_w = font
            .map(|f| measure_text_width(f, " ", target_font_px) * dst_dpi)
            .unwrap_or(target_font_px * 0.28 * dst_dpi);

        let (mut batch_start_x, mut cursor_x, mut cursor_y) = resolve_flight_cursor(
            self.last_landing,
            now,
            tx,
            ty,
            caret_h,
            dst_dpi,
            line_left,
            line_right,
            clamped_target_bounds,
            caret_exact,
        );

        let mut base_duration = duration_override;
        if base_duration.is_none() {
            let first_origin = origins.first().copied().unwrap_or(fallback_origin);
            let dist_logical = hypot(cursor_x - first_origin.0, cursor_y - first_origin.1) / avg_dpi;
            base_duration = Some(flight_duration(dist_logical, intensity));
        }

        let crowd = pieces.len();
        let dark = !is_light_glass;

        for (index, piece) in pieces.iter().enumerate() {
            let word_w = font
                .map(|f| measure_text_width(f, &piece.word, target_font_px) * dst_dpi)
                .unwrap_or_else(|| piece.word.chars().count() as f32 * target_font_px * 0.55 * dst_dpi)
                .max(12.0 * dst_dpi);

            let spaced = cursor_x + (piece.leading_spaces as f32) * space_w;
            let start_x = if spaced + word_w > line_right {
                if is_multiline && cursor_x > line_left + 18.0 * dst_dpi {
                    let wrapped_x = line_left.min((line_right - word_w).max(line_left));
                    cursor_y = (cursor_y + caret_h * 1.15)
                        .clamp(cursor_y, (effective_bounds.3 - caret_h * 0.55).max(cursor_y));
                    batch_start_x = wrapped_x;
                    wrapped_x
                } else {
                    (line_right - word_w).max(line_left)
                }
            } else {
                spaced
            };
            cursor_x = (start_x + word_w).min(line_right);

            let strike_word_w = word_w.min((line_right - start_x).max(12.0 * dst_dpi));
            let land_center = (start_x + strike_word_w * 0.5, cursor_y);
            let from = origins.get(index).copied().unwrap_or(fallback_origin);
            let begin = now + Duration::from_secs_f32(FLIGHT_STAGGER_S * index as f32);
            let seed_index = self.flight_seq * 13 + index as i64;
            let item = ActiveFlightWord::new(
                &piece.word,
                from,
                land_center,
                strike_word_w,
                caret_h.min(30.0 * dst_dpi),
                target_font_px,
                intensity,
                base_duration,
                seed_index,
                crowd,
                accent,
                dark,
                avg_dpi,
                begin,
                false,
                clip_rect,
            );
            let typed_at = begin + Duration::from_secs_f32(item.path.duration * FLIGHT_LANDING_SHARE);
            let exact_until = begin + Duration::from_secs_f32(item.path.duration + 0.18);
            let approx_until = begin + Duration::from_secs_f32(item.path.duration + 6.0);
            self.last_landing = Some(LastLanding {
                batch_start_x,
                cursor_x,
                cursor_y,
                typed_at,
                exact_until,
                approx_until,
                target_bounds: clamped_target_bounds,
            });

            while self.flights.len() >= MAX_ACTIVE_WORDS {
                self.flights.remove(0);
            }
            self.flights.push(item);
        }

        self.flight_seq = self.flight_seq.wrapping_add(1);
        self.tick_and_present(now);
    }

    /// Convenience single-origin wrapper.
    #[allow(clippy::too_many_arguments)]
    pub fn launch(
        &mut self,
        text: &str,
        src_x: f32,
        src_y: f32,
        target_x: i32,
        target_y: i32,
        accent: AccentColor,
        is_light_glass: bool,
        dpi_scale: f32,
    ) {
        self.launch_words(
            text,
            &[],
            (src_x, src_y),
            target_x,
            target_y,
            None,
            None,
            None,
            None,
            true,
            accent,
            is_light_glass,
            dpi_scale,
        );
    }

    pub fn tick_and_present(&mut self, now: Instant) {
        if self.hwnd.is_invalid() {
            return;
        }

        self.flights.retain(|f| {
            let age = if now >= f.started_at {
                now.saturating_duration_since(f.started_at).as_secs_f32()
            } else {
                0.0
            };
            age < f.total_life_s
        });

        if self.flights.is_empty() {
            self.hide();
            return;
        }

        let Some((win_x, win_y, pixmap)) = render_flights_composite(&self.flights, now) else {
            // Words might all be in stagger delay (`now < started_at`); keep overlay alive until ready.
            return;
        };

        let w = pixmap.width();
        let h = pixmap.height();
        if self.dib.ensure_size(w, h).is_err() {
            return;
        }
        swizzle_rgba_to_bgra(&pixmap, self.dib.bits);

        let pt_dst = POINT { x: win_x, y: win_y };
        let size = SIZE {
            cx: w as i32,
            cy: h as i32,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                HDC::default(),
                Some(&pt_dst),
                Some(&size),
                self.dib.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );

            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    win_x,
                    win_y,
                    w as i32,
                    h as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                self.visible = true;
            }
        }
    }

    pub fn hide(&mut self) {
        if self.visible && !self.hwnd.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    pub fn destroy(&mut self) {
        self.flights.clear();
        self.last_landing = None;
        self.hide();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

impl Drop for FlightOverlay {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn render_flights_composite(
    flights: &[ActiveFlightWord],
    now: Instant,
) -> Option<(i32, i32, Pixmap)> {
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;

    let mut active = Vec::with_capacity(flights.len());
    for item in flights {
        if now < item.started_at {
            continue;
        }
        let age = now.saturating_duration_since(item.started_at).as_secs_f32();
        let Some((x0, y0, x1, y1)) = item.bounds_at(age) else {
            continue;
        };
        min_x = min_x.min(x0);
        min_y = min_y.min(y0);
        max_x = max_x.max(x1);
        max_y = max_y.max(y1);
        active.push((item, age));
    }

    if active.is_empty() || min_x >= max_x || min_y >= max_y {
        return None;
    }

    let win_x = min_x.floor() as i32;
    let win_y = min_y.floor() as i32;
    let width = ((max_x - min_x).ceil() as u32).clamp(16, 3840);
    let height = ((max_y - min_y).ceil() as u32).clamp(16, 2160);
    let mut pixmap = Pixmap::new(width, height)?;
    let mut scratch = None;

    for (item, age) in active {
        item.draw_at(&mut pixmap, &mut scratch, age, win_x as f32, win_y as f32);
    }

    Some((win_x, win_y, pixmap))
}

fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1920);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1080);
        (vx, vy, vw, vh)
    }
}

fn ensure_flight_class_registered() -> Result<(), String> {
    static ONCE: Once = Once::new();
    let mut reg_err: Option<String> = None;

    ONCE.call_once(|| unsafe {
        let hinstance = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(e) => {
                reg_err = Some(format!("GetModuleHandleW failed: {e}"));
                return;
            }
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(flight_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: FLIGHT_CLASS_NAME,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_win32();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.into() {
                reg_err = Some(format!("RegisterClassExW(flight) failed: {err}"));
            }
        }
    });

    if let Some(e) = reg_err {
        Err(e)
    } else {
        Ok(())
    }
}

unsafe extern "system" fn flight_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_preserve_leading_spaces_and_path_curves_cleanly() {
        assert_eq!(
            split_flight_pieces("  Привет мир\tкак"),
            vec!["  Привет".to_string(), " мир".to_string(), "\tкак".to_string()]
        );
        let p0 = FlightWordPiece::from_piece("  мир");
        assert_eq!(p0.word, "мир");
        assert_eq!(p0.leading_spaces, 2);

        let path = FlightPath::new((100.0, 400.0), (500.0, 180.0), 0.75, 1, 1.0, None);
        assert!((0.22..=0.70).contains(&path.duration));
        let start = path.point(0.0);
        let end = path.point(path.duration);
        assert!((start.0 - 100.0).abs() < 0.01 && (start.1 - 400.0).abs() < 0.01);
        assert!((end.0 - 500.0).abs() < 0.01 && (end.1 - 180.0).abs() < 0.01);

        // Anticipatory easeOutBack launches rapidly forward and slightly overshoots past 1.0 near arrival.
        assert!(path.ease(0.5) > 0.5);
        assert!(path.ease(0.85) > 1.0);
    }

    #[test]
    fn lightning_sparks_perimeter_brightness_and_dust_match_macos() {
        let centre = (10.0, 10.0);
        for k in 0..40 {
            let (pt, normal) = perimeter(k as f32 / 40.0, centre, 30.0, 12.0, 1.0);
            assert!((hypot(normal.0, normal.1) - 1.0).abs() < 1e-5);
            assert!((pt.0 - centre.0) * normal.0 + (pt.1 - centre.1) * normal.1 > 0.0);
        }

        let vals: Vec<f32> = (0..=LIGHTNING_STEPS).map(lightning_brightness).collect();
        assert_eq!(vals[0], 1.0);
        assert_eq!(*vals.last().unwrap(), 0.0);
        assert!(vals[1] < vals[0]);
        assert!(lightning_count(0, 13) > lightning_count(LIGHTNING_STEPS - 1, 13));

        let mut arcs = 0;
        let mut across = 0;
        let mut spikes = 0;
        for step in 0..LIGHTNING_STEPS {
            for bolt in generate_sparks((50.0, 50.0), 60.0, 18.0, 13, 1, step, 1.0) {
                assert_eq!(bolt.points.len(), 5);
                if (bolt.points[0].1 - 50.0).abs() < 7.5 && (bolt.points[0].0 - 50.0).abs() < 29.0
                {
                    across += 1;
                } else if bolt.weight <= 0.8
                    && ((bolt.points[0].1 - 50.0).abs() > 9.5
                        || (bolt.points[0].0 - 50.0).abs() > 31.0)
                {
                    arcs += 1;
                } else {
                    spikes += 1;
                }
            }
        }
        assert!(across > 5 && arcs > 5 && spikes > 5);

        let outline = ribbon_outline(&[(0.0, 0.0), (10.0, 0.0), (20.0, 0.0)], 6.0, 0.75);
        assert_eq!(outline.len(), 6);
        assert!((outline[0].1 - outline[5].1 - 6.0).abs() < 1e-5);
        assert!((outline[2].1 - outline[3].1 - 1.5).abs() < 1e-5);

        let dust = dissolve_dust((200.0, 100.0), 50.0, 18.0, 16, 4, 1.0);
        assert_eq!(dust.len(), 16);
        for g in &dust {
            assert!(g.life <= 0.36 + 1e-5);
        }
    }

    #[test]
    fn active_flight_renders_midflight_lightning_strike_and_dust_tail() {
        let now = Instant::now();
        let word = ActiveFlightWord::new(
            "Привет",
            (120.0, 320.0),
            (540.0, 220.0),
            56.0,
            20.0,
            15.0,
            0.78,
            Some(0.32),
            7,
            2,
            AccentColor::Sky,
            true,
            1.25,
            now - Duration::from_millis(160), // mid-flight
            false,
            None,
        );

        let (_, _, pm_mid) =
            render_flights_composite(std::slice::from_ref(&word), now)
                .expect("mid-flight should render");
        let mid_px = pm_mid.pixels().iter().filter(|p| p.alpha() > 15).count();
        assert!(mid_px > 120, "expected mid-flight word & smear pixels, got {mid_px}");

        // Advance into lightning strike phase (duration=0.32s, check at 0.35s)
        let now_strike = word.started_at + Duration::from_millis(350);
        let (_, _, pm_strike) =
            render_flights_composite(std::slice::from_ref(&word), now_strike)
                .expect("strike should render");
        let strike_px = pm_strike.pixels().iter().filter(|p| p.alpha() > 20).count();
        assert!(strike_px > 150, "expected lightning bolts & flash pixels, got {strike_px}");

        // Advance into late dust tail (0.58s)
        let now_dust = word.started_at + Duration::from_millis(580);
        if let Some((_, _, pm_dust)) = render_flights_composite(&[word], now_dust) {
            let dust_px = pm_dust.pixels().iter().filter(|p| p.alpha() > 5).count();
            assert!(dust_px > 0);
        }
    }

    #[test]
    fn landing_strike_clips_strictly_inside_target_bounds() {
        let now = Instant::now();
        let bounds_right = 520.0f32;
        let word = ActiveFlightWord::new(
            "Длинное",
            (220.0, 420.0),
            (500.0, 200.0),
            64.0,
            20.0,
            16.0,
            0.85,
            Some(0.32),
            11,
            1,
            AccentColor::Sky,
            true,
            1.0,
            now - Duration::from_millis(340),
            false,
            Some((100.0, 90.0, bounds_right, 310.0)),
        );

        let (win_x, _, pm) =
            render_flights_composite(std::slice::from_ref(&word), now)
                .expect("clipped strike should render");
        assert!(
            win_x + pm.width() as i32 <= bounds_right as i32,
            "strike pixmap right {} exceeded bounds_right {}",
            win_x + pm.width() as i32,
            bounds_right
        );
        let w = pm.width() as usize;
        for (idx, px) in pm.pixels().iter().enumerate() {
            let screen_x = win_x + (idx % w) as i32;
            if screen_x >= bounds_right as i32 {
                assert_eq!(
                    px.alpha(),
                    0,
                    "unexpected alpha {} at screen_x={screen_x} beyond right edge",
                    px.alpha()
                );
            }
        }
    }

    #[test]
    fn resolve_flight_cursor_handles_exact_and_approximate_chaining() {
        let now = Instant::now();
        let bounds = Some((180.0, 72.0, 980.0, 108.0));
        let last = LastLanding {
            batch_start_x: 300.0,
            cursor_x: 420.0,
            cursor_y: 90.0,
            typed_at: now + Duration::from_millis(250),
            exact_until: now + Duration::from_millis(450),
            approx_until: now + Duration::from_secs(6),
            target_bounds: bounds,
        };

        // 1. In-flight exact chaining before previous word has typed (tx still near batch_start_x)
        assert_eq!(
            resolve_flight_cursor(
                Some(last),
                now + Duration::from_millis(100),
                300.0,
                90.0,
                20.0,
                1.0,
                186.0,
                974.0,
                bounds,
                true,
            ),
            (300.0, 420.0, 90.0)
        );

        // 2. Fresh exact caret after typed_at (real caret moved to 432) -> uses real caret without drift
        assert_eq!(
            resolve_flight_cursor(
                Some(last),
                now + Duration::from_millis(320),
                432.0,
                90.0,
                20.0,
                1.0,
                186.0,
                974.0,
                bounds,
                true,
            ),
            (432.0, 432.0, 90.0)
        );

        // 3. Pre-repaint exact caret after typed_at but before exact_until (tx still at batch_start_x=300)
        assert_eq!(
            resolve_flight_cursor(
                Some(last),
                now + Duration::from_millis(320),
                300.0,
                90.0,
                20.0,
                1.0,
                186.0,
                974.0,
                bounds,
                true,
            ),
            (300.0, 420.0, 90.0)
        );

        // 4. Approximate caret fallback (caret_exact=false) chains smoothly across a 2s speech pause
        assert_eq!(
            resolve_flight_cursor(
                Some(last),
                now + Duration::from_secs(2),
                304.0,
                90.0,
                20.0,
                1.0,
                186.0,
                974.0,
                bounds,
                false,
            ),
            (300.0, 420.0, 90.0)
        );

        // 5. Approximate caret resets when target_bounds moves to a different input box
        let other_bounds = Some((180.0, 240.0, 980.0, 280.0));
        assert_eq!(
            resolve_flight_cursor(
                Some(last),
                now + Duration::from_secs(2),
                192.0,
                90.0,
                20.0,
                1.0,
                186.0,
                974.0,
                other_bounds,
                false,
            ),
            (192.0, 192.0, 90.0)
        );
    }
}
