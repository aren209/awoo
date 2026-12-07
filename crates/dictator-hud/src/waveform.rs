use std::f32::consts::{PI, TAU};

use dictator_protocol::{AccentColor, CaptureMode, WaveformStyle};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path as SkiaPath,
    PathBuilder, Pixmap, Point, SpreadMode, Stroke, Transform,
};

use crate::dot_scope::{draw_dot_scope, DotScopeSimulation};
use crate::spring::Spring;

const FINE_BAR_COUNT: usize = 28;
const HISTORY_LEN: usize = 32;
const HISTORY_STEP_S: f32 = 0.030;

/// Smoothed multi-resolution audio envelope, fine spectral bars, and scrolling history
/// driving the 6 HUD visualizers.
#[derive(Debug, Clone)]
pub struct WaveformState {
    pub bands: [f32; 9],
    pub fine_bars: [f32; FINE_BAR_COUNT],
    pub history: [f32; HISTORY_LEN],
    pub dot_springs: [Spring; 9],
    pub phase_s: f32,
    pub energy_smooth: f32,
    history_accum: f32,
}

impl Default for WaveformState {
    fn default() -> Self {
        Self {
            bands: [0.0; 9],
            fine_bars: [0.0; FINE_BAR_COUNT],
            history: [0.0; HISTORY_LEN],
            dot_springs: [Spring::bouncy(0.0); 9],
            phase_s: 0.0,
            energy_smooth: 0.0,
            history_accum: 0.0,
        }
    }
}

impl WaveformState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn step(&mut self, dt: f32, target_bands: &[f32; 9], level: f32, active: bool) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let dt = dt.min(0.05);
        self.phase_s = (self.phase_s + dt * 7.5) % (TAU * 32.0);

        let fallback_curve = [0.42, 0.65, 0.85, 0.96, 1.0, 0.96, 0.85, 0.65, 0.42];
        let has_bands = target_bands.iter().any(|&v| v > 0.005);

        let mut max_band = 0.0f32;
        for i in 0..9 {
            let target = if !active {
                0.0
            } else if has_bands {
                let raw = target_bands[i].clamp(0.0, 1.0);
                let shimmer = 0.05 + 0.04 * (self.phase_s + i as f32 * 0.7).sin().abs();
                raw.max(level * fallback_curve[i] * 0.45)
                    .max(shimmer * (0.35 + level))
            } else {
                let wave = 0.55 + 0.45 * (self.phase_s * 1.4 + i as f32 * 0.75).sin().abs();
                (level * fallback_curve[i] * wave).clamp(0.05, 1.0)
            };

            let rate = if target > self.bands[i] { 28.0 } else { 11.0 };
            self.bands[i] += (target - self.bands[i]) * (rate * dt).min(1.0);
            max_band = max_band.max(self.bands[i]);
            self.dot_springs[i].set_target(self.bands[i]);
            self.dot_springs[i].step(dt);
        }

        let target_energy = if active {
            level.clamp(0.0, 1.0).max(max_band * 0.7)
        } else {
            0.0
        };
        let e_rate = if target_energy > self.energy_smooth {
            24.0
        } else {
            9.5
        };
        self.energy_smooth += (target_energy - self.energy_smooth) * (e_rate * dt).min(1.0);

        self.update_fine_bars(dt, active);

        if active {
            self.history_accum += dt;
            let live_sample = (self.energy_smooth * 0.65 + max_band * 0.45).clamp(0.05, 1.0);
            while self.history_accum >= HISTORY_STEP_S {
                self.history_accum -= HISTORY_STEP_S;
                self.history.copy_within(1.., 0);
                self.history[HISTORY_LEN - 1] = live_sample;
            }
        } else {
            self.history_accum = 0.0;
            let decay = (10.0 * dt).min(1.0);
            for h in &mut self.history {
                *h += (0.0 - *h) * decay;
            }
        }
    }

    fn update_fine_bars(&mut self, dt: f32, active: bool) {
        let half = (FINE_BAR_COUNT - 1) as f32 * 0.5;
        for i in 0..FINE_BAR_COUNT {
            let target = if !active {
                0.0
            } else {
                let u = (i as f32 + 0.5) / FINE_BAR_COUNT as f32;
                let lin_idx = (i as f32 / (FINE_BAR_COUNT - 1) as f32) * 8.0;
                let sym_idx = ((i as f32 - half).abs() / half) * 6.5;
                let bf = (lin_idx * 0.42 + sym_idx * 0.58).clamp(0.0, 8.0);
                let i0 = (bf.floor() as usize).min(8);
                let i1 = (i0 + 1).min(8);
                let frac = bf - i0 as f32;
                // Smoothstep cosine blend between adjacent FFT bands
                let mu = 0.5 - 0.5 * (frac * PI).cos();
                let interp = self.bands[i0] * (1.0 - mu) + self.bands[i1] * mu;
                let env = (PI * u).sin().max(0.0).powf(0.52);
                let shimmer = 0.84 + 0.16 * (self.phase_s * 1.25 + i as f32 * 0.52).sin();
                (interp * env * shimmer).clamp(0.0, 1.0)
            };

            let rate = if target > self.fine_bars[i] { 30.0 } else { 12.0 };
            self.fine_bars[i] += (target - self.fine_bars[i]) * (rate * dt).min(1.0);
        }
    }

    /// Deterministically populates all envelopes for static preview sheets and settings snapshots.
    pub fn seed_preview(&mut self, time_s: f32, bands: [f32; 9], level: f32) {
        self.bands = bands;
        self.phase_s = time_s * 7.5;
        self.energy_smooth = level.clamp(0.0, 1.0);
        for i in 0..9 {
            self.dot_springs[i].snap(bands[i]);
        }

        let half = (FINE_BAR_COUNT - 1) as f32 * 0.5;
        for i in 0..FINE_BAR_COUNT {
            let u = (i as f32 + 0.5) / FINE_BAR_COUNT as f32;
            let lin_idx = (i as f32 / (FINE_BAR_COUNT - 1) as f32) * 8.0;
            let sym_idx = ((i as f32 - half).abs() / half) * 6.5;
            let bf = (lin_idx * 0.42 + sym_idx * 0.58).clamp(0.0, 8.0);
            let i0 = (bf.floor() as usize).min(8);
            let i1 = (i0 + 1).min(8);
            let frac = bf - i0 as f32;
            let mu = 0.5 - 0.5 * (frac * PI).cos();
            let interp = bands[i0] * (1.0 - mu) + bands[i1] * mu;
            let env = (PI * u).sin().max(0.0).powf(0.52);
            let shimmer = 0.84 + 0.16 * (self.phase_s * 1.25 + i as f32 * 0.52).sin();
            self.fine_bars[i] = (interp * env * shimmer).clamp(0.0, 1.0);
        }

        for (i, slot) in self.history.iter_mut().enumerate() {
            let t = i as f32 / (HISTORY_LEN - 1) as f32;
            let phrase = (0.32 + 0.58 * (t * 9.5 + time_s * 2.1).sin().abs())
                * (0.45 + 0.55 * (t * 3.1).sin().abs());
            *slot = (phrase * (0.45 + 0.55 * level)).clamp(0.08, 1.0);
        }
    }
}

/// Visual mode for the right-hand slot of the glass pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualizerKind {
    None,
    Listening {
        style: WaveformStyle,
        mode: CaptureMode,
    },
    Processing {
        style: WaveformStyle,
    },
    Done {
        style: WaveformStyle,
    },
    CopiedFallback,
    Error {
        style: WaveformStyle,
    },
}

/// Draws the zero-text visualizer inside `(rect_x, rect_y, rect_w, rect_h)` in logical px.
#[allow(clippy::too_many_arguments)]
pub fn draw_visualizer(
    pixmap: &mut Pixmap,
    kind: VisualizerKind,
    wf: &WaveformState,
    dot_scope: &DotScopeSimulation,
    level: f32,
    time_s: f32,
    accent: AccentColor,
    is_light_glass: bool,
    rect_x: f32,
    rect_y: f32,
    rect_w: f32,
    rect_h: f32,
    alpha_scale: f32,
    dpi_scale: f32,
) {
    let alpha_scale = alpha_scale.clamp(0.0, 1.0);
    if alpha_scale <= 0.02 || rect_w <= 6.0 || rect_h <= 6.0 {
        return;
    }
    let xform = Transform::from_scale(dpi_scale, dpi_scale);

    match kind {
        VisualizerKind::None => {}
        VisualizerKind::Listening { style, mode } => {
            let lock_reserve = if matches!(mode, CaptureMode::Locked) {
                18.0
            } else {
                0.0
            };
            let viz_w = (rect_w - lock_reserve).max(18.0);
            match style {
                WaveformStyle::DotScope => draw_dot_scope(
                    pixmap,
                    dot_scope,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    viz_w,
                    rect_h,
                    alpha_scale,
                    dpi_scale,
                ),
                WaveformStyle::Bars => draw_bars(
                    pixmap,
                    wf,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    viz_w,
                    rect_h,
                    alpha_scale,
                    xform,
                ),
                WaveformStyle::Tape => draw_tape(
                    pixmap,
                    wf,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    viz_w,
                    rect_h,
                    alpha_scale,
                    xform,
                ),
                WaveformStyle::Ribbon => draw_ribbon(
                    pixmap,
                    wf,
                    level,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    viz_w,
                    rect_h,
                    alpha_scale,
                    xform,
                ),
                WaveformStyle::Wave => draw_wave(
                    pixmap,
                    wf,
                    level,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    viz_w,
                    rect_h,
                    alpha_scale,
                    xform,
                ),
                WaveformStyle::Pulse => draw_pulse(
                    pixmap,
                    wf,
                    level,
                    time_s,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    viz_w,
                    rect_h,
                    alpha_scale,
                    xform,
                ),
            }

            if matches!(mode, CaptureMode::Locked) {
                let lx = rect_x + viz_w + 9.0;
                let ly = rect_y + rect_h * 0.5;
                draw_padlock_glyph(pixmap, lx, ly, accent, is_light_glass, alpha_scale, xform);
            }
        }
        VisualizerKind::Processing { style } => {
            if style == WaveformStyle::DotScope {
                draw_dot_scope(
                    pixmap,
                    dot_scope,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    rect_w,
                    rect_h,
                    alpha_scale,
                    dpi_scale,
                );
            } else {
                draw_processing_dots(
                    pixmap,
                    time_s,
                    accent,
                    is_light_glass,
                    rect_x + rect_w * 0.5,
                    rect_y + rect_h * 0.5,
                    alpha_scale,
                    xform,
                );
            }
        }
        VisualizerKind::Done { style } => {
            if style == WaveformStyle::DotScope {
                draw_dot_scope(
                    pixmap,
                    dot_scope,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    rect_w,
                    rect_h,
                    alpha_scale,
                    dpi_scale,
                );
            } else {
                draw_done_check(
                    pixmap,
                    rect_x + rect_w * 0.5,
                    rect_y + rect_h * 0.5,
                    time_s,
                    accent,
                    alpha_scale,
                    xform,
                );
            }
        }
        VisualizerKind::CopiedFallback => {
            draw_clipboard_glyph(
                pixmap,
                rect_x + rect_w * 0.5,
                rect_y + rect_h * 0.5,
                is_light_glass,
                alpha_scale,
                xform,
            );
        }
        VisualizerKind::Error { style } => {
            if style == WaveformStyle::DotScope {
                draw_dot_scope(
                    pixmap,
                    dot_scope,
                    accent,
                    is_light_glass,
                    rect_x,
                    rect_y,
                    rect_w,
                    rect_h,
                    alpha_scale,
                    dpi_scale,
                );
            } else {
                draw_error_glyph(
                    pixmap,
                    rect_x + rect_w * 0.5,
                    rect_y + rect_h * 0.5,
                    alpha_scale,
                    xform,
                );
            }
        }
    }
}

fn core_color(accent: AccentColor, is_light_glass: bool, alpha: u8) -> Color {
    let (ar, ag, ab) = accent.rgb();
    if is_light_glass {
        Color::from_rgba8(
            (ar as f32 * 0.72) as u8,
            (ag as f32 * 0.72) as u8,
            (ab as f32 * 0.72) as u8,
            alpha,
        )
    } else {
        Color::from_rgba8(
            ((ar as f32 * 0.35) + 255.0 * 0.65) as u8,
            ((ag as f32 * 0.35) + 255.0 * 0.65) as u8,
            ((ab as f32 * 0.35) + 255.0 * 0.65) as u8,
            alpha,
        )
    }
}

fn sample_fine(wf: &WaveformState, t: f32) -> f32 {
    let idx = t.clamp(0.0, 1.0) * (FINE_BAR_COUNT - 1) as f32;
    let i0 = (idx.floor() as usize).min(FINE_BAR_COUNT - 1);
    let i1 = (i0 + 1).min(FINE_BAR_COUNT - 1);
    let frac = idx - i0 as f32;
    wf.fine_bars[i0] * (1.0 - frac) + wf.fine_bars[i1] * frac
}

/// 1. High-density studio micro-bars equalizer (`16..26` tight 2px bars).
#[allow(clippy::too_many_arguments)]
fn draw_bars(
    pixmap: &mut Pixmap,
    wf: &WaveformState,
    accent: AccentColor,
    is_light_glass: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    let count = ((w / 4.3).floor() as usize).clamp(16, 26);
    let step = w / count as f32;
    let bar_w = (step * 0.50).clamp(1.8, 2.4);
    let cy = y + h * 0.5;
    let max_bar_h = (h * 0.76).max(10.0);
    let min_bar_h = 3.0;

    for i in 0..count {
        let t = (i as f32 + 0.5) / count as f32;
        let bx = x + step * (i as f32 + 0.5) - bar_w * 0.5;
        let energy = sample_fine(wf, t).clamp(0.0, 1.0);
        let bh = min_bar_h + (max_bar_h - min_bar_h) * energy.powf(0.82);
        let by = cy - bh * 0.5;
        let r = bar_w * 0.5;

        if energy > 0.22 {
            if let Some(glow) =
                rounded_rect_path(bx - 0.9, by - 0.9, bar_w + 1.8, bh + 1.8, r + 0.8)
            {
                let mut gp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                gp.set_color_rgba8(ar, ag, ab, ((energy * 58.0) * alpha_scale) as u8);
                pixmap.fill_path(&glow, &gp, FillRule::Winding, xform, None);
            }
        }

        if let Some(bar) = rounded_rect_path(bx, by, bar_w, bh, r) {
            let core = core_color(accent, is_light_glass, (244.0 * alpha_scale) as u8);
            let edge = Color::from_rgba8(ar, ag, ab, (215.0 * alpha_scale) as u8);

            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if let Some(shader) = LinearGradient::new(
                Point::from_xy(bx, by),
                Point::from_xy(bx, by + bh),
                vec![
                    GradientStop::new(0.0, edge),
                    GradientStop::new(0.5, core),
                    GradientStop::new(1.0, edge),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                paint.shader = shader;
            } else {
                paint.set_color(edge);
            }
            pixmap.fill_path(&bar, &paint, FillRule::Winding, xform, None);
        }
    }
}

/// 2. Scrolling voice tape ("Лента речи") — WhisperFlow / Voice Memos style scrolling bars.
#[allow(clippy::too_many_arguments)]
fn draw_tape(
    pixmap: &mut Pixmap,
    wf: &WaveformState,
    accent: AccentColor,
    is_light_glass: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    let count = ((w / 3.9).floor() as usize).clamp(18, 28);
    let step = w / count as f32;
    let bar_w = (step * 0.50).clamp(1.7, 2.2);
    let cy = y + h * 0.5;
    let max_bar_h = (h * 0.74).max(10.0);
    let min_bar_h = 2.8;

    for i in 0..count {
        let t = i as f32 / (count.saturating_sub(1).max(1)) as f32;
        let hf = t * (HISTORY_LEN - 1) as f32;
        let h0 = (hf.floor() as usize).min(HISTORY_LEN - 1);
        let h1 = (h0 + 1).min(HISTORY_LEN - 1);
        let frac = hf - h0 as f32;
        let energy = (wf.history[h0] * (1.0 - frac) + wf.history[h1] * frac).clamp(0.0, 1.0);

        let edge_fade = (t / 0.24).clamp(0.28, 1.0);
        let recency_boost = if t > 0.82 { (t - 0.82) / 0.18 } else { 0.0 };
        let bh = min_bar_h + (max_bar_h - min_bar_h) * energy.powf(0.85);
        let bx = x + step * (i as f32 + 0.5) - bar_w * 0.5;
        let by = cy - bh * 0.5;
        let r = bar_w * 0.5;
        let a = alpha_scale * edge_fade;

        if recency_boost > 0.1 && energy > 0.18 {
            if let Some(glow) =
                rounded_rect_path(bx - 1.0, by - 1.0, bar_w + 2.0, bh + 2.0, r + 0.8)
            {
                let mut gp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                gp.set_color_rgba8(ar, ag, ab, ((energy * 80.0 * recency_boost) * a) as u8);
                pixmap.fill_path(&glow, &gp, FillRule::Winding, xform, None);
            }
        }

        if let Some(bar) = rounded_rect_path(bx, by, bar_w, bh, r) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if recency_boost > 0.35 {
                paint.set_color(core_color(accent, is_light_glass, (242.0 * a) as u8));
            } else {
                paint.set_color_rgba8(ar, ag, ab, (220.0 * a) as u8);
            }
            pixmap.fill_path(&bar, &paint, FillRule::Winding, xform, None);
        }
    }
}

/// 3. Layered translucent Siri-style silk ribbons ("Сири").
#[allow(clippy::too_many_arguments)]
fn draw_ribbon(
    pixmap: &mut Pixmap,
    wf: &WaveformState,
    level: f32,
    accent: AccentColor,
    is_light_glass: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    let cy = y + h * 0.5;
    let amp_max = h * 0.40;
    let pts_count = 48usize;

    let low_e = ((wf.bands[0] + wf.bands[1] + wf.bands[2]) / 3.0).clamp(0.0, 1.0);
    let mid_e = ((wf.bands[3] + wf.bands[4] + wf.bands[5]) / 3.0).clamp(0.0, 1.0);
    let high_e = ((wf.bands[6] + wf.bands[7] + wf.bands[8]) / 3.0).clamp(0.0, 1.0);
    let base_e = (wf.energy_smooth.max(level) * 0.7 + 0.12).clamp(0.12, 1.0);

    let layers = [
        // Back violet/cool complement ribbon
        (
            1.15f32,
            0.0f32,
            1.8f32,
            (low_e * 0.65 + base_e * 0.35),
            (
                ((ar as f32 * 0.55) + 120.0 * 0.45) as u8,
                ((ag as f32 * 0.55) + 100.0 * 0.45) as u8,
                ((ab as f32 * 0.55) + 255.0 * 0.45) as u8,
            ),
            78.0f32,
        ),
        // Mid cyan/mint harmonic ribbon
        (
            1.55f32,
            2.1f32,
            -2.3f32,
            (high_e * 0.65 + base_e * 0.35),
            (
                ((ar as f32 * 0.5) + 90.0 * 0.5) as u8,
                ((ag as f32 * 0.5) + 235.0 * 0.5) as u8,
                ((ab as f32 * 0.5) + 230.0 * 0.5) as u8,
            ),
            92.0f32,
        ),
        // Primary accent luminous core ribbon
        (
            1.95f32,
            4.0f32,
            2.9f32,
            (mid_e * 0.72 + base_e * 0.35),
            (ar, ag, ab),
            125.0f32,
        ),
    ];

    for (freq, phase_off, speed_mul, band_drive, rgb, fill_a) in layers {
        let mut top_pts = Vec::with_capacity(pts_count);
        let mut bot_pts = Vec::with_capacity(pts_count);
        for s in 0..pts_count {
            let t = s as f32 / (pts_count - 1) as f32;
            let px = x + t * w;
            let env = (PI * t).sin().max(0.0).powf(2.0);
            let carrier = (t * TAU * freq + wf.phase_s * speed_mul * 0.55 + phase_off).sin();
            let mod_wave = 0.55 + 0.45 * (t * TAU * 0.85 - wf.phase_s * 0.8 + phase_off).cos();
            let half_thick =
                (0.16 + band_drive * 0.84) * amp_max * env * (0.48 + 0.52 * mod_wave.abs());
            let offset = carrier * half_thick * 0.42;
            top_pts.push((px, cy + offset - half_thick * 0.68));
            bot_pts.push((px, cy + offset + half_thick * 0.68));
        }

        if let Some(ribbon_path) = closed_smooth_ribbon(&top_pts, &bot_pts) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, (fill_a * alpha_scale) as u8);
            pixmap.fill_path(&ribbon_path, &paint, FillRule::Winding, xform, None);
        }

        if let Some(ridge) = smooth_open_curve(&top_pts) {
            let mut rp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            let core = core_color(accent, is_light_glass, (185.0 * alpha_scale) as u8);
            rp.set_color(core);
            pixmap.stroke_path(
                &ridge,
                &rp,
                &Stroke {
                    width: 1.2,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                xform,
                None,
            );
        }
    }
}

/// 4. High-definition oscilloscope ("Осциллограф") with filled acoustic silhouette.
#[allow(clippy::too_many_arguments)]
fn draw_wave(
    pixmap: &mut Pixmap,
    wf: &WaveformState,
    level: f32,
    accent: AccentColor,
    is_light_glass: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    let cy = y + h * 0.5;
    let amp_max = h * 0.38;
    let pts_count = 56usize;

    let mut top_pts = Vec::with_capacity(pts_count);
    let mut bot_pts = Vec::with_capacity(pts_count);
    let mut main_pts = Vec::with_capacity(pts_count);
    let mut harm_pts = Vec::with_capacity(pts_count);

    for s in 0..pts_count {
        let t = s as f32 / (pts_count - 1) as f32;
        let px = x + t * w;
        let env = (PI * t).sin().max(0.0).powf(1.8);
        let band_e = sample_fine(wf, t);
        let amp = (0.10 + band_e * 0.88 + level * 0.18).clamp(0.0, 1.15) * amp_max * env;

        let wave1 = (t * TAU * 3.1 + wf.phase_s * 1.75).sin();
        let wave2 = (t * TAU * 5.2 - wf.phase_s * 2.3 + 1.1).sin();
        main_pts.push((px, cy + wave1 * amp));
        harm_pts.push((px, cy + wave2 * amp * 0.65));

        let env_amp = amp * (0.45 + 0.55 * wave1.abs());
        top_pts.push((px, cy - env_amp));
        bot_pts.push((px, cy + env_amp));
    }

    if let Some(fill_path) = closed_smooth_ribbon(&top_pts, &bot_pts) {
        let mut fp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(x, y),
            Point::from_xy(x, y + h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(ar, ag, ab, (18.0 * alpha_scale) as u8)),
                GradientStop::new(0.5, Color::from_rgba8(ar, ag, ab, (68.0 * alpha_scale) as u8)),
                GradientStop::new(1.0, Color::from_rgba8(ar, ag, ab, (18.0 * alpha_scale) as u8)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fp.shader = grad;
        } else {
            fp.set_color_rgba8(ar, ag, ab, (48.0 * alpha_scale) as u8);
        }
        pixmap.fill_path(&fill_path, &fp, FillRule::Winding, xform, None);
    }

    if let Some(harm_path) = smooth_open_curve(&harm_pts) {
        let mut hp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        hp.set_color_rgba8(ar, ag, ab, (110.0 * alpha_scale) as u8);
        pixmap.stroke_path(
            &harm_path,
            &hp,
            &Stroke {
                width: 1.15,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    if let Some(main_path) = smooth_open_curve(&main_pts) {
        let mut glow = Paint {
            anti_alias: true,
            ..Default::default()
        };
        glow.set_color_rgba8(ar, ag, ab, (72.0 * alpha_scale) as u8);
        pixmap.stroke_path(
            &main_path,
            &glow,
            &Stroke {
                width: 4.0,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            xform,
            None,
        );

        let mut fg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        fg.set_color(core_color(accent, is_light_glass, (245.0 * alpha_scale) as u8));
        pixmap.stroke_path(
            &main_path,
            &fg,
            &Stroke {
                width: 1.75,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            xform,
            None,
        );
    }
}

/// 5. Liquid-aurora core + concentric elliptical sound ripples ("Сияние").
#[allow(clippy::too_many_arguments)]
fn draw_pulse(
    pixmap: &mut Pixmap,
    wf: &WaveformState,
    level: f32,
    time_s: f32,
    accent: AccentColor,
    is_light_glass: bool,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let energy = wf.energy_smooth.max(level).clamp(0.08, 1.0);

    // Three expanding concentric elliptical ripples
    for k in 0..3usize {
        let u = (time_s * 0.85 + k as f32 / 3.0).fract();
        let fade = (1.0 - u).powf(1.55) * (u * 5.0).min(1.0);
        let rx = w * (0.14 + 0.34 * u) * (0.78 + 0.28 * energy);
        let ry = h * (0.14 + 0.28 * u) * (0.72 + 0.32 * energy);
        if let Some(oval) = rounded_rect_path(cx - rx, cy - ry, rx * 2.0, ry * 2.0, ry) {
            let mut rp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            rp.set_color_rgba8(ar, ag, ab, ((165.0 * fade * (0.55 + 0.45 * energy)) * alpha_scale) as u8);
            pixmap.stroke_path(
                &oval,
                &rp,
                &Stroke {
                    width: (1.7 - 0.9 * u).max(0.75),
                    ..Default::default()
                },
                xform,
                None,
            );
        }
    }

    // Breathing horizontal aurora core pill
    let core_w = w * (0.34 + 0.44 * energy);
    let core_h = (4.2 + 5.5 * energy).min(h * 0.42);
    let core_x = cx - core_w * 0.5;
    let core_y = cy - core_h * 0.5;

    if let Some(halo) = rounded_rect_path(
        core_x - 4.0,
        core_y - 3.0,
        core_w + 8.0,
        core_h + 6.0,
        (core_h + 6.0) * 0.5,
    ) {
        let mut hp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        hp.set_color_rgba8(ar, ag, ab, ((58.0 + 62.0 * energy) * alpha_scale) as u8);
        pixmap.fill_path(&halo, &hp, FillRule::Winding, xform, None);
    }

    if let Some(core) = rounded_rect_path(core_x, core_y, core_w, core_h, core_h * 0.5) {
        let mut cp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        let edge = Color::from_rgba8(ar, ag, ab, (180.0 * alpha_scale) as u8);
        let center = core_color(accent, is_light_glass, (245.0 * alpha_scale) as u8);
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(core_x, cy),
            Point::from_xy(core_x + core_w, cy),
            vec![
                GradientStop::new(0.0, edge),
                GradientStop::new(0.5, center),
                GradientStop::new(1.0, edge),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            cp.shader = grad;
        } else {
            cp.set_color(center);
        }
        pixmap.fill_path(&core, &cp, FillRule::Winding, xform, None);
    }
}

fn smooth_open_curve(pts: &[(f32, f32)]) -> Option<SkiaPath> {
    if pts.len() < 2 {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    for i in 0..(pts.len() - 1) {
        let p0 = pts[i];
        let p1 = pts[i + 1];
        let mx = (p0.0 + p1.0) * 0.5;
        let my = (p0.1 + p1.1) * 0.5;
        pb.quad_to(p0.0, p0.1, mx, my);
    }
    if let Some(last) = pts.last() {
        pb.line_to(last.0, last.1);
    }
    pb.finish()
}

fn closed_smooth_ribbon(top_pts: &[(f32, f32)], bot_pts: &[(f32, f32)]) -> Option<SkiaPath> {
    if top_pts.len() < 2 || bot_pts.len() < 2 {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(top_pts[0].0, top_pts[0].1);
    for i in 0..(top_pts.len() - 1) {
        let p0 = top_pts[i];
        let p1 = top_pts[i + 1];
        pb.quad_to(p0.0, p0.1, (p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    }
    if let Some(last_top) = top_pts.last() {
        pb.line_to(last_top.0, last_top.1);
    }
    if let Some(last_bot) = bot_pts.last() {
        pb.line_to(last_bot.0, last_bot.1);
    }
    for i in (1..bot_pts.len()).rev() {
        let p0 = bot_pts[i];
        let p1 = bot_pts[i - 1];
        pb.quad_to(p0.0, p0.1, (p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    }
    pb.line_to(bot_pts[0].0, bot_pts[0].1);
    pb.close();
    pb.finish()
}

fn draw_padlock_glyph(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    accent: AccentColor,
    is_light_glass: bool,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    if let Some(bg) = PathBuilder::from_circle(cx, cy, 8.2) {
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(ar, ag, ab, (56.0 * alpha_scale) as u8);
        pixmap.fill_path(&bg, &p, FillRule::Winding, xform, None);
    }

    let mut fg = Paint {
        anti_alias: true,
        ..Default::default()
    };
    if is_light_glass {
        fg.set_color_rgba8(32, 38, 50, (225.0 * alpha_scale) as u8);
    } else {
        fg.set_color_rgba8(255, 248, 232, (242.0 * alpha_scale) as u8);
    }

    if let Some(body) = rounded_rect_path(cx - 3.6, cy - 0.6, 7.2, 5.2, 1.3) {
        pixmap.fill_path(&body, &fg, FillRule::Winding, xform, None);
    }

    let mut pb = PathBuilder::new();
    pb.move_to(cx - 2.2, cy - 0.6);
    pb.line_to(cx - 2.2, cy - 2.6);
    pb.cubic_to(cx - 2.2, cy - 4.8, cx + 2.2, cy - 4.8, cx + 2.2, cy - 2.6);
    pb.line_to(cx + 2.2, cy - 0.6);
    if let Some(shackle) = pb.finish() {
        pixmap.stroke_path(
            &shackle,
            &fg,
            &Stroke {
                width: 1.45,
                line_cap: LineCap::Round,
                ..Default::default()
            },
            xform,
            None,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_processing_dots(
    pixmap: &mut Pixmap,
    time_s: f32,
    accent: AccentColor,
    is_light_glass: bool,
    cx: f32,
    cy: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    for i in 0..3 {
        let phase = time_s * 5.2 - i as f32 * 0.9;
        let pulse = 0.5 + 0.5 * phase.sin();
        let x = cx + (i as f32 - 1.0) * 9.5;
        let y = cy - pulse * 3.0 + 1.0;
        let r = 2.4 + pulse * 0.9;

        if let Some(dot) = PathBuilder::from_circle(x, y, r) {
            let mut paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            let a = ((145.0 + pulse * 105.0) * alpha_scale) as u8;
            if is_light_glass {
                paint.set_color_rgba8(
                    (ar as f32 * 0.55 + 18.0) as u8,
                    (ag as f32 * 0.55 + 22.0) as u8,
                    (ab as f32 * 0.55 + 32.0) as u8,
                    ((190.0 + pulse * 65.0) * alpha_scale) as u8,
                );
            } else {
                paint.set_color_rgba8(
                    ((ar as f32 * 0.45) + 255.0 * 0.55) as u8,
                    ((ag as f32 * 0.45) + 255.0 * 0.55) as u8,
                    ((ab as f32 * 0.45) + 255.0 * 0.55) as u8,
                    a,
                );
            }
            pixmap.fill_path(&dot, &paint, FillRule::Winding, xform, None);
        }
    }
}

fn draw_done_check(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    time_s: f32,
    accent: AccentColor,
    alpha_scale: f32,
    xform: Transform,
) {
    let (ar, ag, ab) = accent.rgb();
    let shimmer = 0.85 + 0.15 * (time_s * 8.0).sin();
    if let Some(halo) = PathBuilder::from_circle(cx, cy, 9.5 * shimmer) {
        let mut hp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        hp.set_color_rgba8(ar, ag, ab, (64.0 * alpha_scale) as u8);
        pixmap.fill_path(&halo, &hp, FillRule::Winding, xform, None);
    }

    if let Some(badge) = PathBuilder::from_circle(cx, cy, 7.2) {
        let mut bp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bp.set_color_rgba8(52, 211, 153, (235.0 * alpha_scale) as u8);
        pixmap.fill_path(&badge, &bp, FillRule::Winding, xform, None);
    }

    let mut pb = PathBuilder::new();
    pb.move_to(cx - 3.3, cy + 0.2);
    pb.line_to(cx - 0.8, cy + 2.7);
    pb.line_to(cx + 3.6, cy - 2.4);
    if let Some(check) = pb.finish() {
        let mut cp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        cp.set_color_rgba8(255, 255, 255, (250.0 * alpha_scale) as u8);
        pixmap.stroke_path(
            &check,
            &cp,
            &Stroke {
                width: 1.9,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            xform,
            None,
        );
    }
}

fn draw_clipboard_glyph(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    is_light_glass: bool,
    alpha_scale: f32,
    xform: Transform,
) {
    if let Some(bg) = PathBuilder::from_circle(cx, cy, 7.6) {
        let mut bp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bp.set_color_rgba8(245, 158, 11, (220.0 * alpha_scale) as u8);
        pixmap.fill_path(&bg, &bp, FillRule::Winding, xform, None);
    }

    let mut fg = Paint {
        anti_alias: true,
        ..Default::default()
    };
    if is_light_glass {
        fg.set_color_rgba8(255, 255, 255, (245.0 * alpha_scale) as u8);
    } else {
        fg.set_color_rgba8(24, 24, 27, (245.0 * alpha_scale) as u8);
    }
    if let Some(board) = rounded_rect_path(cx - 2.8, cy - 2.3, 5.6, 6.2, 1.0) {
        pixmap.stroke_path(
            &board,
            &fg,
            &Stroke {
                width: 1.35,
                ..Default::default()
            },
            xform,
            None,
        );
    }
    if let Some(clip) = rounded_rect_path(cx - 1.5, cy - 3.3, 3.0, 1.5, 0.6) {
        pixmap.fill_path(&clip, &fg, FillRule::Winding, xform, None);
    }
}

fn draw_error_glyph(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    alpha_scale: f32,
    xform: Transform,
) {
    if let Some(bg) = PathBuilder::from_circle(cx, cy, 7.6) {
        let mut bp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bp.set_color_rgba8(239, 68, 68, (230.0 * alpha_scale) as u8);
        pixmap.fill_path(&bg, &bp, FillRule::Winding, xform, None);
    }

    let mut fg = Paint {
        anti_alias: true,
        ..Default::default()
    };
    fg.set_color_rgba8(255, 255, 255, (250.0 * alpha_scale) as u8);

    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - 3.4);
    pb.line_to(cx, cy + 0.8);
    if let Some(line) = pb.finish() {
        pixmap.stroke_path(
            &line,
            &fg,
            &Stroke {
                width: 1.8,
                line_cap: LineCap::Round,
                ..Default::default()
            },
            xform,
            None,
        );
    }
    if let Some(dot) = PathBuilder::from_circle(cx, cy + 3.0, 1.0) {
        pixmap.fill_path(&dot, &fg, FillRule::Winding, xform, None);
    }
}

pub(crate) fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<SkiaPath> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let k = r * 0.552_284_8;
    let right = x + w;
    let bottom = y + h;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(right - r, y);
    pb.cubic_to(right - r + k, y, right, y + r - k, right, y + r);
    pb.line_to(right, bottom - r);
    pb.cubic_to(right, bottom - r + k, right - r + k, bottom, right - r, bottom);
    pb.line_to(x + r, bottom);
    pb.cubic_to(x + r - k, bottom, x, bottom - r + k, x, bottom - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_all_waveform_styles_and_states() {
        let mut wf = WaveformState::new();
        let bands = [0.2, 0.45, 0.7, 0.9, 1.0, 0.82, 0.55, 0.35, 0.25];
        for _ in 0..12 {
            wf.step(0.016, &bands, 0.75, true);
        }
        assert!(wf.fine_bars.iter().any(|&v| v > 0.2));
        assert!(wf.history.iter().any(|&v| v > 0.2));

        let mut seeded = WaveformState::new();
        seeded.seed_preview(0.75, bands, 0.76);
        assert!(seeded.fine_bars.iter().any(|&v| v > 0.2));
        assert!(seeded.history.iter().any(|&v| v > 0.2));

        let mut kinds: Vec<VisualizerKind> = WaveformStyle::all()
            .iter()
            .enumerate()
            .map(|(i, &style)| VisualizerKind::Listening {
                style,
                mode: if i % 2 == 0 {
                    CaptureMode::Hold
                } else {
                    CaptureMode::Locked
                },
            })
            .collect();
        kinds.extend([
            VisualizerKind::Processing {
                style: WaveformStyle::DotScope,
            },
            VisualizerKind::Processing {
                style: WaveformStyle::Bars,
            },
            VisualizerKind::Done {
                style: WaveformStyle::DotScope,
            },
            VisualizerKind::Done {
                style: WaveformStyle::Bars,
            },
            VisualizerKind::CopiedFallback,
            VisualizerKind::Error {
                style: WaveformStyle::DotScope,
            },
            VisualizerKind::Error {
                style: WaveformStyle::Bars,
            },
        ]);

        let mut dot_scope = DotScopeSimulation::default();
        dot_scope.seed_preview(0.75, crate::dot_scope::DotScopeStage::Recording, dictator_protocol::HudSize::Normal);

        for kind in kinds {
            let mut pm = Pixmap::new(140, 48).unwrap();
            draw_visualizer(
                &mut pm,
                kind,
                &wf,
                &dot_scope,
                0.75,
                0.5,
                AccentColor::Sky,
                false,
                8.0,
                4.0,
                120.0,
                40.0,
                1.0,
                1.0,
            );
            let px = pm.pixels().iter().filter(|p| p.alpha() > 0).count();
            assert!(px > 40, "visualizer {kind:?} drew only {px} pixels");
        }
    }
}
