//! Authentic macOS `TelegramMessenger/Dictator` single-line sliding & fading Live Text Pill
//! (`DictationLiveText.swift` + `DictationLiveTextView.swift`).

use std::mem::size_of;
use std::sync::Once;

use dictator_protocol::{BubbleSize, HudAppearance, HudTheme};
use fontdue::Font;
use tiny_skia::{FillRule, Paint, Pixmap, PremultipliedColorU8, Stroke, Transform};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, HDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_MOUSEACTIVATE, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};

use crate::renderer::{cached_system_font, measure_text_width, AnchorHorizontal};
use crate::spring::Spring;
use crate::waveform::rounded_rect_path;
use crate::window::{swizzle_rgba_to_bgra, DibCache};

const BUBBLE_CLASS_NAME: PCWSTR = w!("DictatorLiveTextPillWindow");
pub const LIVE_VISIBLE_CHARS: usize = 52;
const PILL_H: f32 = 30.0;
const PAD_X: f32 = 14.0;
const WORD_SPACING: f32 = 4.5;
const FONT_PX: f32 = 13.5;
const MAX_PILL_W: f32 = 440.0;
const SHADOW_PAD: f32 = 14.0;
const PILL_GAP: f32 = 4.0;
const WORD_IN_S: f32 = 0.32;
const STAGGER_S: f32 = 0.035;
const RISE_PX: f32 = 5.0;

/// Layout and typography metrics derived from [`BubbleSize`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BubbleMetrics {
    pub pill_h: f32,
    pub pad_x: f32,
    pub word_spacing: f32,
    pub font_px: f32,
    pub max_pill_w: f32,
    pub visible_chars: usize,
    pub baseline_offset: f32,
    pub rise_px: f32,
}

/// Returns typography and container dimensions for the selected [`BubbleSize`].
pub fn bubble_metrics(size: BubbleSize) -> BubbleMetrics {
    match size {
        BubbleSize::Normal => BubbleMetrics {
            pill_h: PILL_H,
            pad_x: PAD_X,
            word_spacing: WORD_SPACING,
            font_px: FONT_PX,
            max_pill_w: MAX_PILL_W,
            visible_chars: LIVE_VISIBLE_CHARS,
            baseline_offset: 19.8,
            rise_px: RISE_PX,
        },
        BubbleSize::Large => BubbleMetrics {
            pill_h: 40.0,
            pad_x: 18.0,
            word_spacing: 5.5,
            font_px: 17.5,
            max_pill_w: 600.0,
            visible_chars: 68,
            baseline_offset: 26.2,
            rise_px: 6.5,
        },
        BubbleSize::ExtraLarge => BubbleMetrics {
            pill_h: 50.0,
            pad_x: 22.0,
            word_spacing: 6.8,
            font_px: 21.5,
            max_pill_w: 780.0,
            visible_chars: 84,
            baseline_offset: 32.8,
            rise_px: 8.0,
        },
    }
}

/// A single recognized word inside the live text pill, matching `DictationLiveWord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWord {
    pub id: usize,
    pub text: String,
    pub committed: bool,
    pub sent: bool,
}

/// Tracks stable word IDs and the 52-character sliding tail window (`DictationLiveWords`).
#[derive(Debug, Clone, Default)]
pub struct LiveWordsModel {
    pub words: Vec<LiveWord>,
    next_id: usize,
    committed_text: String,
    committed_count: usize,
}

impl LiveWordsModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.words.clear();
        self.committed_text.clear();
        self.committed_count = 0;
    }

    /// Reconciles incoming `(committed, volatile, sent_words)` and returns newly added/changed word IDs.
    pub fn update(&mut self, committed: &str, volatile: &str, sent_words: usize) -> Vec<usize> {
        let same_committed = committed == self.committed_text;
        let retained = if same_committed {
            self.committed_count
        } else {
            0
        };

        for (idx, word) in self.words.iter_mut().take(retained).enumerate() {
            word.sent = idx < sent_words;
        }

        let mut incoming: Vec<(&str, bool)> = Vec::new();
        if !same_committed {
            incoming.extend(committed.split_whitespace().map(|w| (w, true)));
        }
        incoming.extend(volatile.split_whitespace().map(|w| (w, false)));

        let mut next = Vec::with_capacity(incoming.len());
        let mut fresh = Vec::new();

        for (offset, (text, is_committed)) in incoming.iter().enumerate() {
            let index = retained + offset;
            let is_sent = index < sent_words;
            if let Some(prev) = self.words.get(index) {
                if prev.text == *text {
                    next.push(LiveWord {
                        id: prev.id,
                        text: prev.text.clone(),
                        committed: *is_committed,
                        sent: is_sent,
                    });
                    continue;
                }
            }
            self.next_id += 1;
            let id = self.next_id;
            next.push(LiveWord {
                id,
                text: (*text).to_string(),
                committed: *is_committed,
                sent: is_sent,
            });
            fresh.push(id);
        }

        self.words.truncate(retained);
        self.words.extend(next);
        if !same_committed {
            self.committed_text = committed.to_string();
            self.committed_count = committed.split_whitespace().count();
        }
        fresh
    }

    /// Returns `(visible_tail_words, clipped_left)` capped around `LIVE_VISIBLE_CHARS` chars.
    pub fn visible(&self) -> (&[LiveWord], bool) {
        self.visible_with_limit(LIVE_VISIBLE_CHARS)
    }

    /// Returns `(visible_tail_words, clipped_left)` capped around `max_chars` characters.
    pub fn visible_with_limit(&self, max_chars: usize) -> (&[LiveWord], bool) {
        let mut length = 0usize;
        let mut start = self.words.len();
        while start > 0 {
            let w_len = self.words[start - 1].text.chars().count();
            let added = w_len + usize::from(start != self.words.len());
            if length + added > max_chars && start < self.words.len() {
                break;
            }
            length += added;
            start -= 1;
        }
        (&self.words[start..], start > 0)
    }
}

#[derive(Debug, Clone, Copy)]
struct WordAppearAnim {
    id: usize,
    age: f32,
}

impl WordAppearAnim {
    fn progress(self, rise_px: f32) -> (f32, f32) {
        if self.age <= 0.0 {
            return (0.0, rise_px);
        }
        let u = (self.age / WORD_IN_S).clamp(0.0, 1.0);
        let p = 1.0 - (1.0 - u).powi(3);
        (p, rise_px * (1.0 - p))
    }
}

fn measure_visible_width(
    font: Option<&Font>,
    words: &[LiveWord],
    metrics: BubbleMetrics,
) -> (Vec<f32>, f32) {
    let widths: Vec<f32> = words
        .iter()
        .map(|w| {
            font.map(|f| measure_text_width(f, &w.text, metrics.font_px).ceil())
                .unwrap_or_else(|| w.text.chars().count() as f32 * (metrics.font_px * 0.58))
        })
        .collect();
    let total = widths.iter().sum::<f32>()
        + metrics.word_spacing * (words.len().saturating_sub(1)) as f32;
    (widths, total)
}

/// Builds already committed words for a static live text pill sample.
pub(crate) fn sample_live_words(text: &str) -> Vec<LiveWord> {
    let mut model = LiveWordsModel::new();
    model.update(text, "", 0);
    model.words
}

/// Returns the logical `(width, height)` the live text pill takes for `words` at `size`.
pub(crate) fn live_pill_size(words: &[LiveWord], size: BubbleSize) -> (f32, f32) {
    let metrics = bubble_metrics(size);
    let (_, text_w) = measure_visible_width(cached_system_font(), words, metrics);
    let pill_w =
        (text_w + 2.0 * metrics.pad_x).clamp(metrics.pill_h + 16.0, metrics.max_pill_w);
    (pill_w, metrics.pill_h)
}

/// Computes the layered live pill window coordinates `(win_x, win_y, above_pill)`
/// positioned `4px` above or below `pill_screen_rect` inside `work_area`.
pub fn compute_bubble_screen_pos(
    pill_screen_rect: (f32, f32, f32, f32),
    anchor_h: AnchorHorizontal,
    work_area: RECT,
    bubble_px: (u32, u32),
    dpi_scale: f32,
) -> (i32, i32, bool) {
    let (px, py, pw, ph) = pill_screen_rect;
    let bw = bubble_px.0 as f32;
    let bh = bubble_px.1 as f32;
    let shadow_px = (SHADOW_PAD * dpi_scale).round();
    let gap_px = (PILL_GAP * dpi_scale).round();
    let margin = (6.0 * dpi_scale).round();

    let work_top = work_area.top as f32;
    let work_bottom = work_area.bottom as f32;
    let work_left = work_area.left as f32;
    let work_right = work_area.right as f32;
    let work_h = (work_bottom - work_top).max(1.0);

    let pill_cy = py + ph * 0.5;
    let above_pill = (pill_cy - work_top) / work_h >= 0.45;

    let raw_x = match anchor_h {
        AnchorHorizontal::Left => px - shadow_px,
        AnchorHorizontal::Right => (px + pw) - (bw - shadow_px),
        AnchorHorizontal::Center => (px + pw * 0.5) - bw * 0.5,
    };
    let raw_y = if above_pill {
        py - gap_px - (bh - shadow_px)
    } else {
        py + ph + gap_px - shadow_px
    };

    let min_x = work_left + margin - shadow_px;
    let max_x = (work_right - margin - bw + shadow_px).max(min_x);
    let min_y = work_top + margin - shadow_px;
    let max_y = (work_bottom - margin - bh + shadow_px).max(min_y);

    (
        raw_x.clamp(min_x, max_x).round() as i32,
        raw_y.clamp(min_y, max_y).round() as i32,
        above_pill,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_text_clipped_faded(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    logical_x: f32,
    logical_baseline_y: f32,
    logical_px: f32,
    clip_x0_logical: f32,
    clip_x1_logical: f32,
    fade_left: bool,
    scale: f32,
    rgb: (u8, u8, u8),
    alpha_scale: f32,
) {
    let alpha_scale = alpha_scale.clamp(0.0, 1.0);
    if alpha_scale <= 0.005 {
        return;
    }
    let px = logical_px * scale;
    let mut cursor_x = logical_x * scale;
    let baseline_y = logical_baseline_y * scale;
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let clip_px0 = (clip_x0_logical * scale).floor() as i32;
    let clip_px1 = (clip_x1_logical * scale).ceil() as i32;
    let inner_w = (clip_x1_logical - clip_x0_logical).max(8.0);
    let fade_w_px = (inner_w * 0.14).clamp(18.0, 48.0) * scale;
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
                if px_x < 0 || px_x >= pw || px_x < clip_px0 || px_x >= clip_px1 {
                    continue;
                }
                let cov = bitmap[row * metrics.width + col];
                if cov == 0 {
                    continue;
                }
                let edge_alpha = if fade_left {
                    let t = ((px_x as f32 - clip_px0 as f32) / fade_w_px).clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                } else {
                    1.0
                };
                if edge_alpha <= 0.005 {
                    continue;
                }
                let sa = (cov as f32 / 255.0) * alpha_scale * edge_alpha;
                let inv_sa = 1.0 - sa;
                let idx = (py as usize) * (pw as usize) + (px_x as usize);
                let dst = pixels[idx];

                let out_r = (tr * sa + dst.red() as f32 * inv_sa)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let out_g = (tg * sa + dst.green() as f32 * inv_sa)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let out_b = (tb * sa + dst.blue() as f32 * inv_sa)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let out_a = (255.0 * sa + dst.alpha() as f32 * inv_sa)
                    .round()
                    .clamp(0.0, 255.0) as u8;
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

/// Draws the sleek single-line full-capsule Live Text Pill onto an existing `Pixmap` at `(bx, by)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_live_pill_inside_pixmap(
    pixmap: &mut Pixmap,
    words: &[LiveWord],
    clipped: bool,
    anims: &[(usize, f32, f32)],
    appearance: &HudAppearance,
    system_is_light: bool,
    bx: f32,
    by: f32,
    pill_w: f32,
    alpha: f32,
    scale: f32,
) {
    let _ = draw_live_pill_inside_pixmap_with_centers(
        pixmap,
        words,
        clipped,
        anims,
        appearance,
        system_is_light,
        bx,
        by,
        pill_w,
        alpha,
        scale,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_live_pill_inside_pixmap_with_centers(
    pixmap: &mut Pixmap,
    words: &[LiveWord],
    clipped: bool,
    anims: &[(usize, f32, f32)],
    appearance: &HudAppearance,
    system_is_light: bool,
    bx: f32,
    by: f32,
    pill_w: f32,
    alpha: f32,
    scale: f32,
) -> Vec<(usize, (f32, f32))> {
    let metrics = bubble_metrics(appearance.bubble_size);
    let xform = Transform::from_scale(scale, scale);
    let r = metrics.pill_h * 0.5;
    let is_light = match appearance.hud_theme {
        HudTheme::Auto => system_is_light,
        HudTheme::Light => true,
        HudTheme::Dark | HudTheme::Warm => false,
    };

    // 1. Soft multi-layer ambient shadow matching macOS `DotScopePalette.shadow`
    for (oy, expand, sa) in [(4.0f32, 4.5f32, 16.0f32), (2.0f32, 2.2f32, 26.0f32), (0.8f32, 0.9f32, 34.0f32)] {
        if let Some(sh) = rounded_rect_path(
            bx - expand,
            by - expand + oy,
            pill_w + expand * 2.0,
            metrics.pill_h + expand * 2.0,
            r + expand,
        ) {
            let mut sp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            let s_rgb = if is_light { (20, 24, 40) } else { (0, 0, 0) };
            let mul = if is_light { 0.45 } else { 1.0 };
            sp.set_color_rgba8(s_rgb.0, s_rgb.1, s_rgb.2, (sa * mul * alpha) as u8);
            pixmap.fill_path(&sh, &sp, FillRule::Winding, xform, None);
        }
    }

    // 2. Capsule plate & subtle 0.65px rim (no triangle tail!)
    if let Some(pill_path) = rounded_rect_path(bx, by, pill_w, metrics.pill_h, r) {
        let mut fill = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if is_light {
            fill.set_color_rgba8(252, 251, 249, (245.0 * alpha) as u8);
        } else {
            fill.set_color_rgba8(17, 17, 20, (238.0 * alpha) as u8);
        }
        pixmap.fill_path(&pill_path, &fill, FillRule::Winding, xform, None);

        let mut rim = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if is_light {
            rim.set_color_rgba8(0, 0, 0, (26.0 * alpha) as u8);
        } else {
            rim.set_color_rgba8(255, 255, 255, (34.0 * alpha) as u8);
        }
        pixmap.stroke_path(
            &pill_path,
            &rim,
            &Stroke {
                width: 0.65,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    // 3. Per-word layout with three-tone opacity (sent / committed / volatile) & left alpha fade
    let font = cached_system_font();
    let (widths, text_w) = measure_visible_width(font, words, metrics);
    let inner_x0 = bx + metrics.pad_x - 4.0;
    let inner_x1 = bx + pill_w - metrics.pad_x + 4.0;
    let inner_w = (pill_w - 2.0 * metrics.pad_x).max(8.0);
    let fade_left = clipped || text_w > inner_w;
    let mut x = bx + metrics.pad_x + (inner_w - text_w).min(0.0);
    let baseline_y = by + metrics.baseline_offset;
    let center_y_px = (by + metrics.pill_h * 0.5) * scale;

    let (core_rgb, base_rgb) = if is_light {
        ((38u8, 34u8, 28u8), (98u8, 86u8, 70u8))
    } else {
        ((250u8, 247u8, 240u8), (220u8, 214u8, 200u8))
    };

    let mut word_centers = Vec::with_capacity(words.len());
    for (idx, word) in words.iter().enumerate() {
        let w = widths[idx];
        word_centers.push((word.id, ((x + w * 0.5) * scale, center_y_px)));

        if let Some(f) = font {
            let (anim_a, rise_y) = anims
                .iter()
                .find(|(id, _, _)| *id == word.id)
                .map(|&(_, a, dy)| (a, dy))
                .unwrap_or((1.0, 0.0));
            let word_alpha = if word.sent {
                0.42
            } else if word.committed {
                1.0
            } else {
                0.68
            } * anim_a
                * alpha;
            let rgb = if word.committed { core_rgb } else { base_rgb };

            if x + w >= inner_x0 - 2.0 && x <= inner_x1 + 2.0 {
                draw_text_clipped_faded(
                    pixmap,
                    f,
                    &word.text,
                    x,
                    baseline_y + rise_y,
                    metrics.font_px,
                    inner_x0,
                    inner_x1,
                    fade_left,
                    scale,
                    rgb,
                    word_alpha,
                );
            }
        }
        x += w + metrics.word_spacing;
    }
    word_centers
}

/// Renders the standalone sleek single-line Live Text Pill into a premultiplied RGBA `Pixmap`,
/// returning `(pixmap, center_local_x_px, center_local_y_px, target_pill_w_logical)`.
#[allow(clippy::too_many_arguments)]
pub fn render_live_pill_pixmap(
    words: &[LiveWord],
    clipped: bool,
    anims: &[(usize, f32, f32)],
    animated_pill_w: Option<f32>,
    appearance: &HudAppearance,
    system_is_light: bool,
    alpha: f32,
    dpi_scale: f32,
) -> Option<(Pixmap, f32, f32, f32)> {
    let (pixmap, cx, cy, target_w, _, _) = render_live_pill_pixmap_with_layout(
        words,
        clipped,
        anims,
        animated_pill_w,
        None,
        appearance,
        system_is_light,
        alpha,
        dpi_scale,
    )?;
    Some((pixmap, cx, cy, target_w))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn render_live_pill_pixmap_with_layout(
    words: &[LiveWord],
    clipped: bool,
    anims: &[(usize, f32, f32)],
    animated_pill_w: Option<f32>,
    max_pill_w_override: Option<f32>,
    appearance: &HudAppearance,
    system_is_light: bool,
    alpha: f32,
    dpi_scale: f32,
) -> Option<(Pixmap, f32, f32, f32, Vec<(usize, (f32, f32))>, (f32, f32, f32, f32))> {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.015 || words.is_empty() {
        return None;
    }
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
    let metrics = bubble_metrics(appearance.bubble_size);
    let font = cached_system_font();
    let (_, text_w) = measure_visible_width(font, words, metrics);
    let max_w = max_pill_w_override
        .unwrap_or(metrics.max_pill_w)
        .max(metrics.pill_h + 16.0);
    let target_pill_w = (text_w + 2.0 * metrics.pad_x).clamp(metrics.pill_h + 16.0, max_w);
    let pill_w = animated_pill_w
        .unwrap_or(target_pill_w)
        .clamp(metrics.pill_h, max_w);

    let canvas_w = pill_w + SHADOW_PAD * 2.0;
    let canvas_h = metrics.pill_h + SHADOW_PAD * 2.0;
    let px_w = (canvas_w * scale).round().max(1.0) as u32;
    let px_h = (canvas_h * scale).round().max(1.0) as u32;
    let mut pixmap = Pixmap::new(px_w, px_h)?;

    let word_centers = draw_live_pill_inside_pixmap_with_centers(
        &mut pixmap,
        words,
        clipped,
        anims,
        appearance,
        system_is_light,
        SHADOW_PAD,
        SHADOW_PAD,
        pill_w,
        alpha,
        scale,
    );

    let center_local_x = (SHADOW_PAD + pill_w * 0.5) * scale;
    let center_local_y = (SHADOW_PAD + metrics.pill_h * 0.5) * scale;
    let local_pill_rect = (
        SHADOW_PAD * scale,
        SHADOW_PAD * scale,
        pill_w * scale,
        metrics.pill_h * scale,
    );
    Some((
        pixmap,
        center_local_x,
        center_local_y,
        target_pill_w,
        word_centers,
        local_pill_rect,
    ))
}

/// Click-through, non-activating layered window showing the macOS-style single-line Live Text Pill.
pub struct BubbleOverlay {
    hwnd: HWND,
    dib: DibCache,
    visible: bool,
    model: LiveWordsModel,
    word_anims: Vec<WordAppearAnim>,
    has_target: bool,
    current_size: BubbleSize,
    flown_count: usize,
    last_word_centers: Vec<(usize, (f32, f32))>,
    last_pill_rect_screen: Option<(f32, f32, f32, f32)>,
    alpha: Spring,
    slide_y: Spring,
    pill_w: Spring,
    last_center_screen: Option<(f32, f32)>,
}

impl BubbleOverlay {
    pub fn new(hinstance: HINSTANCE) -> Self {
        let hwnd = match ensure_bubble_class_registered() {
            Ok(()) => unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    BUBBLE_CLASS_NAME,
                    &HSTRING::from("awoo Live Text Pill"),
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
                log::warn!("Live pill class registration failed: {err}");
                HWND::default()
            }
        };

        Self {
            hwnd,
            dib: DibCache::default(),
            visible: false,
            model: LiveWordsModel::new(),
            word_anims: Vec::new(),
            has_target: false,
            current_size: BubbleSize::default(),
            flown_count: 0,
            last_word_centers: Vec::new(),
            last_pill_rect_screen: None,
            alpha: Spring::ui_morph(0.0),
            slide_y: Spring::ui_morph(5.0),
            pill_w: Spring::ui_morph(PILL_H),
            last_center_screen: None,
        }
    }

    pub fn set_transcript(
        &mut self,
        committed: &str,
        volatile: &str,
        sent_words: usize,
        active: bool,
    ) {
        let metrics = bubble_metrics(self.current_size);
        if !active || (committed.trim().is_empty() && volatile.trim().is_empty()) {
            self.has_target = false;
            self.alpha.set_target(0.0);
            self.slide_y.set_target(metrics.rise_px);
            return;
        }

        if !self.has_target {
            if self.alpha.value <= 0.02 {
                self.pill_w.snap(metrics.pill_h);
            }
            if sent_words == 0 {
                self.flown_count = 0;
            }
        }
        let effective_sent = sent_words.max(self.flown_count);
        let fresh = self.model.update(committed, volatile, effective_sent);
        for (idx, id) in fresh.into_iter().enumerate() {
            self.word_anims.retain(|a| a.id != id);
            self.word_anims.push(WordAppearAnim {
                id,
                age: -(idx as f32) * STAGGER_S,
            });
        }

        let (visible_words, _) = self.model.visible_with_limit(metrics.visible_chars);
        let (_, text_w) = measure_visible_width(cached_system_font(), visible_words, metrics);
        let target_w = (text_w + 2.0 * metrics.pad_x).clamp(metrics.pill_h + 16.0, metrics.max_pill_w);
        self.pill_w.set_target(target_w);

        self.has_target = true;
        self.alpha.set_target(1.0);
        self.slide_y.set_target(0.0);
    }

    /// Marks up to `count` newly launched words as sent and returns each word's screen center `(x, y)`
    /// for launching flying-word animations directly from the live bubble (matching macOS `takeFlights`).
    pub fn take_flight_origins(&mut self, count: usize) -> Vec<(f32, f32)> {
        if count == 0 || !self.visible {
            return Vec::new();
        }
        let mut origins = Vec::with_capacity(count);
        let metrics = bubble_metrics(self.current_size);
        for index in self.flown_count..(self.flown_count + count) {
            if let Some(word) = self.model.words.get_mut(index) {
                word.sent = true;
                if let Some(&(_, pos)) = self.last_word_centers.iter().find(|&&(id, _)| id == word.id) {
                    origins.push(pos);
                    continue;
                }
            }
            if let Some((px, py, pw, ph)) = self.last_pill_rect_screen {
                let edge_x = if index < self.model.words.len() {
                    px + metrics.pad_x
                } else {
                    (px + pw - metrics.pad_x).max(px)
                };
                origins.push((edge_x, py + ph * 0.5));
            } else if let Some(center) = self.last_center_screen {
                origins.push(center);
            }
        }
        self.flown_count += count;
        origins
    }

    pub fn is_animating(&self) -> bool {
        self.has_target
            || self.visible
            || !self.word_anims.is_empty()
            || !self.alpha.is_settled(0.015, 0.03)
            || !self.slide_y.is_settled(0.1, 0.25)
            || !self.pill_w.is_settled(0.2, 0.5)
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn center_screen_pos(&self) -> Option<(f32, f32)> {
        self.last_center_screen
    }

    #[allow(clippy::too_many_arguments)]
    pub fn step_and_present(
        &mut self,
        dt: f32,
        pill_screen_rect: (f32, f32, f32, f32),
        _mascot_screen_x: f32,
        anchor_h: AnchorHorizontal,
        work_area: RECT,
        appearance: &HudAppearance,
        system_is_light: bool,
        dpi_scale: f32,
    ) {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.05)
        } else {
            0.016
        };
        if appearance.bubble_size != self.current_size {
            self.current_size = appearance.bubble_size;
        }
        let metrics = bubble_metrics(self.current_size);

        self.alpha.step(dt);
        self.slide_y.step(dt);
        self.pill_w.step(dt);
        for anim in &mut self.word_anims {
            anim.age += dt;
        }
        self.word_anims.retain(|a| a.age < WORD_IN_S);

        if self.hwnd.is_invalid() {
            return;
        }

        if self.alpha.value <= 0.02 && self.alpha.target <= 0.02 {
            self.hide();
            self.model.reset();
            self.word_anims.clear();
            self.flown_count = 0;
            self.last_word_centers.clear();
            self.last_pill_rect_screen = None;
            self.last_center_screen = None;
            return;
        }

        let (visible_words, clipped) = self.model.visible_with_limit(metrics.visible_chars);
        if visible_words.is_empty() {
            self.hide();
            self.last_word_centers.clear();
            self.last_pill_rect_screen = None;
            self.last_center_screen = None;
            return;
        }

        let scale = dpi_scale.clamp(0.5, 4.0);
        let work_logical_w = (work_area.right - work_area.left).max(240) as f32 / scale;
        let effective_max_w = metrics.max_pill_w.min((work_logical_w - 24.0).max(240.0));
        let (_, text_w) = measure_visible_width(cached_system_font(), visible_words, metrics);
        let target_w = (text_w + 2.0 * metrics.pad_x).clamp(metrics.pill_h + 16.0, effective_max_w);
        if (self.pill_w.target - target_w).abs() > 0.25 {
            self.pill_w.set_target(target_w);
        }

        let anim_tuples: Vec<(usize, f32, f32)> = self
            .word_anims
            .iter()
            .map(|a| {
                let (alpha_mul, dy) = a.progress(metrics.rise_px);
                (a.id, alpha_mul, dy)
            })
            .collect();

        let Some((pixmap, cx_local, cy_local, _, word_centers_local, local_pill_rect)) =
            render_live_pill_pixmap_with_layout(
                visible_words,
                clipped,
                &anim_tuples,
                Some(self.pill_w.value),
                Some(effective_max_w),
                appearance,
                system_is_light,
                self.alpha.value,
                scale,
            )
        else {
            self.hide();
            self.last_word_centers.clear();
            self.last_pill_rect_screen = None;
            return;
        };

        let (base_x, base_y, above_pill) = compute_bubble_screen_pos(
            pill_screen_rect,
            anchor_h,
            work_area,
            (pixmap.width(), pixmap.height()),
            scale,
        );

        let w = pixmap.width();
        let h = pixmap.height();
        if self.dib.ensure_size(w, h).is_err() {
            return;
        }
        swizzle_rgba_to_bgra(&pixmap, self.dib.bits);

        let slide_px = if above_pill {
            (self.slide_y.value * scale).round() as i32
        } else {
            -(self.slide_y.value * scale).round() as i32
        };
        let win_x = base_x;
        let win_y = base_y + slide_px;
        self.last_center_screen = Some((win_x as f32 + cx_local, win_y as f32 + cy_local));
        self.last_pill_rect_screen = Some((
            win_x as f32 + local_pill_rect.0,
            win_y as f32 + local_pill_rect.1,
            local_pill_rect.2,
            local_pill_rect.3,
        ));
        self.last_word_centers = word_centers_local
            .into_iter()
            .map(|(id, (lx, ly))| (id, (win_x as f32 + lx, win_y as f32 + ly)))
            .collect();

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
        self.has_target = false;
        self.model.reset();
        self.word_anims.clear();
        self.flown_count = 0;
        self.last_word_centers.clear();
        self.last_pill_rect_screen = None;
        self.last_center_screen = None;
        self.hide();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

impl Drop for BubbleOverlay {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn ensure_bubble_class_registered() -> Result<(), String> {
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
            lpfnWndProc: Some(bubble_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: BUBBLE_CLASS_NAME,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_win32();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.into() {
                reg_err = Some(format!("RegisterClassExW(live pill) failed: {err}"));
            }
        }
    });

    if let Some(e) = reg_err {
        Err(e)
    } else {
        Ok(())
    }
}

unsafe extern "system" fn bubble_wnd_proc(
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
    fn live_words_model_preserves_ids_marks_sent_and_slides_at_52_chars() {
        let mut m = LiveWordsModel::new();
        let fresh1 = m.update("", "Привет как де", 0);
        assert_eq!(fresh1.len(), 3);
        let id_privet = m.words[0].id;
        let id_kak = m.words[1].id;

        // "Привет" & "как" keep exact same IDs; "дела" changes ID; sent_words=1 marks first word
        let fresh2 = m.update("", "Привет как дела", 1);
        assert_eq!(fresh2.len(), 1);
        assert_eq!(m.words[0].id, id_privet);
        assert_eq!(m.words[1].id, id_kak);
        assert!(m.words[0].sent);
        assert!(!m.words[1].sent);
        assert!(!m.words[0].committed);

        // Long text triggers left clipping at ~52 chars
        let _ = m.update(
            "один два три четыре пять шесть семь восемь",
            "девять десять одиннадцать",
            5,
        );
        let (vis, clipped) = m.visible();
        assert!(clipped);
        let vis_chars: usize =
            vis.iter().map(|w| w.text.chars().count()).sum::<usize>() + vis.len().saturating_sub(1);
        assert!(vis_chars <= LIVE_VISIBLE_CHARS);
        assert_eq!(vis.last().unwrap().text, "одиннадцать");
        assert!(!vis.last().unwrap().committed);
    }

    #[test]
    fn places_pill_above_or_below_hud_and_clamps_inside_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (bx, by, above) = compute_bubble_screen_pos(
            (1700.0, 950.0, 190.0, 44.0),
            AnchorHorizontal::Right,
            work,
            (280, 58),
            1.0,
        );
        assert!(above);
        assert!(by < 950);
        assert!(bx + 280 <= 1920 + 14);

        let (tx, ty, above_top) = compute_bubble_screen_pos(
            (18.0, 20.0, 190.0, 44.0),
            AnchorHorizontal::Left,
            work,
            (280, 58),
            1.0,
        );
        assert!(!above_top);
        assert!(ty > 20);
        assert!(tx >= -14);
    }

    #[test]
    fn renders_sleek_single_line_pill_in_dark_and_light_themes() {
        let mut model = LiveWordsModel::new();
        model.update(
            "Отлично, диктую предложение без отката,",
            "следующее слово мягкое",
            2,
        );
        let (vis, clipped) = model.visible();
        for (theme, is_light) in [(HudTheme::Dark, false), (HudTheme::Light, true)] {
            let app = HudAppearance {
                hud_theme: theme,
                ..HudAppearance::default()
            };
            let (pm, cx, cy, target_w) =
                render_live_pill_pixmap(vis, clipped, &[], None, &app, is_light, 1.0, 1.25)
                    .expect("live pill pixmap");
            assert!(target_w > 120.0 && target_w <= MAX_PILL_W);
            // Slim single-line pill: height is (30 + 28) * 1.25 = ~73px
            assert!(pm.height() <= 80);
            assert!(cx > 0.0 && cy > 0.0);
            let non_empty = pm.pixels().iter().filter(|p| p.alpha() > 20).count();
            assert!(non_empty > 500);
        }
    }

    #[test]
    fn bubble_size_presets_scale_height_width_and_word_origins() {
        let mut model = LiveWordsModel::new();
        model.update(
            "Раз два три четыре пять",
            "шесть семь восемь",
            2,
        );
        let (vis_norm, clip_norm) = model.visible_with_limit(bubble_metrics(BubbleSize::Normal).visible_chars);
        let (vis_xl, clip_xl) = model.visible_with_limit(bubble_metrics(BubbleSize::ExtraLarge).visible_chars);

        let pm_norm = render_live_pill_pixmap(
            vis_norm,
            clip_norm,
            &[],
            None,
            &HudAppearance {
                bubble_size: BubbleSize::Normal,
                ..HudAppearance::default()
            },
            false,
            1.0,
            1.0,
        )
        .expect("normal bubble");
        let pm_large = render_live_pill_pixmap(
            vis_norm,
            clip_norm,
            &[],
            None,
            &HudAppearance {
                bubble_size: BubbleSize::Large,
                ..HudAppearance::default()
            },
            false,
            1.0,
            1.0,
        )
        .expect("large bubble");
        let pm_xl = render_live_pill_pixmap_with_layout(
            vis_xl,
            clip_xl,
            &[],
            None,
            None,
            &HudAppearance {
                bubble_size: BubbleSize::ExtraLarge,
                ..HudAppearance::default()
            },
            false,
            1.0,
            1.0,
        )
        .expect("xl bubble");

        assert!(pm_norm.0.height() < pm_large.0.height());
        assert!(pm_large.0.height() < pm_xl.0.height());
        assert!(pm_norm.3 < pm_large.3);
        assert!(pm_large.3 < pm_xl.3);
        assert_eq!(pm_xl.4.len(), vis_xl.len());
        // Word centers strictly increase left-to-right.
        for pair in pm_xl.4.windows(2) {
            assert!(pair[0].1 .0 < pair[1].1 .0);
        }

        let mut overlay = BubbleOverlay {
            hwnd: HWND::default(),
            dib: DibCache::default(),
            visible: true,
            model,
            word_anims: Vec::new(),
            has_target: true,
            current_size: BubbleSize::ExtraLarge,
            flown_count: 0,
            last_word_centers: pm_xl
                .4
                .iter()
                .map(|&(id, (lx, ly))| (id, (100.0 + lx, 200.0 + ly)))
                .collect(),
            last_pill_rect_screen: Some((100.0, 200.0, pm_xl.5 .2, pm_xl.5 .3)),
            alpha: Spring::ui_morph(1.0),
            slide_y: Spring::ui_morph(0.0),
            pill_w: Spring::ui_morph(pm_xl.3),
            last_center_screen: Some((100.0 + pm_xl.1, 200.0 + pm_xl.2)),
        };

        let origins = overlay.take_flight_origins(2);
        assert_eq!(origins.len(), 2);
        assert!(origins[0].0 < origins[1].0);
        assert!(overlay.model.words[0].sent);
        assert!(overlay.model.words[1].sent);
        assert!(!overlay.model.words[2].sent);
    }
}
