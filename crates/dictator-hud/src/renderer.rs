use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use dictator_protocol::{
    AccentColor, CaptureMode, GlassStrength, HudAppearance, HudEvent, HudSize, HudTheme,
    InsertionMode, LangMode, MascotKind, WaveformStyle, APP_ATTRIBUTION, APP_DISPLAY_NAME,
};
use fontdue::{Font, FontSettings};
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, Point,
    PremultipliedColorU8, RadialGradient, SpreadMode, Stroke, Transform,
};

use crate::bubble::{draw_live_pill_inside_pixmap, LiveWordsModel};
use crate::dot_scope::{DotScopeFrame, DotScopeSimulation, DotScopeStage, DotScopeTuning};
use crate::flight::DemoFlightWord;
use crate::mascots::{draw_mascot, MascotActivity, MascotRig};
use crate::spring::Spring;
use crate::waveform::{draw_visualizer, rounded_rect_path, VisualizerKind, WaveformState};

pub const MAX_CANVAS_W_LOGICAL: f32 = 260.0;
pub const MAX_CANVAS_H_LOGICAL: f32 = 96.0;
pub const SHADOW_MARGIN_LOGICAL: f32 = 22.0;

/// Controls which direction the pill expands inside the fixed canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnchorHorizontal {
    Left,
    Center,
    #[default]
    Right,
}

/// Complete animated visual state for the Liquid Glass HUD companion.
#[derive(Debug, Clone)]
pub struct HudVisualState {
    pub event: HudEvent,
    pub appearance: HudAppearance,
    pub insertion_mode: InsertionMode,
    pub lang_mode: LangMode,
    pub sound_enabled: bool,
    pub show_live_text: bool,
    pub system_is_light: bool,
    pub pill_w: Spring,
    pub pill_alpha: Spring,
    pub viz_alpha: Spring,
    pub rig: MascotRig,
    pub waveform: WaveformState,
    pub dot_scope: DotScopeSimulation,
    pub target_level: f32,
    pub target_db: f32,
    pub smoothed_level: f32,
    pub target_bands: [f32; 9],
    pub time_s: f32,
    pub hovered: bool,
    pub anchor_h: AnchorHorizontal,
}

impl Default for HudVisualState {
    fn default() -> Self {
        let appearance = HudAppearance::default();
        let idle_w = target_pill_width(&HudEvent::Idle, &appearance);
        Self {
            event: HudEvent::Idle,
            dot_scope: DotScopeSimulation::new(DotScopeTuning::for_hud_size(appearance.hud_size)),
            appearance,
            insertion_mode: InsertionMode::default(),
            lang_mode: LangMode::default(),
            sound_enabled: true,
            show_live_text: true,
            system_is_light: false,
            pill_w: Spring::ui_morph(idle_w),
            pill_alpha: Spring::ui_morph(1.0),
            viz_alpha: Spring::ui_morph(0.0),
            rig: MascotRig::new(),
            waveform: WaveformState::new(),
            target_level: 0.0,
            target_db: -120.0,
            smoothed_level: 0.0,
            target_bands: [0.0; 9],
            time_s: 0.0,
            hovered: false,
            anchor_h: AnchorHorizontal::Right,
        }
    }
}

impl HudVisualState {
    pub fn new(show_live_text: bool) -> Self {
        Self {
            show_live_text,
            ..Self::default()
        }
    }

    pub fn from_event(event: HudEvent, show_live_text: bool) -> Self {
        let mut s = Self::new(show_live_text);
        s.apply_event(event);
        s.snap_springs();
        s
    }

    /// Snaps all morph springs to their target values (useful for static previews/tests).
    pub fn snap_springs(&mut self) {
        self.dot_scope
            .tune(DotScopeTuning::for_hud_size(self.appearance.hud_size));
        let tw = target_pill_width(&self.event, &self.appearance);
        self.pill_w.snap(tw);
        let ta = target_pill_alpha(&self.event, &self.appearance);
        self.pill_alpha.snap(ta);
        let tv = target_viz_alpha(&self.event);
        self.viz_alpha.snap(tv);
        self.rig.snap_pose(self.mascot_activity());
        let seed_stage = match &self.event {
            HudEvent::Listening { .. } => Some(DotScopeStage::Recording),
            HudEvent::Processing { .. } => Some(DotScopeStage::Processing),
            HudEvent::Done { .. } => Some(DotScopeStage::Done),
            HudEvent::Error { .. } | HudEvent::CopiedFallback { .. } => Some(DotScopeStage::Failed),
            _ => None,
        };
        if let Some(st) = seed_stage {
            self.dot_scope
                .seed_preview(0.72, st, self.appearance.hud_size);
        }
    }

    pub fn apply_event(&mut self, event: HudEvent) {
        match event {
            HudEvent::ConfigUpdate {
                appearance,
                insertion_mode,
                lang_mode,
                sound_enabled,
                show_live_text,
                ..
            } => {
                if appearance.hud_size != self.appearance.hud_size {
                    self.dot_scope
                        .tune(DotScopeTuning::for_hud_size(appearance.hud_size));
                }
                self.appearance = appearance;
                self.insertion_mode = insertion_mode;
                self.lang_mode = lang_mode;
                self.sound_enabled = sound_enabled;
                self.show_live_text = show_live_text;
                if matches!(self.event, HudEvent::Hidden) && self.appearance.always_visible_idle {
                    self.event = HudEvent::Idle;
                } else if matches!(self.event, HudEvent::Idle)
                    && !self.appearance.always_visible_idle
                {
                    self.event = HudEvent::Hidden;
                }
            }
            HudEvent::TextFlight { .. }
            | HudEvent::MicTestLevel { .. }
            | HudEvent::HistoryUpdate { .. } => {
                // Handled by FlightOverlay / SettingsWindow; main pill keeps its current state.
                return;
            }
            HudEvent::Listening {
                mode,
                level,
                db,
                bands,
                partial,
                committed,
                volatile,
                sent_words,
            } => {
                let was_listening = matches!(self.event, HudEvent::Listening { .. });
                if !was_listening {
                    self.dot_scope.restart(false);
                }
                self.target_level = level.clamp(0.0, 1.0);
                self.target_db = if db <= -119.5 && self.target_level > 0.01 {
                    -58.0 + 30.0 * self.target_level
                } else {
                    db
                };
                self.target_bands = bands;
                self.event = HudEvent::Listening {
                    mode,
                    level: self.target_level,
                    db: self.target_db,
                    bands,
                    partial,
                    committed,
                    volatile,
                    sent_words,
                };
            }
            HudEvent::Done { text } => {
                self.target_level = 0.0;
                self.target_db = -120.0;
                self.target_bands = [0.0; 9];
                self.rig.trigger_celebrate();
                self.event = HudEvent::Done { text };
            }
            other => {
                self.target_level = 0.0;
                self.target_db = -120.0;
                self.target_bands = [0.0; 9];
                self.event = other;
            }
        }

        self.pill_w
            .set_target(target_pill_width(&self.event, &self.appearance));
        self.pill_alpha
            .set_target(target_pill_alpha(&self.event, &self.appearance));
        self.viz_alpha.set_target(target_viz_alpha(&self.event));
    }

    pub fn set_appearance(&mut self, appearance: HudAppearance) {
        if appearance.hud_size != self.appearance.hud_size {
            self.dot_scope
                .tune(DotScopeTuning::for_hud_size(appearance.hud_size));
        }
        self.appearance = appearance;
        if matches!(self.event, HudEvent::Hidden) && self.appearance.always_visible_idle {
            self.event = HudEvent::Idle;
        } else if matches!(self.event, HudEvent::Idle) && !self.appearance.always_visible_idle {
            self.event = HudEvent::Hidden;
        }
        self.pill_w
            .set_target(target_pill_width(&self.event, &self.appearance));
        self.pill_alpha
            .set_target(target_pill_alpha(&self.event, &self.appearance));
        self.viz_alpha.set_target(target_viz_alpha(&self.event));
    }

    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let dt = dt.min(0.25);
        let anim_dt = dt.min(0.05);
        self.time_s += dt;

        let rate = if self.target_level > self.smoothed_level {
            22.0
        } else {
            9.0
        };
        self.smoothed_level +=
            (self.target_level - self.smoothed_level) * (rate * anim_dt).min(1.0);

        self.pill_w.step(anim_dt);
        self.pill_alpha.step(anim_dt);
        self.viz_alpha.step(anim_dt);

        let activity = self.mascot_activity();
        self.rig
            .step(dt, activity, self.smoothed_level, self.hovered);

        if self.appearance.waveform_style == WaveformStyle::DotScope {
            let (dot_stage, dot_visible) = match &self.event {
                HudEvent::Listening { .. } => (DotScopeStage::Recording, true),
                HudEvent::Processing { .. } => (DotScopeStage::Processing, true),
                HudEvent::Done { .. } => (DotScopeStage::Done, true),
                HudEvent::Error { .. } | HudEvent::CopiedFallback { .. } => {
                    (DotScopeStage::Failed, true)
                }
                _ => (DotScopeStage::Done, false),
            };
            self.dot_scope.advance(
                dt,
                DotScopeFrame {
                    stage: dot_stage,
                    visible: dot_visible,
                    loudness: self.target_db,
                    reduce_motion: false,
                },
            );
        } else {
            let is_listening = matches!(self.event, HudEvent::Listening { .. });
            self.waveform
                .step(anim_dt, &self.target_bands, self.smoothed_level, is_listening);
            if !self.dot_scope.settled() {
                self.dot_scope.advance(
                    dt,
                    DotScopeFrame {
                        stage: DotScopeStage::Done,
                        visible: false,
                        loudness: -120.0,
                        reduce_motion: false,
                    },
                );
            }
        }
    }

    pub fn mascot_activity(&self) -> MascotActivity {
        match &self.event {
            HudEvent::Listening { .. } => MascotActivity::Listening,
            HudEvent::Processing { .. } => MascotActivity::Processing,
            HudEvent::Done { .. } => MascotActivity::Done,
            HudEvent::Error { .. } | HudEvent::CopiedFallback { .. } => MascotActivity::Error,
            _ => MascotActivity::Idle,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.pill_alpha.value > 0.015 || self.pill_alpha.target > 0.015
    }

    pub fn needs_high_fps(&self) -> bool {
        !matches!(self.event, HudEvent::Idle | HudEvent::Hidden)
            || !self.dot_scope.settled()
            || !self.pill_w.is_settled(0.15, 0.25)
            || !self.pill_alpha.is_settled(0.01, 0.02)
            || !self.viz_alpha.is_settled(0.01, 0.02)
            || self.hovered
            || self.rig.needs_high_fps()
    }

    pub fn current_pill_rect_logical(&self) -> (f32, f32, f32, f32) {
        let h = self.appearance.hud_size.pill_height_logical();
        let w = self.pill_w.value.max(h);
        let y = (MAX_CANVAS_H_LOGICAL - h) * 0.5;
        let x = match self.anchor_h {
            AnchorHorizontal::Left => SHADOW_MARGIN_LOGICAL,
            AnchorHorizontal::Center => (MAX_CANVAS_W_LOGICAL - w) * 0.5,
            AnchorHorizontal::Right => MAX_CANVAS_W_LOGICAL - SHADOW_MARGIN_LOGICAL - w,
        };
        (x, y, w, h)
    }

    pub fn mascot_center_logical(&self) -> (f32, f32) {
        let (px, py, _pw, ph) = self.current_pill_rect_logical();
        (px + ph * 0.5, py + ph * 0.5)
    }

    pub fn is_light_glass(&self) -> bool {
        match self.appearance.hud_theme {
            HudTheme::Auto => self.system_is_light,
            HudTheme::Light => true,
            HudTheme::Dark | HudTheme::Warm => false,
        }
    }
}

fn target_pill_width(event: &HudEvent, appearance: &HudAppearance) -> f32 {
    let h = appearance.hud_size.pill_height_logical();
    match event {
        HudEvent::Hidden | HudEvent::Idle | HudEvent::Cancelled => h,
        HudEvent::Listening { mode, .. } => {
            let base = match appearance.hud_size {
                HudSize::Compact => 158.0,
                HudSize::Normal => 182.0,
                HudSize::Large => 208.0,
            };
            if matches!(mode, CaptureMode::Locked) {
                base + 14.0
            } else {
                base
            }
        }
        HudEvent::Processing { .. } => {
            if appearance.waveform_style == WaveformStyle::DotScope {
                match appearance.hud_size {
                    HudSize::Compact => 122.0,
                    HudSize::Normal => 140.0,
                    HudSize::Large => 162.0,
                }
            } else {
                match appearance.hud_size {
                    HudSize::Compact => 84.0,
                    HudSize::Normal => 94.0,
                    HudSize::Large => 108.0,
                }
            }
        }
        HudEvent::Done { .. } => {
            if appearance.waveform_style == WaveformStyle::DotScope {
                match appearance.hud_size {
                    HudSize::Compact => 112.0,
                    HudSize::Normal => 128.0,
                    HudSize::Large => 148.0,
                }
            } else {
                match appearance.hud_size {
                    HudSize::Compact => 74.0,
                    HudSize::Normal => 84.0,
                    HudSize::Large => 96.0,
                }
            }
        }
        HudEvent::CopiedFallback { .. } | HudEvent::Error { .. } => match appearance.hud_size {
            HudSize::Compact => 78.0,
            HudSize::Normal => 88.0,
            HudSize::Large => 100.0,
        },
        HudEvent::ConfigUpdate { .. }
        | HudEvent::TextFlight { .. }
        | HudEvent::MicTestLevel { .. }
        | HudEvent::HistoryUpdate { .. } => h,
    }
}

fn target_pill_alpha(event: &HudEvent, appearance: &HudAppearance) -> f32 {
    match event {
        HudEvent::Hidden => 0.0,
        HudEvent::Idle if !appearance.always_visible_idle => 0.0,
        _ => 1.0,
    }
}

fn target_viz_alpha(event: &HudEvent) -> f32 {
    match event {
        HudEvent::Listening { .. }
        | HudEvent::Processing { .. }
        | HudEvent::Done { .. }
        | HudEvent::CopiedFallback { .. }
        | HudEvent::Error { .. } => 1.0,
        _ => 0.0,
    }
}

/// Geometry & visibility metadata produced alongside a rendered HUD frame.
#[derive(Debug, Clone, Copy)]
pub struct RenderedHudMeta {
    /// Pill geometry in physical pixels (relative to `pixmap` origin) for Composition clipping.
    pub pill_px: (f32, f32, f32, f32),
    /// Pill geometry in logical DIPs.
    pub pill_logical: (f32, f32, f32, f32),
    pub show_backdrop: bool,
}

/// Output frame from [`render_hud_frame`], carrying the pixel buffer and exact pill geometry.
pub struct RenderedHudFrame {
    pub pixmap: Pixmap,
    /// Pill geometry in physical pixels (relative to `pixmap` origin) for Composition clipping.
    pub pill_px: (f32, f32, f32, f32),
    /// Pill geometry in logical DIPs.
    pub pill_logical: (f32, f32, f32, f32),
    pub show_backdrop: bool,
}

/// Renders the fixed-size HUD canvas (`260×96` logical px × `dpi_scale`) reusing `scratch`
/// when its pixel dimensions already match (zero per-frame heap allocation).
pub fn render_hud_frame_reusing(
    scratch: &mut Option<Pixmap>,
    state: &HudVisualState,
    dpi_scale: f32,
    backdrop_active: bool,
) -> Option<RenderedHudMeta> {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };

    let px_w = (MAX_CANVAS_W_LOGICAL * scale).round().max(1.0) as u32;
    let px_h = (MAX_CANVAS_H_LOGICAL * scale).round().max(1.0) as u32;
    let needs_alloc = scratch
        .as_ref()
        .is_none_or(|pm| pm.width() != px_w || pm.height() != px_h);
    if needs_alloc {
        *scratch = Pixmap::new(px_w, px_h);
    }
    let pixmap = scratch.as_mut()?;
    if !needs_alloc {
        pixmap.fill(Color::TRANSPARENT);
    }

    let alpha_master = state.pill_alpha.value.clamp(0.0, 1.0);
    let (px, py, pw, ph) = state.current_pill_rect_logical();
    if alpha_master <= 0.015 {
        return Some(RenderedHudMeta {
            pill_px: (px * scale, py * scale, pw * scale, ph * scale),
            pill_logical: (px, py, pw, ph),
            show_backdrop: false,
        });
    }

    draw_pill_inside_pixmap(
        pixmap,
        state,
        px,
        py,
        pw,
        ph,
        alpha_master,
        scale,
        backdrop_active,
    );

    Some(RenderedHudMeta {
        pill_px: (px * scale, py * scale, pw * scale, ph * scale),
        pill_logical: (px, py, pw, ph),
        show_backdrop: backdrop_active && alpha_master > 0.25,
    })
}

/// Renders the fixed-size HUD canvas (`260×96` logical px × `dpi_scale`).
///
/// When `backdrop_active` is `true`, glass fills use translucent alpha (`~0.16..0.42`) so the
/// live `Windows.UI.Composition` `HostBackdropBrush` shines cleanly through.
pub fn render_hud_frame(
    state: &HudVisualState,
    dpi_scale: f32,
    backdrop_active: bool,
) -> Option<RenderedHudFrame> {
    let mut scratch = None;
    let meta = render_hud_frame_reusing(&mut scratch, state, dpi_scale, backdrop_active)?;
    Some(RenderedHudFrame {
        pixmap: scratch?,
        pill_px: meta.pill_px,
        pill_logical: meta.pill_logical,
        show_backdrop: meta.show_backdrop,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_pill_inside_pixmap(
    pixmap: &mut Pixmap,
    state: &HudVisualState,
    px: f32,
    py: f32,
    pw: f32,
    ph: f32,
    alpha_master: f32,
    scale: f32,
    backdrop_active: bool,
) {
    let xform = Transform::from_scale(scale, scale);
    let r = ph * 0.5;
    let is_light = state.is_light_glass();
    let accent = state.appearance.accent_color;
    let (ar, ag, ab) = accent.rgb();
    let is_locked = matches!(
        state.event,
        HudEvent::Listening {
            mode: CaptureMode::Locked,
            ..
        }
    );
    let is_error = matches!(state.event, HudEvent::Error { .. });

    // 1. Soft multi-layered outer drop shadow (ambient + key)
    let shadow_layers = [
        (0.0f32, 4.5f32, 6.0f32, 16.0f32),
        (0.0f32, 2.5f32, 3.0f32, 26.0f32),
        (0.0f32, 1.0f32, 1.2f32, 34.0f32),
    ];
    for (ox, oy, expand, a) in shadow_layers {
        if let Some(sh) = rounded_rect_path(
            px - expand + ox,
            py - expand + oy,
            pw + expand * 2.0,
            ph + expand * 2.0,
            r + expand,
        ) {
            let mut sp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            sp.set_color_rgba8(6, 10, 18, (a * alpha_master) as u8);
            pixmap.fill_path(&sh, &sp, FillRule::Winding, xform, None);
        }
    }

    // Subtle accent outer glow when Locked or Listening strongly
    if is_locked || matches!(state.event, HudEvent::Listening { .. }) || is_error {
        let (gr, gg, gb, base_a) = if is_error {
            (239u8, 68u8, 68u8, 52.0)
        } else if is_locked {
            (ar, ag, ab, 60.0)
        } else {
            (ar, ag, ab, 24.0 + state.smoothed_level * 30.0)
        };
        if let Some(glow) = rounded_rect_path(px - 2.4, py - 2.4, pw + 4.8, ph + 4.8, r + 2.4) {
            let mut gp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            gp.set_color_rgba8(gr, gg, gb, (base_a * alpha_master) as u8);
            pixmap.fill_path(&glow, &gp, FillRule::Winding, xform, None);
        }
    }

    // 2. Adaptive Liquid Glass surface tint gradient
    if let Some(pill) = rounded_rect_path(px, py, pw, ph, r) {
        let (top_rgb, bot_rgb, base_alpha) =
            glass_tint_palette(&state.appearance, state.system_is_light, backdrop_active);

        let top_a = ((base_alpha.0 as f32) * alpha_master).round().clamp(0.0, 255.0) as u8;
        let bot_a = ((base_alpha.1 as f32) * alpha_master).round().clamp(0.0, 255.0) as u8;

        let mut fill_paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(px, py),
            Point::from_xy(px, py + ph),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(top_rgb.0, top_rgb.1, top_rgb.2, top_a)),
                GradientStop::new(1.0, Color::from_rgba8(bot_rgb.0, bot_rgb.1, bot_rgb.2, bot_a)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fill_paint.shader = grad;
        } else {
            fill_paint.set_color_rgba8(top_rgb.0, top_rgb.1, top_rgb.2, top_a);
        }
        pixmap.fill_path(&pill, &fill_paint, FillRule::Winding, xform, None);

        // 3. Subtle top caustic highlight inside glass
        if let Some(caustic) =
            rounded_rect_path(px + 2.5, py + 1.2, pw - 5.0, ph * 0.44, (r - 1.5).max(3.0))
        {
            let caustic_a = if is_light { 72.0 } else { 32.0 } * alpha_master;
            if let Some(c_grad) = LinearGradient::new(
                Point::from_xy(px, py + 1.2),
                Point::from_xy(px, py + ph * 0.45),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, caustic_a as u8)),
                    GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let cp = Paint {
                    shader: c_grad,
                    anti_alias: true,
                    ..Default::default()
                };
                pixmap.fill_path(&caustic, &cp, FillRule::Winding, xform, None);
            }
        }

        // 4. Crisp 0.75px specular hairline rim gradient
        let rim_top = if is_locked {
            Color::from_rgba8(
                ((255.0 * 0.45) + ar as f32 * 0.55) as u8,
                ((255.0 * 0.45) + ag as f32 * 0.55) as u8,
                ((255.0 * 0.45) + ab as f32 * 0.55) as u8,
                (190.0 * alpha_master) as u8,
            )
        } else if is_light {
            Color::from_rgba8(255, 255, 255, (205.0 * alpha_master) as u8)
        } else {
            Color::from_rgba8(255, 255, 255, (128.0 * alpha_master) as u8)
        };
        let rim_bot = if is_locked {
            Color::from_rgba8(ar, ag, ab, (130.0 * alpha_master) as u8)
        } else if is_light {
            Color::from_rgba8(160, 175, 198, (96.0 * alpha_master) as u8)
        } else {
            Color::from_rgba8(255, 255, 255, (34.0 * alpha_master) as u8)
        };

        let mut rim_paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if let Some(rim_grad) = LinearGradient::new(
            Point::from_xy(px, py),
            Point::from_xy(px + pw * 0.5, py + ph),
            vec![
                GradientStop::new(0.0, rim_top),
                GradientStop::new(0.55, Color::from_rgba8(255, 255, 255, (52.0 * alpha_master) as u8)),
                GradientStop::new(1.0, rim_bot),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            rim_paint.shader = rim_grad;
        } else {
            rim_paint.set_color(rim_top);
        }
        pixmap.stroke_path(
            &pill,
            &rim_paint,
            &Stroke {
                width: 0.75,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    // 5. Mascot on left (NO ugly orange circle frame!)
    let mascot_cx = px + ph * 0.5;
    let mascot_cy = py + ph * 0.5;
    let mascot_size = ph * 0.78;
    draw_mascot(
        pixmap,
        state.appearance.mascot,
        dictator_protocol::MascotStyle::Cartoon2d,
        state.appearance.custom_mascot_pack.as_deref(),
        &state.rig,
        state.mascot_activity(),
        accent,
        mascot_cx,
        mascot_cy,
        mascot_size,
        scale,
    );

    // 6. Right-hand visualizer (zero text labels inside the capsule!)
    let style = state.appearance.waveform_style;
    let viz_kind = match &state.event {
        HudEvent::Listening { mode, .. } => VisualizerKind::Listening {
            style,
            mode: *mode,
        },
        HudEvent::Processing { .. } => VisualizerKind::Processing { style },
        HudEvent::Done { .. } => VisualizerKind::Done { style },
        HudEvent::CopiedFallback { .. } => VisualizerKind::CopiedFallback,
        HudEvent::Error { .. } => VisualizerKind::Error { style },
        _ => VisualizerKind::None,
    };

    let viz_x = px + ph + 1.0;
    let viz_w = (pw - ph - 13.0).max(0.0);
    let viz_y = py + 4.0;
    let viz_h = (ph - 8.0).max(8.0);

    draw_visualizer(
        pixmap,
        viz_kind,
        &state.waveform,
        &state.dot_scope,
        state.smoothed_level,
        state.time_s,
        accent,
        is_light,
        viz_x,
        viz_y,
        viz_w,
        viz_h,
        state.viz_alpha.value * alpha_master,
        scale,
    );
}

pub(crate) type GlassTintPalette = ((u8, u8, u8), (u8, u8, u8), (u8, u8));

pub(crate) fn glass_tint_palette(
    appearance: &HudAppearance,
    system_is_light: bool,
    backdrop_active: bool,
) -> GlassTintPalette {
    let theme = match appearance.hud_theme {
        HudTheme::Auto => {
            if system_is_light {
                HudTheme::Light
            } else {
                HudTheme::Dark
            }
        }
        other => other,
    };

    let (top_rgb, bot_rgb) = match theme {
        HudTheme::Light => ((248, 251, 255), (228, 236, 248)),
        HudTheme::Warm => ((52, 39, 32), (34, 24, 20)),
        HudTheme::Dark | HudTheme::Auto => ((28, 34, 46), (17, 21, 30)),
    };

    // Translucent glass alpha when live Composition HostBackdropBrush is active;
    // richer frosted fallback alpha when rendered standalone via UpdateLayeredWindow.
    let alphas = if backdrop_active {
        match (theme, appearance.glass_strength) {
            (HudTheme::Light, GlassStrength::Subtle) => (48, 36),
            (HudTheme::Light, GlassStrength::Balanced) => (76, 58),
            (HudTheme::Light, GlassStrength::Frosted) => (108, 88),
            (_, GlassStrength::Subtle) => (46, 38),
            (_, GlassStrength::Balanced) => (74, 62),
            (_, GlassStrength::Frosted) => (108, 94),
        }
    } else {
        match (theme, appearance.glass_strength) {
            (HudTheme::Light, GlassStrength::Subtle) => (196, 178),
            (HudTheme::Light, GlassStrength::Balanced) => (218, 204),
            (HudTheme::Light, GlassStrength::Frosted) => (238, 226),
            (_, GlassStrength::Subtle) => (192, 184),
            (_, GlassStrength::Balanced) => (216, 208),
            (_, GlassStrength::Frosted) => (236, 228),
        }
    };

    (top_rgb, bot_rgb, alphas)
}

/// Loads `segoeui.ttf` (or fallback system sans font) from `%WINDIR%\Fonts` once.
pub fn cached_system_font() -> Option<&'static Font> {
    static FONT: OnceLock<Option<Font>> = OnceLock::new();
    FONT.get_or_init(|| load_font_candidates(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]))
        .as_ref()
}

/// Loads `seguisb.ttf` (or bold/sans fallback) from `%WINDIR%\Fonts` once for flying word sprites.
pub fn cached_semibold_font() -> Option<&'static Font> {
    static FONT: OnceLock<Option<Font>> = OnceLock::new();
    FONT.get_or_init(|| {
        load_font_candidates(&[
            "seguisb.ttf",
            "segoeuib.ttf",
            "segoeui.ttf",
            "arialbd.ttf",
            "arial.ttf",
        ])
    })
    .as_ref()
}

fn load_font_candidates(candidates: &[&str]) -> Option<Font> {
    let windir = std::env::var_os("WINDIR")?;
    let fonts_dir = PathBuf::from(windir).join("Fonts");
    for candidate in candidates {
        let path = fonts_dir.join(candidate);
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                return Some(font);
            }
        }
    }
    None
}

pub(crate) fn measure_text_width(font: &Font, text: &str, px: f32) -> f32 {
    text.chars().map(|ch| font.metrics(ch, px).advance_width).sum()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_line(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    logical_x: f32,
    logical_baseline_y: f32,
    logical_px: f32,
    scale: f32,
    rgb: (u8, u8, u8),
    alpha_scale: f32,
) {
    let px = logical_px * scale;
    let mut cursor_x = logical_x * scale;
    let baseline_y = logical_baseline_y * scale;
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let pixels = pixmap.pixels_mut();
    let (tr, tg, tb) = (rgb.0 as f32, rgb.1 as f32, rgb.2 as f32);

    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let gx0 = (cursor_x + metrics.xmin as f32).round() as i32;
        let gy0 = (baseline_y - metrics.height as f32 - metrics.ymin as f32).round() as i32;

        for row in 0..metrics.height {
            let py = gy0 + row as i32;
            if py < 0 || py >= ph {
                continue;
            }
            for col in 0..metrics.width {
                let px_x = gx0 + col as i32;
                if px_x < 0 || px_x >= pw {
                    continue;
                }
                let cov = bitmap[row * metrics.width + col];
                if cov == 0 {
                    continue;
                }
                let sa = (cov as f32 / 255.0) * alpha_scale;
                let inv_sa = 1.0 - sa;
                let idx = (py as usize) * (pw as usize) + (px_x as usize);
                let dst = pixels[idx];

                let out_r = (tr * sa + dst.red() as f32 * inv_sa).round().clamp(0.0, 255.0) as u8;
                let out_g = (tg * sa + dst.green() as f32 * inv_sa).round().clamp(0.0, 255.0) as u8;
                let out_b = (tb * sa + dst.blue() as f32 * inv_sa).round().clamp(0.0, 255.0) as u8;
                let out_a = (255.0 * sa + dst.alpha() as f32 * inv_sa).round().clamp(0.0, 255.0) as u8;
                if let Some(c) = PremultipliedColorU8::from_rgba(
                    out_r.min(out_a),
                    out_g.min(out_a),
                    out_b.min(out_a),
                    out_a,
                ) {
                    pixels[idx] = c;
                }
            }
        }
        cursor_x += metrics.advance_width;
    }
}

/// Composites a Liquid Glass presentation sheet over a blurred colorful wallpaper sample:
/// - Row 1: Visible built-in mascots in Idle medallions (or 5 `awoo` fox states when only `Fox` is visible)
/// - Row 2: Active Liquid Glass pill states (`Idle`, `Sleep`, `DotScope`, `Locked`, `Processing`, `Done`) in Dark & Light glass.
pub fn render_preview_sheet(out_png: &Path, dpi_scale: f32) -> Result<(), String> {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };

    let logical_w = 1040.0f32;
    let logical_h = 548.0f32;
    let px_w = (logical_w * scale).round() as u32;
    let px_h = (logical_h * scale).round() as u32;
    let mut sheet = Pixmap::new(px_w, px_h)
        .ok_or_else(|| "Failed to allocate preview sheet Pixmap".to_string())?;

    // Paint blurred colorful desktop wallpaper sample
    paint_blurred_wallpaper_backdrop(&mut sheet, logical_w, logical_h, scale);

    let font = cached_system_font();
    let xform = Transform::from_scale(scale, scale);

    if let Some(f) = font {
        let title = format!("{APP_DISPLAY_NAME} Liquid Glass HUD — {APP_ATTRIBUTION}");
        draw_text_line(
            &mut sheet,
            f,
            &title,
            34.0,
            38.0,
            16.0,
            scale,
            (255, 255, 255),
            0.94,
        );
    }

    // Row 1: Visible built-in mascots in Idle medallions, or 5 expressive states of `awoo` when solo
    let visible_mascots = MascotKind::visible();
    if visible_mascots.len() > 1 {
        let mut card_x = 58.0f32;
        for &mascot in visible_mascots {
            let mut st = HudVisualState::new(false);
            st.appearance.mascot = mascot;
            st.appearance.hud_theme = HudTheme::Dark;
            st.appearance.hud_size = HudSize::Large;
            st.snap_springs();
            draw_pill_inside_pixmap(&mut sheet, &st, card_x, 62.0, 52.0, 52.0, 1.0, scale, true);
            if let Some(f) = font {
                let lbl = mascot.label();
                let tw = measure_text_width(f, lbl, 11.5);
                draw_text_line(
                    &mut sheet,
                    f,
                    lbl,
                    card_x + 26.0 - tw * 0.5,
                    134.0,
                    11.5,
                    scale,
                    (248, 250, 255),
                    0.90,
                );
            }
            card_x += 125.0;
        }
    } else {
        #[derive(Clone, Copy)]
        enum PreviewPose {
            Idle,
            Inhale,
            Aa,
            MoonHowl,
            Happy,
            Sleep,
        }
        let states: [(&str, PreviewPose); 6] = [
            ("Idle", PreviewPose::Idle),
            ("Inhale", PreviewPose::Inhale),
            ("Aa-", PreviewPose::Aa),
            ("Woo! (awoo)", PreviewPose::MoonHowl),
            ("Happy", PreviewPose::Happy),
            ("Sleep", PreviewPose::Sleep),
        ];

        let mut card_x = 66.0f32;
        for (lbl, kind) in states {
            let mut st = HudVisualState::new(false);
            st.appearance.mascot = MascotKind::Fox;
            st.appearance.hud_theme = HudTheme::Dark;
            st.appearance.hud_size = HudSize::Large;
            match kind {
                PreviewPose::Idle => {
                    st.apply_event(HudEvent::Idle);
                    st.snap_springs();
                }
                PreviewPose::Inhale => {
                    st.apply_event(HudEvent::Listening {
                        mode: CaptureMode::Hold,
                        level: 0.12,
                        db: -42.0,
                        bands: [0.1; 9],
                        partial: String::new(),
                        committed: String::new(),
                        volatile: String::new(),
                        sent_words: 0,
                    });
                    st.rig.talk_energy = 0.12;
                    st.rig.listen_elapsed_s = 0.10;
                    st.snap_springs();
                }
                PreviewPose::Aa => {
                    st.apply_event(HudEvent::Listening {
                        mode: CaptureMode::Hold,
                        level: 0.34,
                        db: -32.0,
                        bands: [0.25; 9],
                        partial: String::new(),
                        committed: String::new(),
                        volatile: String::new(),
                        sent_words: 0,
                    });
                    st.rig.talk_energy = 0.32;
                    st.rig.listen_elapsed_s = 0.50;
                    st.rig.howl_ring_phase = 1.0;
                    st.snap_springs();
                    st.rig.tilt_rad.snap(-0.045);
                }
                PreviewPose::MoonHowl => {
                    st.apply_event(HudEvent::Idle);
                    st.rig.trigger_moon_howl();
                    st.rig.moon_howl_timer_s = 1.25;
                    st.rig.moon_howl_phase = 1.2;
                    st.rig.howl_ring_phase = 1.1;
                    st.snap_springs();
                    st.rig.tilt_rad.snap(-0.085);
                }
                PreviewPose::Happy => {
                    st.apply_event(HudEvent::Done {
                        text: "Готово".to_string(),
                    });
                    st.snap_springs();
                    st.rig.celebrate = 0.8;
                }
                PreviewPose::Sleep => {
                    st.apply_event(HudEvent::Idle);
                    st.rig.sleeping = true;
                    st.rig.was_sleeping = true;
                    st.rig.sleep_zzz_phase = 1.4;
                    st.snap_springs();
                    st.rig.tilt_rad.snap(0.055);
                }
            }
            draw_pill_inside_pixmap(&mut sheet, &st, card_x, 62.0, 52.0, 52.0, 1.0, scale, true);
            if let Some(f) = font {
                let tw = measure_text_width(f, lbl, 11.5);
                draw_text_line(
                    &mut sheet,
                    f,
                    lbl,
                    card_x + 26.0 - tw * 0.5,
                    134.0,
                    11.5,
                    scale,
                    (248, 250, 255),
                    0.90,
                );
            }
            card_x += 171.0;
        }
    }

    // Row 2: Active Liquid Glass states in Dark & Light glass featuring DotScope
    let sample_bands = [0.28, 0.52, 0.78, 0.94, 0.85, 0.96, 0.72, 0.48, 0.25];
    let demos: Vec<(&str, HudEvent, WaveformStyle, AccentColor, bool)> = vec![
        ("Idle", HudEvent::Idle, WaveformStyle::DotScope, AccentColor::Sky, false),
        ("Sleep", HudEvent::Idle, WaveformStyle::DotScope, AccentColor::Sky, true),
        (
            "DotScope",
            HudEvent::Listening {
                mode: CaptureMode::Hold,
                level: 0.72,
                db: -26.0,
                bands: sample_bands,
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            },
            WaveformStyle::DotScope,
            AccentColor::Sky,
            false,
        ),
        (
            "Locked",
            HudEvent::Listening {
                mode: CaptureMode::Locked,
                level: 0.80,
                db: -24.0,
                bands: sample_bands,
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            },
            WaveformStyle::DotScope,
            AccentColor::Amber,
            false,
        ),
        (
            "Processing",
            HudEvent::Processing {
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            },
            WaveformStyle::DotScope,
            AccentColor::Sky,
            false,
        ),
        (
            "Done",
            HudEvent::Done {
                text: "Готово".to_string(),
            },
            WaveformStyle::DotScope,
            AccentColor::Mint,
            false,
        ),
    ];

    for (row_idx, (theme, label, row_y, text_rgb)) in [
        (HudTheme::Dark, "Dark Liquid Glass", 190.0f32, (250, 252, 255)),
        (HudTheme::Light, "Light Liquid Glass", 322.0f32, (250, 252, 255)),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(f) = font {
            draw_text_line(
                &mut sheet,
                f,
                label,
                34.0,
                row_y - 10.0,
                13.5,
                scale,
                text_rgb,
                0.92,
            );
        }

        // Subtle light-wallpaper band behind Light glass row to highlight frosted refraction
        if row_idx == 1 {
            if let Some(band) = rounded_rect_path(26.0, row_y + 2.0, logical_w - 52.0, 96.0, 22.0) {
                let mut bp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                bp.set_color_rgba8(245, 248, 255, 110);
                sheet.fill_path(&band, &bp, FillRule::Winding, xform, None);
            }
        }

        let mut x = 58.0f32;
        for (name, ev, wf_style, accent, is_sleep) in &demos {
            let mut st = HudVisualState::new(false);
            st.appearance.hud_theme = theme;
            st.appearance.waveform_style = *wf_style;
            st.appearance.accent_color = *accent;
            st.appearance.mascot = MascotKind::Fox;
            st.apply_event(ev.clone());
            st.snap_springs();
            st.time_s = 0.72;
            let preview_level = if matches!(ev, HudEvent::Listening { .. }) {
                0.76
            } else {
                0.0
            };
            st.smoothed_level = preview_level;
            if *is_sleep {
                st.rig.sleeping = true;
                st.rig.was_sleeping = true;
                st.rig.sleep_zzz_phase = 1.4;
                st.rig.tilt_rad.snap(0.055);
            } else if matches!(ev, HudEvent::Processing { .. }) {
                st.rig.tilt_rad.snap(0.11);
                st.rig.gaze_x.snap(-0.35);
            }
            st.waveform.seed_preview(0.72, sample_bands, preview_level);

            let pw = target_pill_width(ev, &st.appearance);
            let ph = st.appearance.hud_size.pill_height_logical();
            draw_pill_inside_pixmap(&mut sheet, &st, x, row_y + 24.0, pw, ph, 1.0, scale, true);

            if let Some(f) = font {
                let tw = measure_text_width(f, name, 11.0);
                draw_text_line(
                    &mut sheet,
                    f,
                    name,
                    x + pw * 0.5 - tw * 0.5,
                    row_y + 84.0,
                    11.0,
                    scale,
                    if row_idx == 1 {
                        (30, 38, 52)
                    } else {
                        (236, 242, 252)
                    },
                    0.92,
                );
            }

            x += pw + 40.0;
        }
    }

    // Row 3: Authentic macOS sleek single-line Live Text Pill samples (Dark & Light)
    if let Some(f) = font {
        draw_text_line(
            &mut sheet,
            f,
            "macOS Single-Line Live Text Pill (sent / committed / volatile + left fade)",
            34.0,
            458.0,
            13.5,
            scale,
            (250, 252, 255),
            0.92,
        );
    }
    let mut live_model = LiveWordsModel::new();
    live_model.update(
        "Сначала фраза плавно появляется без откатов и стираний,",
        "а черновик мягче",
        3,
    );
    let (vis_words, clipped) = live_model.visible();
    let dark_app = HudAppearance {
        hud_theme: HudTheme::Dark,
        ..HudAppearance::default()
    };
    draw_live_pill_inside_pixmap(
        &mut sheet,
        vis_words,
        clipped,
        &[],
        &dark_app,
        false,
        58.0,
        476.0,
        420.0,
        1.0,
        scale,
    );
    let light_app = HudAppearance {
        hud_theme: HudTheme::Light,
        ..HudAppearance::default()
    };
    draw_live_pill_inside_pixmap(
        &mut sheet,
        vis_words,
        clipped,
        &[],
        &light_app,
        true,
        526.0,
        476.0,
        420.0,
        1.0,
        scale,
    );

    if let Some(parent) = out_png.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    sheet
        .save_png(out_png)
        .map_err(|e| format!("Failed to save preview PNG {}: {e}", out_png.display()))
}

/// Renders 150 deterministic `640 × 220` RGBA PNG frames (`frame_000.png`..`frame_149.png`, 30 fps × 5.0s
/// seamless loop) showcasing awoo typing live into a dark desktop editor card with flying word pills.
pub fn render_demo_frames(out_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("Failed to create demo frames dir {}: {e}", out_dir.display()))?;

    const FRAME_COUNT: usize = 150;
    const W: f32 = 640.0;
    const H: f32 = 220.0;
    const DT: f32 = 1.0 / 30.0;

    let font = cached_system_font();
    let mut hud = HudVisualState::new(false);
    hud.appearance.mascot = MascotKind::Fox;
    hud.appearance.hud_theme = HudTheme::Dark;
    hud.appearance.hud_size = HudSize::Normal;
    hud.appearance.accent_color = AccentColor::Amber;
    hud.snap_springs();

    let mut bg = Pixmap::new(W as u32, H as u32)
        .ok_or_else(|| "Failed to allocate demo backdrop".to_string())?;
    paint_blurred_wallpaper_backdrop(&mut bg, W, H, 1.0);

    // Paint static miniature editor card onto `bg` once
    let card_x = 34.0f32;
    let card_y = 20.0f32;
    let card_w = 572.0f32;
    let card_h = 122.0f32;
    if let Some(card) = rounded_rect_path(card_x, card_y, card_w, card_h, 12.0) {
        let mut fill = Paint {
            anti_alias: true,
            ..Default::default()
        };
        fill.set_color_rgba8(18, 22, 32, 232);
        bg.fill_path(&card, &fill, FillRule::Winding, Transform::identity(), None);

        let mut rim = Paint {
            anti_alias: true,
            ..Default::default()
        };
        rim.set_color_rgba8(255, 255, 255, 42);
        bg.stroke_path(
            &card,
            &rim,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }
    for (i, rgb) in [(248u8, 113u8, 113u8), (251, 191, 36), (52, 211, 153)]
        .into_iter()
        .enumerate()
    {
        if let Some(dot) = PathBuilder::from_circle(card_x + 18.0 + i as f32 * 14.0, card_y + 16.0, 4.0) {
            let mut dp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            dp.set_color_rgba8(rgb.0, rgb.1, rgb.2, 220);
            bg.fill_path(&dot, &dp, FillRule::Winding, Transform::identity(), None);
        }
    }
    if let Some(f) = font {
        draw_text_line(
            &mut bg,
            f,
            "Заметки — awoo Live",
            card_x + 68.0,
            card_y + 20.0,
            11.0,
            1.0,
            (158, 168, 186),
            0.9,
        );
    }

    let text_x = card_x + 22.0;
    let text_y = card_y + 72.0;
    let text_px = 19.0f32;

    let pill_right = 602.0f32;
    let pill_y = 156.0f32;
    let pill_h = hud.appearance.hud_size.pill_height_logical();
    let mascot_src_y = pill_y + pill_h * 0.5;

    let w1 = font
        .map(|f| measure_text_width(f, "Привет!", text_px))
        .unwrap_or(68.0);
    let w2 = font
        .map(|f| measure_text_width(f, "Привет! Диктую", text_px))
        .unwrap_or(145.0);
    let w3 = font
        .map(|f| measure_text_width(f, "Привет! Диктую прямо у курсора", text_px))
        .unwrap_or(280.0);
    let word2_w = font
        .map(|f| measure_text_width(f, "Диктую", text_px))
        .unwrap_or(68.0);
    let word3_w = font
        .map(|f| measure_text_width(f, "курсора", text_px))
        .unwrap_or(72.0);

    let f1 = DemoFlightWord::new(
        "Привет!",
        (pill_right - 165.0, mascot_src_y),
        (text_x + w1 * 0.5, text_y - 6.0),
        w1,
        22.0,
        text_px,
        AccentColor::Sky,
        1,
    );
    let f2 = DemoFlightWord::new(
        "Диктую",
        (pill_right - 175.0, mascot_src_y),
        (text_x + w2 - word2_w * 0.5, text_y - 6.0),
        word2_w,
        22.0,
        text_px,
        AccentColor::Sky,
        2,
    );
    let f3 = DemoFlightWord::new(
        "курсора",
        (pill_right - 175.0, mascot_src_y),
        (text_x + w3 - word3_w * 0.5, text_y - 6.0),
        word3_w,
        22.0,
        text_px,
        AccentColor::Sky,
        3,
    );

    let mut stage = 0u8;
    for frame_idx in 0..FRAME_COUNT {
        let t = (frame_idx as f32) * DT;
        let next_stage = if t < 0.60 {
            0
        } else if t < 1.75 {
            1
        } else if t < 3.35 {
            2
        } else if t < 3.95 {
            3
        } else if t < 4.55 {
            4
        } else {
            5
        };

        if next_stage != stage {
            stage = next_stage;
            match stage {
                0 | 5 => {
                    hud.appearance.waveform_style = WaveformStyle::DotScope;
                    hud.apply_event(HudEvent::Idle);
                }
                1 => {
                    hud.appearance.waveform_style = WaveformStyle::DotScope;
                    hud.apply_event(HudEvent::Listening {
                        mode: CaptureMode::Hold,
                        level: 0.72,
                        db: -26.0,
                        bands: [0.32, 0.56, 0.80, 0.94, 0.88, 0.96, 0.72, 0.50, 0.28],
                        partial: String::new(),
                        committed: String::new(),
                        volatile: String::new(),
                        sent_words: 0,
                    });
                }
                2 => {
                    hud.appearance.waveform_style = WaveformStyle::DotScope;
                    hud.apply_event(HudEvent::Listening {
                        mode: CaptureMode::Locked,
                        level: 0.82,
                        db: -22.0,
                        bands: [0.40, 0.68, 0.92, 0.98, 0.90, 0.95, 0.78, 0.58, 0.34],
                        partial: String::new(),
                        committed: String::new(),
                        volatile: String::new(),
                        sent_words: 0,
                    });
                }
                3 => {
                    hud.apply_event(HudEvent::Processing {
                        partial: String::new(),
                        committed: String::new(),
                        volatile: String::new(),
                        sent_words: 0,
                    });
                }
                4 => {
                    hud.apply_event(HudEvent::Done {
                        text: "Готово".to_string(),
                    });
                }
                _ => {}
            }
        }

        // Dynamic audio modulation during active listening + deterministic blink in initial Idle
        if stage == 0 {
            if (0.22..=0.38).contains(&t) {
                hud.rig.blink_active_s = 0.08;
            } else {
                hud.rig.blink_active_s = 0.0;
            }
            hud.rig.blink_countdown_s = 5.0;
        } else if stage == 1 || stage == 2 {
            let mut bands = [0.0f32; 9];
            for (i, b) in bands.iter_mut().enumerate() {
                *b = (0.35 + 0.55 * (t * 7.2 + i as f32 * 0.65).sin().abs()).clamp(0.15, 1.0);
            }
            let level = (0.58 + 0.32 * (t * 5.0).sin().abs()).clamp(0.2, 0.95);
            hud.apply_event(HudEvent::Listening {
                mode: if stage == 2 {
                    CaptureMode::Locked
                } else {
                    CaptureMode::Hold
                },
                level,
                db: crate::dot_scope::demo_loudness(t),
                bands,
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            });
        }

        hud.step(DT);

        let mut frame = bg.clone();
        let typed = if t >= 2.93 {
            "Привет! Диктую прямо у курсора"
        } else if t >= 2.33 {
            "Привет! Диктую"
        } else if t >= 1.33 {
            "Привет!"
        } else {
            ""
        };

        let typed_w = if typed.is_empty() {
            0.0
        } else {
            font.map(|f| measure_text_width(f, typed, text_px))
                .unwrap_or(0.0)
        };
        if let Some(f) = font {
            if !typed.is_empty() {
                draw_text_line(
                    &mut frame,
                    f,
                    typed,
                    text_x,
                    text_y,
                    text_px,
                    1.0,
                    (244, 248, 255),
                    1.0,
                );
            }
        }

        // Blinking editor caret (2 Hz smooth pulse)
        let caret_on = (t * 2.0).fract() < 0.62 || (1.25..3.25).contains(&t);
        if caret_on {
            let cx = text_x + typed_w + if typed.is_empty() { 0.0 } else { 2.0 };
            if let Some(caret) = rounded_rect_path(cx, text_y - 17.0, 2.2, 21.0, 1.0) {
                let mut cp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                cp.set_color_rgba8(251, 191, 36, 240);
                frame.fill_path(&caret, &cp, FillRule::Winding, Transform::identity(), None);
            }
        }

        // Pill anchored near bottom-right of demo card
        let pw = hud.pill_w.value.max(pill_h);
        let px = pill_right - pw;
        draw_pill_inside_pixmap(&mut frame, &hud, px, pill_y, pw, pill_h, 1.0, 1.0, true);

        // Flying glowing words + landing electric lightning strikes
        for (launch_t, item) in [(0.95f32, &f1), (1.95, &f2), (2.55, &f3)] {
            let elapsed = t - launch_t;
            if (0.0..0.74).contains(&elapsed) {
                item.draw_at(&mut frame, elapsed);
            }
        }

        let path = out_dir.join(format!("frame_{frame_idx:03}.png"));
        frame
            .save_png(&path)
            .map_err(|e| format!("Failed to save demo frame {}: {e}", path.display()))?;
    }

    Ok(FRAME_COUNT)
}

fn paint_blurred_wallpaper_backdrop(pixmap: &mut Pixmap, w: f32, h: f32, scale: f32) {
    let xform = Transform::from_scale(scale, scale);
    if let Some(bg_rect) = rounded_rect_path(0.0, 0.0, w, h, 0.0) {
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(24, 34, 68, 255)),
                GradientStop::new(0.45, Color::from_rgba8(64, 48, 108, 255)),
                GradientStop::new(1.0, Color::from_rgba8(22, 74, 96, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let p = Paint {
                shader: grad,
                ..Default::default()
            };
            pixmap.fill_path(&bg_rect, &p, FillRule::Winding, xform, None);
        }
    }

    let blobs = [
        (180.0, 120.0, 220.0, Color::from_rgba8(248, 113, 113, 130)),
        (520.0, 220.0, 260.0, Color::from_rgba8(56, 189, 248, 135)),
        (860.0, 140.0, 230.0, Color::from_rgba8(167, 139, 250, 130)),
        (720.0, 390.0, 240.0, Color::from_rgba8(52, 211, 153, 125)),
        (260.0, 370.0, 210.0, Color::from_rgba8(251, 191, 36, 115)),
    ];

    for (cx, cy, r, col) in blobs {
        if let Some(shader) = RadialGradient::new(
            Point::from_xy(cx, cy),
            Point::from_xy(cx, cy),
            r,
            vec![
                GradientStop::new(0.0, col),
                GradientStop::new(1.0, Color::from_rgba8(0, 0, 0, 0)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            if let Some(circle) = PathBuilder::from_circle(cx, cy, r) {
                let p = Paint {
                    shader,
                    anti_alias: true,
                    ..Default::default()
                };
                pixmap.fill_path(&circle, &p, FillRule::Winding, xform, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_aware_expansion_pins_appropriate_edge() {
        let mut st = HudVisualState {
            anchor_h: AnchorHorizontal::Right,
            ..Default::default()
        };
        let (x_idle, _, w_idle, _) = st.current_pill_rect_logical();
        let right_idle = x_idle + w_idle;

        st.apply_event(HudEvent::Listening {
            mode: CaptureMode::Hold,
            level: 0.7,
            db: -28.0,
            bands: [0.5; 9],
            partial: String::new(),
            committed: String::new(),
            volatile: String::new(),
            sent_words: 0,
        });
        st.snap_springs();
        let (x_list, _, w_list, _) = st.current_pill_rect_logical();
        let right_list = x_list + w_list;

        assert!((right_idle - right_list).abs() < 0.01);
        assert!(x_list < x_idle);

        st.anchor_h = AnchorHorizontal::Left;
        let (x_left_list, _, _, _) = st.current_pill_rect_logical();
        assert!((x_left_list - SHADOW_MARGIN_LOGICAL).abs() < 0.01);
    }

    #[test]
    fn renders_all_states_at_1x_and_125x_dpi() {
        let events = [
            HudEvent::Idle,
            HudEvent::Listening {
                mode: CaptureMode::Hold,
                level: 0.65,
                db: -28.0,
                bands: [0.4; 9],
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            },
            HudEvent::Listening {
                mode: CaptureMode::Locked,
                level: 0.85,
                db: -22.0,
                bands: [0.6; 9],
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            },
            HudEvent::Processing {
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            },
            HudEvent::Done {
                text: "Готово".to_string(),
            },
            HudEvent::CopiedFallback {
                text: "Текст".to_string(),
                reason: "Admin".to_string(),
            },
            HudEvent::Error {
                message: "Mic error".to_string(),
            },
        ];

        for ev in events {
            let mut st = HudVisualState::from_event(ev.clone(), false);
            st.step(0.016);
            let f1 = render_hud_frame(&st, 1.0, true).expect("render 1x");
            let f125 = render_hud_frame(&st, 1.25, false).expect("render 1.25x");
            assert_eq!(f1.pixmap.width(), MAX_CANVAS_W_LOGICAL as u32);
            assert_eq!(f1.pixmap.height(), MAX_CANVAS_H_LOGICAL as u32);
            assert!(f125.pixmap.width() > f1.pixmap.width());
            let non_empty = f1.pixmap.pixels().iter().filter(|p| p.alpha() > 0).count();
            assert!(non_empty > 400, "too few pixels for {ev:?}: {non_empty}");
        }
    }

    #[test]
    fn render_preview_sheet_writes_valid_png() {
        let out_path = std::env::temp_dir().join("dictator-hud-v2-preview-test.png");
        let _ = std::fs::remove_file(&out_path);
        render_preview_sheet(&out_path, 1.25).expect("render_preview_sheet");
        let bytes = std::fs::read(&out_path).expect("read preview PNG");
        assert!(bytes.len() > 2000);
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let _ = std::fs::remove_file(&out_path);
    }

    #[test]
    fn render_demo_frames_writes_150_640x220_pngs() {
        let out_dir = std::env::temp_dir().join("dictator-hud-demo-frames-test");
        let _ = std::fs::remove_dir_all(&out_dir);
        let count = render_demo_frames(&out_dir).expect("render_demo_frames");
        assert_eq!(count, 150);
        for idx in [0usize, 36, 75, 115, 149] {
            let p = out_dir.join(format!("frame_{idx:03}.png"));
            let bytes = std::fs::read(&p).expect("read demo frame");
            let pm = Pixmap::decode_png(&bytes).expect("decode demo frame PNG");
            assert_eq!(pm.width(), 640);
            assert_eq!(pm.height(), 220);
        }
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
