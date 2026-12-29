use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dictator_protocol::{
    AccentColor, BubbleSize, GlassStrength, HistoryEntry, HotkeyKind, HudAnchor, HudAppearance,
    HudCommand, HudEvent, HudSize, HudTheme, InsertionMode, LangMode, MascotKind, MascotStyle, SoundPreset,
    WaveformStyle, APP_ATTRIBUTION, APP_DISPLAY_NAME,
};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Paint,
    PathBuilder, Pixmap, PixmapPaint, Point, SpreadMode, Stroke, Transform,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, InvalidateRect, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, KillTimer, LoadCursorW,
    RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, SWP_NOMOVE, SWP_NOZORDER,
    SW_HIDE, SW_SHOW, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT,
    WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_OVERLAPPED, WS_SYSMENU,
};

use crate::dot_scope::{
    demo_loudness, DotScopeFrame, DotScopeSimulation, DotScopeStage, DotScopeTuning,
};
use crate::mascots::{
    clear_custom_pack_cache, custom_pack_idle_preview, draw_mascot, list_custom_packs,
    MascotActivity, MascotRig,
};
use crate::renderer::{
    cached_semibold_font, cached_system_font, draw_pill_inside_pixmap, draw_text_line,
    measure_text_width, HudVisualState,
};
use crate::waveform::{rounded_rect_path, WaveformState};
use crate::window::{swizzle_rgba_to_bgra, DibCache};

pub const SETTINGS_LOGICAL_W: f32 = 640.0;
pub const SETTINGS_LOGICAL_H: f32 = 500.0;
pub const SETTINGS_TAB_COUNT: usize = 5;

const TAB_DICTATION: usize = 0;
const TAB_COMPANION: usize = 1;
const TAB_APPEARANCE: usize = 2;
const TAB_SYSTEM: usize = 3;
const TAB_HISTORY: usize = 4;

const SIDEBAR_W: f32 = 168.0;
const CONTENT_X: f32 = 188.0;
const CONTENT_W: f32 = 432.0;

const SETTINGS_CLASS_NAME: PCWSTR = w!("DictatorHudSettingsWindow");
const SETTINGS_TIMER_ID: usize = 21;
const DWMWA_USE_IMMERSIVE_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);
const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
const DWMWCP_ROUND: i32 = 2;

const HISTORY_ROWS_PER_PAGE: usize = 6;
const HISTORY_LIST_Y: f32 = 128.0;
const HISTORY_ROW_H: f32 = 48.0;
const HISTORY_FOOTER_Y: f32 = 426.0;
const HISTORY_COPIED_FEEDBACK: Duration = Duration::from_millis(1500);

const VOLUME_SLIDER_RECT: LogicalRect = LogicalRect::new(312.0, 138.0, 250.0, 30.0);

/// Logical bounding rectangle for immediate-mode hit testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl LogicalRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn intersects(&self, other: &Self) -> bool {
        let eps = 0.01;
        self.x + eps < other.x + other.w
            && self.x + self.w > other.x + eps
            && self.y + eps < other.y + other.h
            && self.y + self.h > other.y + eps
    }
}

/// Interactive action mapped to each clickable control in the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsControlId {
    Tab(usize),
    TestAnimation,
    Mascot(MascotKind),
    OpenMascotsDir,
    RefreshCustomPacks,
    CustomPack(usize),
    CustomPackPrev,
    CustomPackNext,
    Theme(HudTheme),
    GlassStrength(GlassStrength),
    HudSize(HudSize),
    BubbleSize(BubbleSize),
    WaveformStyle(WaveformStyle),
    AccentColor(AccentColor),
    ToggleAlwaysVisible,
    ToggleFlightAnimation,
    Hotkey(HotkeyKind),
    LangMode(LangMode),
    InsertionMode(InsertionMode),
    ToggleStripEllipsis,
    ToggleStripPeriod,
    ToggleShowLiveBubble,
    OpenDictionary,
    Anchor(HudAnchor),
    ResetPosition,
    ToggleSoundEnabled,
    SoundPreset(SoundPreset),
    VolumeSlider,
    ToggleMicTest,
    ToggleAutostart,
    ToggleHideInFullscreen,
    OpenDataDir,
    TogglePersistHistory,
    CopyHistoryItem(u64),
    HistoryPrev,
    HistoryNext,
    ClearHistory,
}

#[derive(Debug, Clone, Copy)]
pub struct HitTarget {
    pub rect: LogicalRect,
    pub id: SettingsControlId,
}

fn add_uniform_row(
    items: &mut Vec<HitTarget>,
    y: f32,
    x0: f32,
    total_w: f32,
    h: f32,
    gap: f32,
    ids: &[SettingsControlId],
) {
    let n = ids.len() as f32;
    let bw = (total_w - gap * (n - 1.0)) / n;
    for (i, &id) in ids.iter().enumerate() {
        items.push(HitTarget {
            rect: LogicalRect::new(x0 + (i as f32) * (bw + gap), y, bw, h),
            id,
        });
    }
}

fn clamped_pack_page(custom_pack_count: usize, custom_pack_page: usize) -> usize {
    if custom_pack_count <= 4 {
        0
    } else {
        let total_pages = custom_pack_count.div_ceil(3);
        custom_pack_page.min(total_pages.saturating_sub(1))
    }
}

fn history_page_count(entry_count: usize) -> usize {
    entry_count.div_ceil(HISTORY_ROWS_PER_PAGE).max(1)
}

fn clamped_history_page(entry_count: usize, page: usize) -> usize {
    page.min(history_page_count(entry_count) - 1)
}

/// Entries shown on `page` of the History tab, top to bottom.
fn history_page_entries(history: &[HistoryEntry], page: usize) -> &[HistoryEntry] {
    let start = clamped_history_page(history.len(), page) * HISTORY_ROWS_PER_PAGE;
    let end = (start + HISTORY_ROWS_PER_PAGE).min(history.len());
    &history[start..end]
}

/// Collapses whitespace and keeps enough characters to fill one row, so that very long
/// dictations are not measured in full on every frame.
fn history_preview_line(text: &str) -> String {
    const MAX_CHARS: usize = 160;
    let mut line = String::new();
    let mut count = 0;
    for word in text.split_whitespace() {
        if count > 0 {
            line.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= MAX_CHARS {
                line.push('…');
                return line;
            }
            line.push(ch);
            count += 1;
        }
    }
    line
}

fn history_age_label(now_secs: u64, timestamp_secs: u64) -> String {
    let age = now_secs.saturating_sub(timestamp_secs);
    match age {
        0..=59 => "только что".to_string(),
        60..=3_599 => format!("{} мин назад", age / 60),
        3_600..=86_399 => format!("{} ч назад", age / 3_600),
        _ => format!("{} дн. назад", age / 86_400),
    }
}

fn companion_layout_metrics(custom_pack_count: usize) -> (f32, f32, f32, f32) {
    let rows = MascotKind::visible().len().max(1).div_ceil(4);
    let grid_bottom = 60.0 + (rows as f32) * 66.0 + (rows.saturating_sub(1) as f32) * 8.0;
    let packs_y = grid_bottom + 14.0;
    let card1_h = if custom_pack_count > 0 {
        (packs_y + 30.0 + 12.0) - 48.0
    } else {
        (grid_bottom + 12.0) - 48.0
    };
    let card2_y = 48.0 + card1_h + 14.0;
    (grid_bottom, packs_y, card1_h, card2_y)
}

/// Computes all interactive hit rectangles in logical coordinates (`640 × 500`) for `tab_idx`.
pub fn build_settings_layout(
    tab_idx: usize,
    custom_pack_count: usize,
    custom_pack_page: usize,
    history: &[HistoryEntry],
    history_page: usize,
) -> Vec<HitTarget> {
    let mut items = Vec::with_capacity(48);

    // Persistent left sidebar: 5 section items + bottom Test Animation pill
    for i in 0..SETTINGS_TAB_COUNT {
        items.push(HitTarget {
            rect: LogicalRect::new(12.0, 16.0 + (i as f32) * 38.0, 144.0, 34.0),
            id: SettingsControlId::Tab(i),
        });
    }
    items.push(HitTarget {
        rect: LogicalRect::new(22.0, 448.0, 124.0, 28.0),
        id: SettingsControlId::TestAnimation,
    });

    match tab_idx.min(SETTINGS_TAB_COUNT - 1) {
        TAB_DICTATION => {
            // Card 1: Hotkey, Language, InsertionMode (y = 48..260)
            let hotkeys: Vec<SettingsControlId> = HotkeyKind::all()
                .iter()
                .copied()
                .map(SettingsControlId::Hotkey)
                .collect();
            add_uniform_row(&mut items, 76.0, 202.0, 404.0, 26.0, 2.0, &hotkeys);

            add_uniform_row(
                &mut items,
                121.0,
                344.0,
                262.0,
                24.0,
                2.0,
                &[
                    SettingsControlId::LangMode(LangMode::RuEn),
                    SettingsControlId::LangMode(LangMode::RuOnly),
                    SettingsControlId::LangMode(LangMode::EnOnly),
                ],
            );

            add_uniform_row(
                &mut items,
                184.0,
                202.0,
                404.0,
                24.0,
                3.0,
                &[
                    SettingsControlId::InsertionMode(InsertionMode::LiveStable),
                    SettingsControlId::InsertionMode(InsertionMode::BubblePhrases),
                ],
            );
            add_uniform_row(
                &mut items,
                212.0,
                202.0,
                404.0,
                24.0,
                3.0,
                &[
                    SettingsControlId::InsertionMode(InsertionMode::ClipboardPaste),
                    SettingsControlId::InsertionMode(InsertionMode::LiveInline),
                ],
            );

            // Card 2: Text, Punctuation & Dictionary (y = 272..440)
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 273.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleShowLiveBubble,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 315.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleStripEllipsis,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 357.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleStripPeriod,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(508.0, 406.0, 100.0, 26.0),
                id: SettingsControlId::OpenDictionary,
            });
        }
        TAB_COMPANION => {
            // Top-right custom pack actions
            items.push(HitTarget {
                rect: LogicalRect::new(426.0, 14.0, 112.0, 24.0),
                id: SettingsControlId::OpenMascotsDir,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(544.0, 14.0, 76.0, 24.0),
                id: SettingsControlId::RefreshCustomPacks,
            });

            // Card 1: visible built-in mascot grid (x = 200..608)
            let (_grid_bottom, packs_y, _card1_h, card2_y) =
                companion_layout_metrics(custom_pack_count);
            let card_w = 96.0;
            let card_h = 66.0;
            let gap_x = 8.0;
            let gap_y = 8.0;
            for (idx, &mascot) in MascotKind::visible().iter().enumerate() {
                let col = (idx % 4) as f32;
                let row = (idx / 4) as f32;
                items.push(HitTarget {
                    rect: LogicalRect::new(
                        200.0 + col * (card_w + gap_x),
                        60.0 + row * (card_h + gap_y),
                        card_w,
                        card_h,
                    ),
                    id: SettingsControlId::Mascot(mascot),
                });
            }

            // Custom packs row appears only when custom packs exist
            if (1..=4).contains(&custom_pack_count) {
                let pack_ids: Vec<SettingsControlId> = (0..custom_pack_count)
                    .map(SettingsControlId::CustomPack)
                    .collect();
                add_uniform_row(&mut items, packs_y, 200.0, 408.0, 30.0, 6.0, &pack_ids);
            } else if custom_pack_count > 4 {
                let page = clamped_pack_page(custom_pack_count, custom_pack_page);
                let start = page * 3;
                let end = (start + 3).min(custom_pack_count);
                items.push(HitTarget {
                    rect: LogicalRect::new(200.0, packs_y, 24.0, 30.0),
                    id: SettingsControlId::CustomPackPrev,
                });
                for (slot, pack_idx) in (start..end).enumerate() {
                    items.push(HitTarget {
                        rect: LogicalRect::new(230.0 + (slot as f32) * 118.0, packs_y, 112.0, 30.0),
                        id: SettingsControlId::CustomPack(pack_idx),
                    });
                }
                items.push(HitTarget {
                    rect: LogicalRect::new(584.0, packs_y, 24.0, 30.0),
                    id: SettingsControlId::CustomPackNext,
                });
            }

            // Card 2: Screen position & behavior
            add_uniform_row(
                &mut items,
                card2_y + 10.0,
                308.0,
                298.0,
                24.0,
                2.0,
                &[
                    SettingsControlId::Anchor(HudAnchor::TopLeft),
                    SettingsControlId::Anchor(HudAnchor::TopRight),
                    SettingsControlId::Anchor(HudAnchor::BottomLeft),
                    SettingsControlId::Anchor(HudAnchor::BottomRight),
                    SettingsControlId::Anchor(HudAnchor::BottomCenter),
                ],
            );
            items.push(HitTarget {
                rect: LogicalRect::new(478.0, card2_y + 51.0, 130.0, 26.0),
                id: SettingsControlId::ResetPosition,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, card2_y + 85.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleAlwaysVisible,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, card2_y + 127.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleFlightAnimation,
            });
        }
        TAB_APPEARANCE => {
            // Card 1: Glass & Sizes (y = 134..294)
            add_uniform_row(
                &mut items,
                142.0,
                314.0,
                292.0,
                24.0,
                2.0,
                &[
                    SettingsControlId::Theme(HudTheme::Auto),
                    SettingsControlId::Theme(HudTheme::Dark),
                    SettingsControlId::Theme(HudTheme::Light),
                    SettingsControlId::Theme(HudTheme::Warm),
                ],
            );
            add_uniform_row(
                &mut items,
                182.0,
                314.0,
                292.0,
                24.0,
                2.0,
                &[
                    SettingsControlId::GlassStrength(GlassStrength::Subtle),
                    SettingsControlId::GlassStrength(GlassStrength::Balanced),
                    SettingsControlId::GlassStrength(GlassStrength::Frosted),
                ],
            );
            add_uniform_row(
                &mut items,
                222.0,
                314.0,
                292.0,
                24.0,
                2.0,
                &[
                    SettingsControlId::HudSize(HudSize::Compact),
                    SettingsControlId::HudSize(HudSize::Normal),
                    SettingsControlId::HudSize(HudSize::Large),
                ],
            );
            add_uniform_row(
                &mut items,
                262.0,
                314.0,
                292.0,
                24.0,
                2.0,
                &[
                    SettingsControlId::BubbleSize(BubbleSize::Normal),
                    SettingsControlId::BubbleSize(BubbleSize::Large),
                    SettingsControlId::BubbleSize(BubbleSize::ExtraLarge),
                ],
            );

            // Card 2: Waveform & Accent (y = 306..458)
            add_uniform_row(
                &mut items,
                339.0,
                202.0,
                404.0,
                24.0,
                3.0,
                &[
                    SettingsControlId::WaveformStyle(WaveformStyle::DotScope),
                    SettingsControlId::WaveformStyle(WaveformStyle::Bars),
                    SettingsControlId::WaveformStyle(WaveformStyle::Tape),
                ],
            );
            add_uniform_row(
                &mut items,
                367.0,
                202.0,
                404.0,
                24.0,
                3.0,
                &[
                    SettingsControlId::WaveformStyle(WaveformStyle::Ribbon),
                    SettingsControlId::WaveformStyle(WaveformStyle::Wave),
                    SettingsControlId::WaveformStyle(WaveformStyle::Pulse),
                ],
            );

            for (i, &accent) in AccentColor::all().iter().enumerate() {
                items.push(HitTarget {
                    rect: LogicalRect::new(382.0 + (i as f32) * 38.0, 417.0, 30.0, 30.0),
                    id: SettingsControlId::AccentColor(accent),
                });
            }
        }
        TAB_HISTORY => {
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 49.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::TogglePersistHistory,
            });
            for (slot, entry) in history_page_entries(history, history_page).iter().enumerate() {
                let row_y = HISTORY_LIST_Y + (slot as f32) * HISTORY_ROW_H;
                items.push(HitTarget {
                    rect: LogicalRect::new(508.0, row_y + 11.0, 100.0, 26.0),
                    id: SettingsControlId::CopyHistoryItem(entry.id),
                });
            }
            if history_page_count(history.len()) > 1 {
                items.push(HitTarget {
                    rect: LogicalRect::new(CONTENT_X, HISTORY_FOOTER_Y, 28.0, 26.0),
                    id: SettingsControlId::HistoryPrev,
                });
                items.push(HitTarget {
                    rect: LogicalRect::new(CONTENT_X + 84.0, HISTORY_FOOTER_Y, 28.0, 26.0),
                    id: SettingsControlId::HistoryNext,
                });
            }
            if !history.is_empty() {
                items.push(HitTarget {
                    rect: LogicalRect::new(490.0, HISTORY_FOOTER_Y, 130.0, 26.0),
                    id: SettingsControlId::ClearHistory,
                });
            }
        }
        _ => {
            // Tab 3 — Звук и система
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 49.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleSoundEnabled,
            });

            let presets: Vec<SettingsControlId> = SoundPreset::all()
                .iter()
                .copied()
                .map(SettingsControlId::SoundPreset)
                .collect();
            add_uniform_row(&mut items, 99.0, 280.0, 326.0, 24.0, 2.0, &presets);

            items.push(HitTarget {
                rect: VOLUME_SLIDER_RECT,
                id: SettingsControlId::VolumeSlider,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(478.0, 184.0, 130.0, 26.0),
                id: SettingsControlId::ToggleMicTest,
            });

            // Card 2: System (y = 286..412)
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 287.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleAutostart,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(CONTENT_X + 1.0, 329.0, CONTENT_W - 2.0, 40.0),
                id: SettingsControlId::ToggleHideInFullscreen,
            });
            items.push(HitTarget {
                rect: LogicalRect::new(508.0, 378.0, 100.0, 26.0),
                id: SettingsControlId::OpenDataDir,
            });
        }
    }

    items
}

/// Complete settings snapshot synchronized from `ConfigUpdate` into the Settings window.
#[derive(Debug, Clone)]
pub struct SettingsState {
    pub appearance: HudAppearance,
    pub insertion_mode: InsertionMode,
    pub lang_mode: LangMode,
    pub hotkey: HotkeyKind,
    pub strip_trailing_ellipsis: bool,
    pub strip_trailing_period: bool,
    pub sound_enabled: bool,
    pub sound_preset: SoundPreset,
    pub sound_volume: u8,
    pub autostart: bool,
    pub persist_history: bool,
    pub history: Vec<HistoryEntry>,
    pub microphone: Option<String>,
    pub show_live_text: bool,
    pub system_is_light: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            appearance: HudAppearance::default(),
            insertion_mode: InsertionMode::default(),
            lang_mode: LangMode::default(),
            hotkey: HotkeyKind::default(),
            strip_trailing_ellipsis: true,
            strip_trailing_period: true,
            sound_enabled: true,
            sound_preset: SoundPreset::default(),
            sound_volume: 80,
            autostart: false,
            persist_history: false,
            history: Vec::new(),
            microphone: None,
            show_live_text: true,
            system_is_light: false,
        }
    }
}

/// Callback invoked from the Settings window when the user changes settings or triggers actions.
pub type SettingsActionCallback = Box<dyn FnMut(SettingsAction)>;

#[derive(Debug, Clone)]
pub enum SettingsAction {
    AppearanceChanged(HudAppearance),
    InsertionModeChanged(InsertionMode),
    Command(HudCommand),
}

struct SettingsWindowInner {
    hwnd: HWND,
    state: SettingsState,
    active_tab: usize,
    custom_packs: Vec<String>,
    custom_pack_page: usize,
    history_page: usize,
    copied_history: Option<(u64, Instant)>,
    dpi_scale: f32,
    hovered: Option<SettingsControlId>,
    dragging_slider: bool,
    mic_test_active: bool,
    mic_level: f32,
    mic_db: f32,
    mic_peak_hold: f32,
    preview_time_s: f32,
    last_tick: Instant,
    preview_waveform: WaveformState,
    preview_dot_scope: DotScopeSimulation,
    card_rig: MascotRig,
    dib: DibCache,
    on_action: SettingsActionCallback,
}

impl SettingsWindowInner {
    fn sync_dark_titlebar(&self) {
        let dark = match self.state.appearance.hud_theme {
            HudTheme::Light => 0i32,
            HudTheme::Dark | HudTheme::Warm => 1i32,
            HudTheme::Auto => i32::from(!self.state.system_is_light),
        };
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &round as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
        }
    }

    fn stop_mic_test_if_active(&mut self) {
        if self.mic_test_active {
            self.mic_test_active = false;
            self.mic_level = 0.0;
            self.mic_db = -60.0;
            self.mic_peak_hold = 0.0;
            (self.on_action)(SettingsAction::Command(HudCommand::StopMicTest));
        }
    }

    fn emit_appearance_changed(&mut self) {
        self.state.appearance.mascot_style = MascotStyle::Cartoon2d;
        (self.on_action)(SettingsAction::AppearanceChanged(
            self.state.appearance.clone(),
        ));
    }

    fn refresh_custom_packs(&mut self, emit_command: bool) {
        clear_custom_pack_cache();
        self.custom_packs = list_custom_packs();
        self.custom_pack_page = clamped_pack_page(self.custom_packs.len(), self.custom_pack_page);
        if let Some(selected) = self.state.appearance.custom_mascot_pack.as_deref() {
            if !self.custom_packs.iter().any(|p| p == selected) {
                self.state.appearance.custom_mascot_pack = None;
                self.emit_appearance_changed();
            }
        }
        if emit_command {
            (self.on_action)(SettingsAction::Command(HudCommand::RefreshCustomPacks));
        }
    }

    fn slider_volume_from_x(&self, lx: f32) -> u8 {
        let track_x0 = VOLUME_SLIDER_RECT.x + 8.0;
        let track_w = (VOLUME_SLIDER_RECT.w - 16.0).max(1.0);
        let t = ((lx - track_x0) / track_w).clamp(0.0, 1.0);
        (t * 100.0).round().clamp(0.0, 100.0) as u8
    }

    fn handle_mouse_down(&mut self, px: f32, py: f32) {
        let layout = build_settings_layout(
            self.active_tab,
            self.custom_packs.len(),
            self.custom_pack_page,
            &self.state.history,
            self.history_page,
        );
        let Some(hit) = layout.into_iter().find(|item| item.rect.contains(px, py)) else {
            return;
        };

        match hit.id {
            SettingsControlId::Tab(idx) => {
                let next = idx.min(SETTINGS_TAB_COUNT - 1);
                if next != self.active_tab {
                    if self.active_tab == TAB_SYSTEM && next != TAB_SYSTEM {
                        self.stop_mic_test_if_active();
                    }
                    self.active_tab = next;
                    self.hovered = None;
                }
            }
            SettingsControlId::TestAnimation => {
                self.card_rig.trigger_celebrate();
                (self.on_action)(SettingsAction::Command(HudCommand::TestAnimation));
            }
            SettingsControlId::Mascot(m) => {
                self.state.appearance.mascot = m;
                self.state.appearance.custom_mascot_pack = None;
                self.card_rig.trigger_celebrate();
                self.emit_appearance_changed();
            }
            SettingsControlId::OpenMascotsDir => {
                (self.on_action)(SettingsAction::Command(HudCommand::OpenMascotsDir));
            }
            SettingsControlId::RefreshCustomPacks => {
                self.refresh_custom_packs(true);
            }
            SettingsControlId::CustomPack(idx) => {
                if let Some(pack_name) = self.custom_packs.get(idx).cloned() {
                    self.state.appearance.custom_mascot_pack = Some(pack_name);
                    self.card_rig.trigger_celebrate();
                    self.emit_appearance_changed();
                }
            }
            SettingsControlId::CustomPackPrev => {
                self.custom_pack_page = self.custom_pack_page.saturating_sub(1);
            }
            SettingsControlId::CustomPackNext => {
                let total_pages = self.custom_packs.len().div_ceil(3);
                if self.custom_pack_page + 1 < total_pages {
                    self.custom_pack_page += 1;
                }
            }
            SettingsControlId::Theme(t) => {
                self.state.appearance.hud_theme = t;
                self.sync_dark_titlebar();
                self.emit_appearance_changed();
            }
            SettingsControlId::GlassStrength(gs) => {
                self.state.appearance.glass_strength = gs;
                self.emit_appearance_changed();
            }
            SettingsControlId::HudSize(sz) => {
                self.state.appearance.hud_size = sz;
                self.preview_dot_scope.tune(DotScopeTuning::for_hud_size(sz));
                self.emit_appearance_changed();
            }
            SettingsControlId::BubbleSize(bs) => {
                self.state.appearance.bubble_size = bs;
                self.emit_appearance_changed();
            }
            SettingsControlId::WaveformStyle(wf) => {
                self.state.appearance.waveform_style = wf;
                self.emit_appearance_changed();
            }
            SettingsControlId::AccentColor(ac) => {
                self.state.appearance.accent_color = ac;
                self.emit_appearance_changed();
            }
            SettingsControlId::ToggleAlwaysVisible => {
                self.state.appearance.always_visible_idle =
                    !self.state.appearance.always_visible_idle;
                self.emit_appearance_changed();
            }
            SettingsControlId::ToggleFlightAnimation => {
                self.state.appearance.flight_animation = !self.state.appearance.flight_animation;
                self.emit_appearance_changed();
            }
            SettingsControlId::Hotkey(hk) => {
                self.state.hotkey = hk;
                (self.on_action)(SettingsAction::Command(HudCommand::SetHotkey(hk)));
            }
            SettingsControlId::LangMode(lang) => {
                self.state.lang_mode = lang;
                (self.on_action)(SettingsAction::Command(HudCommand::SetLangMode(lang)));
            }
            SettingsControlId::InsertionMode(mode) => {
                self.state.insertion_mode = mode;
                (self.on_action)(SettingsAction::InsertionModeChanged(mode));
            }
            SettingsControlId::ToggleStripEllipsis => {
                self.state.strip_trailing_ellipsis = !self.state.strip_trailing_ellipsis;
                (self.on_action)(SettingsAction::Command(HudCommand::SetStripTrailingEllipsis(
                    self.state.strip_trailing_ellipsis,
                )));
            }
            SettingsControlId::ToggleStripPeriod => {
                self.state.strip_trailing_period = !self.state.strip_trailing_period;
                (self.on_action)(SettingsAction::Command(HudCommand::SetStripTrailingPeriod(
                    self.state.strip_trailing_period,
                )));
            }
            SettingsControlId::ToggleShowLiveBubble => {
                self.state.show_live_text = !self.state.show_live_text;
                (self.on_action)(SettingsAction::Command(HudCommand::SetShowLiveText(
                    self.state.show_live_text,
                )));
            }
            SettingsControlId::OpenDictionary => {
                (self.on_action)(SettingsAction::Command(HudCommand::OpenReplacementsFile));
            }
            SettingsControlId::Anchor(anchor) => {
                self.state.appearance.default_anchor = anchor;
                self.emit_appearance_changed();
                (self.on_action)(SettingsAction::Command(HudCommand::ResetPosition));
            }
            SettingsControlId::ResetPosition => {
                (self.on_action)(SettingsAction::Command(HudCommand::ResetPosition));
            }
            SettingsControlId::ToggleSoundEnabled => {
                self.state.sound_enabled = !self.state.sound_enabled;
                (self.on_action)(SettingsAction::Command(HudCommand::SetSoundEnabled(
                    self.state.sound_enabled,
                )));
            }
            SettingsControlId::SoundPreset(preset) => {
                self.state.sound_preset = preset;
                (self.on_action)(SettingsAction::Command(HudCommand::SetSoundPreset(preset)));
                (self.on_action)(SettingsAction::Command(HudCommand::PreviewSound));
            }
            SettingsControlId::VolumeSlider => {
                self.dragging_slider = true;
                self.state.sound_volume = self.slider_volume_from_x(px);
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            SettingsControlId::ToggleMicTest => {
                if self.mic_test_active {
                    self.stop_mic_test_if_active();
                } else {
                    self.mic_test_active = true;
                    (self.on_action)(SettingsAction::Command(HudCommand::StartMicTest));
                }
            }
            SettingsControlId::ToggleAutostart => {
                self.state.autostart = !self.state.autostart;
                (self.on_action)(SettingsAction::Command(HudCommand::SetAutostart(
                    self.state.autostart,
                )));
            }
            SettingsControlId::ToggleHideInFullscreen => {
                self.state.appearance.hide_in_fullscreen =
                    !self.state.appearance.hide_in_fullscreen;
                self.emit_appearance_changed();
            }
            SettingsControlId::OpenDataDir => {
                (self.on_action)(SettingsAction::Command(HudCommand::OpenDataDir));
            }
            SettingsControlId::TogglePersistHistory => {
                self.state.persist_history = !self.state.persist_history;
                (self.on_action)(SettingsAction::Command(HudCommand::SetPersistHistory(
                    self.state.persist_history,
                )));
            }
            SettingsControlId::CopyHistoryItem(id) => {
                self.copied_history = Some((id, Instant::now()));
                (self.on_action)(SettingsAction::Command(HudCommand::CopyHistoryItem(id)));
            }
            SettingsControlId::HistoryPrev => {
                self.history_page = self.history_page.saturating_sub(1);
            }
            SettingsControlId::HistoryNext => {
                self.history_page =
                    clamped_history_page(self.state.history.len(), self.history_page + 1);
            }
            SettingsControlId::ClearHistory => {
                (self.on_action)(SettingsAction::Command(HudCommand::ClearHistory));
            }
        }

        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn finish_slider_drag(&mut self) {
        if !self.dragging_slider {
            return;
        }
        self.dragging_slider = false;
        let _ = unsafe { ReleaseCapture() };
        (self.on_action)(SettingsAction::Command(HudCommand::SetSoundVolume(
            self.state.sound_volume,
        )));
        (self.on_action)(SettingsAction::Command(HudCommand::PreviewSound));
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn paint_to_hdc(&mut self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let client_w = (rc.right - rc.left).max(1) as u32;
        let client_h = (rc.bottom - rc.top).max(1) as u32;

        let Some(pixmap) = render_settings_pixmap(
            &self.state,
            self.active_tab,
            &self.custom_packs,
            self.custom_pack_page,
            self.history_page,
            self.copied_history
                .filter(|(_, at)| at.elapsed() < HISTORY_COPIED_FEEDBACK)
                .map(|(id, _)| id),
            self.hovered,
            self.mic_test_active,
            self.mic_level,
            self.mic_db,
            self.mic_peak_hold,
            self.preview_time_s,
            Some(&self.preview_waveform),
            Some(&self.preview_dot_scope),
            &self.card_rig,
            self.dpi_scale,
            client_w,
            client_h,
        ) else {
            return;
        };

        if self.dib.ensure_size(pixmap.width(), pixmap.height()).is_err() {
            return;
        }
        swizzle_rgba_to_bgra(&pixmap, self.dib.bits);
        unsafe {
            let _ = BitBlt(
                hdc,
                0,
                0,
                pixmap.width() as i32,
                pixmap.height() as i32,
                self.dib.mem_dc,
                0,
                0,
                SRCCOPY,
            );
        }
    }
}

/// Controller for the single-instance native Settings window.
#[derive(Default)]
pub struct SettingsWindowController {
    hwnd: HWND,
}

impl SettingsWindowController {
    pub fn open_or_focus(
        &mut self,
        hinstance: HINSTANCE,
        mut state: SettingsState,
        on_action: SettingsActionCallback,
    ) {
        state.appearance.mascot_style = MascotStyle::Cartoon2d;
        let packs = list_custom_packs();
        if !self.hwnd.is_invalid() {
            unsafe {
                let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    self.hwnd,
                    GWLP_USERDATA,
                ) as *mut SettingsWindowInner;
                if !ptr.is_null() {
                    let inner = &mut *ptr;
                    inner.state = state;
                    inner
                        .preview_dot_scope
                        .tune(DotScopeTuning::for_hud_size(inner.state.appearance.hud_size));
                    inner.custom_packs = packs;
                    inner.custom_pack_page =
                        clamped_pack_page(inner.custom_packs.len(), inner.custom_pack_page);
                    inner.history_page =
                        clamped_history_page(inner.state.history.len(), inner.history_page);
                    inner.last_tick = Instant::now();
                    inner.sync_dark_titlebar();
                    let _ = InvalidateRect(self.hwnd, None, false);
                }
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetTimer(self.hwnd, SETTINGS_TIMER_ID, 15, None);
                return;
            }
        }

        if let Err(err) = ensure_settings_class_registered() {
            log::error!("{err}");
            return;
        }

        let initial_hud_size = state.appearance.hud_size;
        let inner = Box::new(SettingsWindowInner {
            hwnd: HWND::default(),
            state,
            active_tab: TAB_DICTATION,
            custom_packs: packs,
            custom_pack_page: 0,
            history_page: 0,
            copied_history: None,
            dpi_scale: 1.0,
            hovered: None,
            dragging_slider: false,
            mic_test_active: false,
            mic_level: 0.0,
            mic_db: -60.0,
            mic_peak_hold: 0.0,
            preview_time_s: 0.0,
            last_tick: Instant::now(),
            preview_waveform: WaveformState::new(),
            preview_dot_scope: DotScopeSimulation::new(DotScopeTuning::for_hud_size(
                initial_hud_size,
            )),
            card_rig: MascotRig::new(),
            dib: DibCache::default(),
            on_action,
        });

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: SETTINGS_LOGICAL_W as i32,
            bottom: SETTINGS_LOGICAL_H as i32,
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut rect, style, false, Default::default(), 96);
        }
        let w = (rect.right - rect.left).max(SETTINGS_LOGICAL_W as i32);
        let h = (rect.bottom - rect.top).max(SETTINGS_LOGICAL_H as i32);

        let title = format!("{APP_DISPLAY_NAME} — Настройки");
        let raw_ptr = Box::into_raw(inner);
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                SETTINGS_CLASS_NAME,
                &HSTRING::from(title),
                style,
                160,
                90,
                w,
                h,
                HWND::default(),
                None,
                hinstance,
                Some(raw_ptr as *const c_void),
            )
        };

        match hwnd {
            Ok(hw) if !hw.is_invalid() => {
                self.hwnd = hw;
                unsafe {
                    let inner_ref = &mut *raw_ptr;
                    inner_ref.hwnd = hw;
                    let dpi = GetDpiForWindow(hw);
                    let scale = if dpi == 0 {
                        1.0
                    } else {
                        (dpi as f32 / 96.0).clamp(0.5, 4.0)
                    };
                    inner_ref.dpi_scale = scale;

                    let mut adj = RECT {
                        left: 0,
                        top: 0,
                        right: (SETTINGS_LOGICAL_W * scale).round() as i32,
                        bottom: (SETTINGS_LOGICAL_H * scale).round() as i32,
                    };
                    let _ = AdjustWindowRectExForDpi(&mut adj, style, false, Default::default(), dpi);
                    let _ = SetWindowPos(
                        hw,
                        HWND::default(),
                        0,
                        0,
                        adj.right - adj.left,
                        adj.bottom - adj.top,
                        SWP_NOMOVE | SWP_NOZORDER,
                    );
                    inner_ref.sync_dark_titlebar();
                    let _ = ShowWindow(hw, SW_SHOW);
                    let _ = SetForegroundWindow(hw);
                    let _ = SetTimer(hw, SETTINGS_TIMER_ID, 15, None);
                }
            }
            _ => {
                unsafe {
                    drop(Box::from_raw(raw_ptr));
                }
                log::error!("Failed to create Settings window");
            }
        }
    }

    pub fn sync_state(&self, state: &SettingsState) {
        if self.hwnd.is_invalid() {
            return;
        }
        unsafe {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                self.hwnd,
                GWLP_USERDATA,
            ) as *mut SettingsWindowInner;
            if !ptr.is_null() {
                let inner = &mut *ptr;
                inner.state = state.clone();
                inner.history_page =
                    clamped_history_page(inner.state.history.len(), inner.history_page);
                inner.state.appearance.mascot_style = MascotStyle::Cartoon2d;
                inner
                    .preview_dot_scope
                    .tune(DotScopeTuning::for_hud_size(state.appearance.hud_size));
                inner.sync_dark_titlebar();
                let _ = InvalidateRect(self.hwnd, None, false);
            }
        }
    }

    pub fn update_mic_level(&self, active: bool, level: f32, db: f32) {
        if self.hwnd.is_invalid() {
            return;
        }
        unsafe {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                self.hwnd,
                GWLP_USERDATA,
            ) as *mut SettingsWindowInner;
            if !ptr.is_null() {
                let inner = &mut *ptr;
                inner.mic_test_active = active;
                if active {
                    let norm = ((db + 60.0) / 60.0).clamp(0.0, 1.0).max(level.clamp(0.0, 1.0));
                    inner.mic_level = norm;
                    inner.mic_db = db.clamp(-60.0, 0.0);
                    if norm > inner.mic_peak_hold {
                        inner.mic_peak_hold = norm;
                    }
                } else {
                    inner.mic_level = 0.0;
                    inner.mic_db = -60.0;
                    inner.mic_peak_hold = 0.0;
                }
                if inner.active_tab == TAB_SYSTEM {
                    let _ = InvalidateRect(self.hwnd, None, false);
                }
            }
        }
    }

    pub fn destroy(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

impl Drop for SettingsWindowController {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Renders Tab 0 of the Settings UI into a PNG file for verification.
pub fn render_settings_preview(out_png: &Path, dpi_scale: f32) -> Result<(), String> {
    render_settings_tab_preview(0, out_png, dpi_scale)
}

/// Renders any tab (`0` to `4`) of the Settings UI into a PNG file for verification.
pub fn render_settings_tab_preview(
    tab_idx: usize,
    out_png: &Path,
    dpi_scale: f32,
) -> Result<(), String> {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
    let px_w = (SETTINGS_LOGICAL_W * scale).round() as u32;
    let px_h = (SETTINGS_LOGICAL_H * scale).round() as u32;
    let mut state = SettingsState::default();
    let rig = MascotRig::new();
    let tab = tab_idx.min(SETTINGS_TAB_COUNT - 1);
    if tab == TAB_HISTORY {
        state.persist_history = true;
        state.history = sample_history(8);
    }
    let (mic_active, mic_lvl, mic_db, mic_peak) = if tab == TAB_SYSTEM {
        (true, 0.68, -19.2, 0.78)
    } else {
        (false, 0.0, -60.0, 0.0)
    };
    let pixmap = render_settings_pixmap(
        &state,
        tab,
        &[],
        0,
        0,
        None,
        None,
        mic_active,
        mic_lvl,
        mic_db,
        mic_peak,
        0.75,
        None,
        None,
        &rig,
        scale,
        px_w,
        px_h,
    )
    .ok_or_else(|| "Failed to allocate settings preview pixmap".to_string())?;

    if let Some(parent) = out_png.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    pixmap
        .save_png(out_png)
        .map_err(|e| format!("Failed to save settings preview {}: {e}", out_png.display()))
}

/// Demo entries for previews and tests, newest first.
fn sample_history(count: usize) -> Vec<HistoryEntry> {
    const TEXTS: [&str; 4] = [
        "Привет! Давай созвонимся завтра в одиннадцать и обсудим новый релиз.",
        "Проверь, пожалуйста, последний pull request",
        "Не забыть купить молоко, хлеб и корм для лисички",
        "The quick brown fox jumps over the lazy dog",
    ];
    let now = unix_now_secs();
    (0..count)
        .map(|i| HistoryEntry {
            id: (count - i) as u64,
            text: TEXTS[i % TEXTS.len()].to_string(),
            timestamp_secs: now.saturating_sub(40 + (i as u64).pow(3) * 900),
        })
        .collect()
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct UiPalette {
    bg: (u8, u8, u8),
    sidebar: (u8, u8, u8),
    surface: (u8, u8, u8),
    surface_hover: (u8, u8, u8),
    recessed: (u8, u8, u8),
    seg_active: (u8, u8, u8),
    border_rgba: (u8, u8, u8, u8),
    hairline_rgba: (u8, u8, u8, u8),
    text: (u8, u8, u8),
    muted: (u8, u8, u8),
    is_light: bool,
}

fn palette_for_settings(theme: HudTheme, system_is_light: bool) -> UiPalette {
    let is_light = match theme {
        HudTheme::Light => true,
        HudTheme::Auto => system_is_light,
        HudTheme::Dark | HudTheme::Warm => false,
    };

    if is_light {
        UiPalette {
            bg: (245, 246, 249),
            sidebar: (236, 239, 244),
            surface: (255, 255, 255),
            surface_hover: (242, 244, 248),
            recessed: (231, 234, 240),
            seg_active: (255, 255, 255),
            border_rgba: (15, 23, 42, 24),
            hairline_rgba: (15, 23, 42, 16),
            text: (15, 23, 42),
            muted: (100, 116, 139),
            is_light: true,
        }
    } else {
        UiPalette {
            bg: (22, 24, 29),
            sidebar: (17, 19, 24),
            surface: (29, 32, 39),
            surface_hover: (38, 42, 52),
            recessed: (18, 20, 25),
            seg_active: (46, 52, 65),
            border_rgba: (255, 255, 255, 22),
            hairline_rgba: (255, 255, 255, 16),
            text: (241, 245, 249),
            muted: (146, 156, 174),
            is_light: false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_settings_pixmap(
    state: &SettingsState,
    active_tab: usize,
    custom_packs: &[String],
    custom_pack_page: usize,
    history_page: usize,
    copied_history_id: Option<u64>,
    hovered: Option<SettingsControlId>,
    mic_test_active: bool,
    mic_level: f32,
    mic_db: f32,
    mic_peak_hold: f32,
    preview_time_s: f32,
    preview_waveform: Option<&WaveformState>,
    preview_dot_scope: Option<&DotScopeSimulation>,
    card_rig: &MascotRig,
    dpi_scale: f32,
    px_w: u32,
    px_h: u32,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(px_w.max(1), px_h.max(1))?;
    let pal = palette_for_settings(state.appearance.hud_theme, state.system_is_light);
    pixmap.fill(Color::from_rgba8(pal.bg.0, pal.bg.1, pal.bg.2, 255));

    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let font = cached_system_font();
    let semibold = cached_semibold_font().or(font);
    let mut appearance = state.appearance.clone();
    appearance.mascot_style = MascotStyle::Cartoon2d;
    let (ar, ag, ab) = appearance.accent_color.rgb();
    let tab = active_tab.min(SETTINGS_TAB_COUNT - 1);

    // 1. Persistent Left Sidebar background & vertical hairline divider
    if let Some(sb_rect) = tiny_skia::Rect::from_xywh(0.0, 0.0, SIDEBAR_W, SETTINGS_LOGICAL_H) {
        let mut p = Paint::default();
        p.set_color_rgba8(pal.sidebar.0, pal.sidebar.1, pal.sidebar.2, 255);
        pixmap.fill_rect(sb_rect, &p, xform, None);
    }
    draw_v_hairline(&mut pixmap, SIDEBAR_W, 0.0, SETTINGS_LOGICAL_H, &pal, dpi_scale);

    // 2. Sidebar Bottom Companion Card (12, 392, 144, 94)
    let side_card = LogicalRect::new(12.0, 392.0, 144.0, 94.0);
    draw_group_card(&mut pixmap, side_card, &pal, dpi_scale);
    if let Some(plate) = PathBuilder::from_circle(36.0, 420.0, 17.5) {
        let mut pp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        pp.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        pixmap.fill_path(&plate, &pp, FillRule::Winding, xform, None);
    }
    draw_mascot(
        &mut pixmap,
        appearance.mascot,
        MascotStyle::Cartoon2d,
        appearance.custom_mascot_pack.as_deref(),
        card_rig,
        MascotActivity::Idle,
        appearance.accent_color,
        36.0,
        420.0,
        34.0,
        dpi_scale,
    );
    if let Some(f) = semibold {
        let companion_name = appearance
            .custom_mascot_pack
            .as_deref()
            .unwrap_or_else(|| appearance.mascot.label());
        let lbl = truncate_label_to_width(f, companion_name, 12.0, 86.0);
        draw_text_line(&mut pixmap, f, &lbl, 60.0, 418.0, 12.0, dpi_scale, pal.text, 1.0);
    }
    if let Some(f) = font {
        let hk_lbl = truncate_label_to_width(f, state.hotkey.label(), 10.5, 86.0);
        draw_text_line(&mut pixmap, f, &hk_lbl, 60.0, 433.0, 10.5, dpi_scale, pal.muted, 1.0);
    }

    // 3. Tab-specific grouped cards, recessed tracks, hairlines, and labels
    match tab {
        TAB_DICTATION => {
            if let Some(f) = semibold {
                draw_text_line(&mut pixmap, f, "Диктовка", CONTENT_X, 32.0, 15.5, dpi_scale, pal.text, 1.0);
            }

            // Card 1: Hotkey, Language, InsertionMode
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 48.0, CONTENT_W, 212.0),
                &pal,
                dpi_scale,
            );
            draw_recessed_track(&mut pixmap, LogicalRect::new(200.0, 74.0, 408.0, 30.0), &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 112.0, &pal, dpi_scale);
            draw_recessed_track(&mut pixmap, LogicalRect::new(342.0, 119.0, 266.0, 28.0), &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 154.0, &pal, dpi_scale);
            draw_recessed_track(&mut pixmap, LogicalRect::new(200.0, 182.0, 408.0, 56.0), &pal, dpi_scale);

            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Горячая клавиша", 202.0, 66.0, 11.5, dpi_scale, pal.text, 1.0);
                let hint = "Удержание / двойное нажатие";
                let hw = measure_text_width(f, hint, 10.0);
                draw_text_line(
                    &mut pixmap,
                    f,
                    hint,
                    608.0 - hw,
                    66.0,
                    10.0,
                    dpi_scale,
                    pal.muted,
                    1.0,
                );
                draw_text_line(&mut pixmap, f, "Язык", 202.0, 137.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Режим ввода", 202.0, 174.0, 11.5, dpi_scale, pal.text, 1.0);
                let desc = truncate_label_to_width(f, state.insertion_mode.description(), 10.5, 406.0);
                draw_text_line(&mut pixmap, f, &desc, 202.0, 252.0, 10.5, dpi_scale, pal.muted, 1.0);
            }

            // Card 2: Text & Dictionary
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 272.0, CONTENT_W, 168.0),
                &pal,
                dpi_scale,
            );
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 314.0, &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 356.0, &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 398.0, &pal, dpi_scale);
            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Словарь замен", 202.0, 417.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "replacements.toml", 202.0, 431.0, 10.0, dpi_scale, pal.muted, 1.0);
            }
        }
        TAB_COMPANION => {
            if let Some(f) = semibold {
                draw_text_line(&mut pixmap, f, "Компаньон", CONTENT_X, 32.0, 15.5, dpi_scale, pal.text, 1.0);
            }

            let (grid_bottom, _, card1_h, card2_y) = companion_layout_metrics(custom_packs.len());
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 48.0, CONTENT_W, card1_h),
                &pal,
                dpi_scale,
            );
            if !custom_packs.is_empty() {
                draw_hairline(
                    &mut pixmap,
                    CONTENT_X,
                    CONTENT_X + CONTENT_W,
                    grid_bottom + 7.0,
                    &pal,
                    dpi_scale,
                );
            }

            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, card2_y, CONTENT_W, 168.0),
                &pal,
                dpi_scale,
            );
            draw_recessed_track(
                &mut pixmap,
                LogicalRect::new(306.0, card2_y + 8.0, 302.0, 28.0),
                &pal,
                dpi_scale,
            );
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, card2_y + 44.0, &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, card2_y + 84.0, &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, card2_y + 126.0, &pal, dpi_scale);
            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Угол экрана", 202.0, card2_y + 26.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Позиция на экране", 202.0, card2_y + 68.0, 11.5, dpi_scale, pal.text, 1.0);
            }
        }
        TAB_APPEARANCE => {
            if let Some(f) = semibold {
                draw_text_line(&mut pixmap, f, "Оформление", CONTENT_X, 32.0, 15.5, dpi_scale, pal.text, 1.0);
            }

            // Live HUD preview banner
            let stage_rect = LogicalRect::new(CONTENT_X, 48.0, CONTENT_W, 74.0);
            if let Some(stage) = rounded_rect_path(stage_rect.x, stage_rect.y, stage_rect.w, stage_rect.h, 12.0) {
                let mut sp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                let stops = if pal.is_light {
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(216, 226, 242, 255)),
                        GradientStop::new(0.55, Color::from_rgba8(226, 222, 243, 255)),
                        GradientStop::new(1.0, Color::from_rgba8(212, 234, 240, 255)),
                    ]
                } else {
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(29, 36, 56, 255)),
                        GradientStop::new(0.55, Color::from_rgba8(39, 34, 62, 255)),
                        GradientStop::new(1.0, Color::from_rgba8(24, 48, 60, 255)),
                    ]
                };
                if let Some(grad) = LinearGradient::new(
                    Point::from_xy(stage_rect.x, stage_rect.y),
                    Point::from_xy(stage_rect.x + stage_rect.w, stage_rect.y + stage_rect.h),
                    stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    sp.shader = grad;
                } else {
                    sp.set_color_rgba8(pal.surface.0, pal.surface.1, pal.surface.2, 255);
                }
                pixmap.fill_path(&stage, &sp, FillRule::Winding, xform, None);

                let mut bp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                bp.set_color_rgba8(
                    pal.border_rgba.0,
                    pal.border_rgba.1,
                    pal.border_rgba.2,
                    pal.border_rgba.3,
                );
                pixmap.stroke_path(
                    &stage,
                    &bp,
                    &Stroke {
                        width: 1.0,
                        ..Default::default()
                    },
                    xform,
                    None,
                );
            }

            let mut demo = HudVisualState::new(false);
            demo.appearance = appearance.clone();
            demo.system_is_light = state.system_is_light;
            let demo_bands = [
                0.35 + 0.30 * (preview_time_s * 4.0).sin().abs(),
                0.55 + 0.30 * (preview_time_s * 5.2 + 0.6).sin().abs(),
                0.72 + 0.22 * (preview_time_s * 6.0 + 1.2).sin().abs(),
                0.85,
                0.92,
                0.82,
                0.65 + 0.25 * (preview_time_s * 5.4 + 2.1).sin().abs(),
                0.48 + 0.25 * (preview_time_s * 4.7 + 2.8).sin().abs(),
                0.32 + 0.22 * (preview_time_s * 4.1 + 3.4).sin().abs(),
            ];
            let demo_db = demo_loudness(preview_time_s);
            demo.apply_event(HudEvent::Listening {
                mode: dictator_protocol::CaptureMode::Hold,
                level: 0.68,
                db: demo_db,
                bands: demo_bands,
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            });
            demo.snap_springs();
            demo.time_s = preview_time_s;
            if let Some(wf) = preview_waveform {
                demo.waveform = wf.clone();
                demo.smoothed_level = wf.energy_smooth;
            } else {
                demo.waveform.seed_preview(preview_time_s, demo_bands, 0.68);
                demo.smoothed_level = 0.68;
            }
            if let Some(ds) = preview_dot_scope {
                demo.dot_scope = ds.clone();
            } else {
                demo.dot_scope.seed_preview(
                    preview_time_s,
                    DotScopeStage::Recording,
                    appearance.hud_size,
                );
            }
            let pill_h = appearance.hud_size.pill_height_logical().min(50.0);
            let pill_y = 48.0 + (74.0 - pill_h) * 0.5;
            draw_pill_inside_pixmap(&mut pixmap, &demo, 206.0, pill_y, 196.0, pill_h, 1.0, dpi_scale, true);

            if let Some(f) = semibold {
                let title = "Предпросмотр HUD";
                let tw = measure_text_width(f, title, 11.5);
                draw_text_line(&mut pixmap, f, title, 602.0 - tw, 81.0, 11.5, dpi_scale, pal.text, 0.92);
            }
            if let Some(f) = font {
                let meta = format!(
                    "{} • {}",
                    appearance.hud_theme.label(),
                    appearance.waveform_style.label()
                );
                let mw = measure_text_width(f, &meta, 10.5);
                draw_text_line(&mut pixmap, f, &meta, 602.0 - mw, 98.0, 10.5, dpi_scale, pal.muted, 0.95);
            }

            // Card 1: Glass & Sizes (y = 134..294)
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 134.0, CONTENT_W, 160.0),
                &pal,
                dpi_scale,
            );
            for track_y in [140.0, 180.0, 220.0, 260.0] {
                draw_recessed_track(
                    &mut pixmap,
                    LogicalRect::new(312.0, track_y, 296.0, 28.0),
                    &pal,
                    dpi_scale,
                );
            }
            for div_y in [174.0, 214.0, 254.0] {
                draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, div_y, &pal, dpi_scale);
            }
            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Тема стекла", 202.0, 158.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Плотность", 202.0, 198.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Размер HUD", 202.0, 238.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Размер бабла", 202.0, 278.0, 11.5, dpi_scale, pal.text, 1.0);
            }

            // Card 2: Waveform & Accent (y = 306..458)
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 306.0, CONTENT_W, 152.0),
                &pal,
                dpi_scale,
            );
            draw_recessed_track(&mut pixmap, LogicalRect::new(200.0, 336.0, 408.0, 58.0), &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 406.0, &pal, dpi_scale);
            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Визуализация волны", 202.0, 326.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Акцент", 202.0, 436.0, 11.5, dpi_scale, pal.text, 1.0);
            }
        }
        TAB_HISTORY => {
            if let Some(f) = semibold {
                draw_text_line(&mut pixmap, f, "История", CONTENT_X, 32.0, 15.5, dpi_scale, pal.text, 1.0);
            }

            // Card 1: Persistence toggle & note (y = 48..114)
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 48.0, CONTENT_W, 66.0),
                &pal,
                dpi_scale,
            );
            if let Some(f) = font {
                let note = if state.persist_history {
                    "Хранится на этом компьютере в history.json. При выключении файл удаляется."
                } else {
                    "Сейчас история хранится только в памяти и исчезает при выходе."
                };
                let note = truncate_label_to_width(f, note, 10.0, 404.0);
                draw_text_line(&mut pixmap, f, &note, 202.0, 102.0, 10.0, dpi_scale, pal.muted, 1.0);
            }

            // Card 2: Recent dictations, newest first
            let entries = history_page_entries(&state.history, history_page);
            let list_h = (entries.len().max(1) as f32) * HISTORY_ROW_H;
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, HISTORY_LIST_Y, CONTENT_W, list_h),
                &pal,
                dpi_scale,
            );
            for slot in 1..entries.len() {
                let y = HISTORY_LIST_Y + (slot as f32) * HISTORY_ROW_H;
                draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, y, &pal, dpi_scale);
            }
            if let Some(f) = font {
                if entries.is_empty() {
                    let empty = "Здесь появятся последние диктовки";
                    let tw = measure_text_width(f, empty, 11.5);
                    draw_text_line(
                        &mut pixmap,
                        f,
                        empty,
                        CONTENT_X + (CONTENT_W - tw) * 0.5,
                        HISTORY_LIST_Y + HISTORY_ROW_H * 0.5 + 4.0,
                        11.5,
                        dpi_scale,
                        pal.muted,
                        1.0,
                    );
                }
                let now = unix_now_secs();
                for (slot, entry) in entries.iter().enumerate() {
                    let y = HISTORY_LIST_Y + (slot as f32) * HISTORY_ROW_H;
                    let line = history_preview_line(&entry.text);
                    let line = truncate_label_to_width(f, &line, 11.5, 292.0);
                    draw_text_line(&mut pixmap, f, &line, 202.0, y + 21.0, 11.5, dpi_scale, pal.text, 1.0);
                    let age = history_age_label(now, entry.timestamp_secs);
                    draw_text_line(&mut pixmap, f, &age, 202.0, y + 37.0, 10.0, dpi_scale, pal.muted, 1.0);
                }
                let pages = history_page_count(state.history.len());
                if pages > 1 {
                    let page = clamped_history_page(state.history.len(), history_page);
                    let label = format!("{} / {pages}", page + 1);
                    let tw = measure_text_width(f, &label, 11.0);
                    draw_text_line(
                        &mut pixmap,
                        f,
                        &label,
                        CONTENT_X + 56.0 - tw * 0.5,
                        HISTORY_FOOTER_Y + 17.0,
                        11.0,
                        dpi_scale,
                        pal.muted,
                        1.0,
                    );
                }
            }
        }
        _ => {
            if let Some(f) = semibold {
                draw_text_line(&mut pixmap, f, "Звук и система", CONTENT_X, 32.0, 15.5, dpi_scale, pal.text, 1.0);
            }

            // Card 1: Sound & Microphone (y = 48..272)
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 48.0, CONTENT_W, 224.0),
                &pal,
                dpi_scale,
            );
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 90.0, &pal, dpi_scale);
            draw_recessed_track(&mut pixmap, LogicalRect::new(278.0, 97.0, 330.0, 28.0), &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 132.0, &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 174.0, &pal, dpi_scale);

            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Сигнал", 202.0, 115.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(&mut pixmap, f, "Громкость", 202.0, 157.0, 11.5, dpi_scale, pal.text, 1.0);
                let pct = format!("{}%", state.sound_volume);
                let pw = measure_text_width(f, &pct, 11.5);
                draw_text_line(&mut pixmap, f, &pct, 606.0 - pw, 157.0, 11.5, dpi_scale, pal.muted, 1.0);

                let mic_name = state.microphone.as_deref().unwrap_or("Микрофон: по умолчанию");
                let mic_label = truncate_label_to_width(f, mic_name, 11.5, 264.0);
                draw_text_line(&mut pixmap, f, &mic_label, 202.0, 201.0, 11.5, dpi_scale, pal.text, 1.0);
            }

            draw_mic_meter(
                &mut pixmap,
                LogicalRect::new(202.0, 220.0, 406.0, 16.0),
                mic_test_active,
                mic_level,
                mic_db,
                mic_peak_hold,
                &pal,
                font,
                dpi_scale,
            );

            // Card 2: System (y = 286..412)
            draw_group_card(
                &mut pixmap,
                LogicalRect::new(CONTENT_X, 286.0, CONTENT_W, 126.0),
                &pal,
                dpi_scale,
            );
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 328.0, &pal, dpi_scale);
            draw_hairline(&mut pixmap, CONTENT_X, CONTENT_X + CONTENT_W, 370.0, &pal, dpi_scale);
            if let Some(f) = font {
                draw_text_line(&mut pixmap, f, "Папка данных", 202.0, 395.0, 11.5, dpi_scale, pal.text, 1.0);
                draw_text_line(
                    &mut pixmap,
                    f,
                    APP_ATTRIBUTION,
                    CONTENT_X,
                    436.0,
                    10.5,
                    dpi_scale,
                    pal.muted,
                    0.95,
                );
            }
        }
    }

    // 4. Interactive Controls
    let layout = build_settings_layout(tab, custom_packs.len(), custom_pack_page, &state.history, history_page);
    for item in layout {
        let is_hover = hovered == Some(item.id);
        let r = item.rect;

        match item.id {
            SettingsControlId::Tab(i) => {
                let title = match i {
                    TAB_DICTATION => "Диктовка",
                    TAB_COMPANION => "Компаньон",
                    TAB_APPEARANCE => "Оформление",
                    TAB_HISTORY => "История",
                    _ => "Звук и система",
                };
                draw_sidebar_item(
                    &mut pixmap,
                    i,
                    r,
                    title,
                    tab == i,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::TestAnimation => {
                draw_test_animation_button(
                    &mut pixmap,
                    r,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::Mascot(kind) => {
                let selected =
                    appearance.custom_mascot_pack.is_none() && appearance.mascot == kind;
                draw_mascot_tile(
                    &mut pixmap,
                    r,
                    selected,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    dpi_scale,
                );
                let mut rig = card_rig.clone();
                if !selected {
                    rig.celebrate = 0.0;
                }
                draw_mascot(
                    &mut pixmap,
                    kind,
                    MascotStyle::Cartoon2d,
                    None,
                    &rig,
                    if selected {
                        MascotActivity::Listening
                    } else {
                        MascotActivity::Idle
                    },
                    appearance.accent_color,
                    r.x + r.w * 0.5,
                    r.y + 25.0,
                    38.0,
                    dpi_scale,
                );
                if let Some(f) = if selected { semibold } else { font } {
                    let lbl = truncate_label_to_width(f, kind.label(), 11.0, r.w - 8.0);
                    let tw = measure_text_width(f, &lbl, 11.0);
                    draw_text_line(
                        &mut pixmap,
                        f,
                        &lbl,
                        r.x + (r.w - tw) * 0.5,
                        r.y + 57.0,
                        11.0,
                        dpi_scale,
                        if selected { pal.text } else { pal.muted },
                        1.0,
                    );
                }
            }
            SettingsControlId::OpenMascotsDir => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    "Папка маскотов",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::RefreshCustomPacks => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    "Обновить",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::CustomPack(idx) => {
                if let Some(pack_name) = custom_packs.get(idx) {
                    let selected = appearance.custom_mascot_pack.as_deref() == Some(pack_name);
                    draw_mascot_tile(
                        &mut pixmap,
                        r,
                        selected,
                        is_hover,
                        appearance.accent_color,
                        &pal,
                        dpi_scale,
                    );
                    if let Some(pm) = custom_pack_idle_preview(pack_name) {
                        let sw = pm.width().max(1) as f32;
                        let sh = pm.height().max(1) as f32;
                        let s = (20.0 / sw.max(sh)) * dpi_scale;
                        let tx = (r.x + 15.0) * dpi_scale - sw * s * 0.5;
                        let ty = (r.y + r.h * 0.5) * dpi_scale - sh * s * 0.5;
                        let xf = Transform::from_translate(tx, ty).pre_scale(s, s);
                        let paint = PixmapPaint {
                            opacity: 1.0,
                            blend_mode: tiny_skia::BlendMode::SourceOver,
                            quality: FilterQuality::Bilinear,
                        };
                        pixmap.draw_pixmap(0, 0, pm.as_ref(), &paint, xf, None);
                    }
                    if let Some(f) = if selected { semibold } else { font } {
                        let avail = (r.w - 34.0).max(20.0);
                        let lbl = truncate_label_to_width(f, pack_name, 10.5, avail);
                        draw_text_line(
                            &mut pixmap,
                            f,
                            &lbl,
                            r.x + 28.0,
                            r.y + r.h * 0.5 + 3.5,
                            10.5,
                            dpi_scale,
                            if selected { pal.text } else { pal.muted },
                            1.0,
                        );
                    }
                }
            }
            SettingsControlId::CustomPackPrev => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    "<",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::CustomPackNext => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    ">",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::Theme(t) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    t.label(),
                    appearance.hud_theme == t,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::GlassStrength(gs) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    gs.label(),
                    appearance.glass_strength == gs,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::HudSize(sz) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    sz.label(),
                    appearance.hud_size == sz,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::BubbleSize(bs) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    bs.label(),
                    appearance.bubble_size == bs,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::WaveformStyle(wf) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    wf.label(),
                    appearance.waveform_style == wf,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::AccentColor(ac) => {
                let selected = appearance.accent_color == ac;
                let (cr, cg, cb) = ac.rgb();
                let cx = r.x + r.w * 0.5;
                let cy = r.y + r.h * 0.5;
                if selected || is_hover {
                    if let Some(ring) = PathBuilder::from_circle(cx, cy, 12.5) {
                        let mut rp = Paint {
                            anti_alias: true,
                            ..Default::default()
                        };
                        rp.set_color_rgba8(
                            pal.text.0,
                            pal.text.1,
                            pal.text.2,
                            if selected { 220 } else { 100 },
                        );
                        pixmap.stroke_path(
                            &ring,
                            &rp,
                            &Stroke {
                                width: 1.8,
                                ..Default::default()
                            },
                            xform,
                            None,
                        );
                    }
                }
                if let Some(dot) = PathBuilder::from_circle(cx, cy, 8.8) {
                    let mut dp = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    dp.set_color_rgba8(cr, cg, cb, 255);
                    pixmap.fill_path(&dot, &dp, FillRule::Winding, xform, None);
                }
            }
            SettingsControlId::ToggleAlwaysVisible => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Всегда на экране",
                    appearance.always_visible_idle,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleFlightAnimation => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Полёт слов к курсору",
                    appearance.flight_animation,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::Hotkey(hk) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    hk.label(),
                    state.hotkey == hk,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::LangMode(lang) => {
                let short = match lang {
                    LangMode::RuEn => "RU + EN",
                    LangMode::RuOnly => "Только RU",
                    LangMode::EnOnly => "Только EN",
                };
                draw_segment_item(
                    &mut pixmap,
                    r,
                    short,
                    state.lang_mode == lang,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::InsertionMode(mode) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    mode.label(),
                    state.insertion_mode == mode,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleStripEllipsis => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Убирать «...» в конце фразы",
                    state.strip_trailing_ellipsis,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleStripPeriod => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Убирать точку в конце",
                    state.strip_trailing_period,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleShowLiveBubble => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Показывать живой текст (пилюля)",
                    state.show_live_text,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::OpenDictionary => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    "Открыть...",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::Anchor(anchor) => {
                let short = match anchor {
                    HudAnchor::TopLeft => "Верх Л",
                    HudAnchor::TopRight => "Верх П",
                    HudAnchor::BottomLeft => "Низ Л",
                    HudAnchor::BottomRight => "Низ П",
                    HudAnchor::BottomCenter => "Центр",
                };
                draw_segment_item(
                    &mut pixmap,
                    r,
                    short,
                    appearance.default_anchor == anchor,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::ResetPosition => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    "Сбросить к углу",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleSoundEnabled => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Звуковые сигналы",
                    state.sound_enabled,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::SoundPreset(preset) => {
                draw_segment_item(
                    &mut pixmap,
                    r,
                    preset.label(),
                    state.sound_preset == preset,
                    is_hover,
                    &pal,
                    font,
                    semibold,
                    dpi_scale,
                );
            }
            SettingsControlId::VolumeSlider => {
                draw_volume_slider(
                    &mut pixmap,
                    r,
                    state.sound_volume,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleMicTest => {
                let label = if mic_test_active {
                    "Остановить тест"
                } else {
                    "Тест микрофона"
                };
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    label,
                    mic_test_active,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleAutostart => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Запускать с Windows",
                    state.autostart,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::ToggleHideInFullscreen => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Скрывать в играх и полноэкранном видео",
                    appearance.hide_in_fullscreen,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::TogglePersistHistory => {
                draw_toggle_row(
                    &mut pixmap,
                    r,
                    "Сохранять историю после перезапуска",
                    state.persist_history,
                    is_hover,
                    (ar, ag, ab),
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::CopyHistoryItem(id) => {
                let copied = copied_history_id == Some(id);
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    if copied { "Скопировано" } else { "Копировать" },
                    copied,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::HistoryPrev
            | SettingsControlId::HistoryNext
            | SettingsControlId::ClearHistory => {
                let label = match item.id {
                    SettingsControlId::HistoryPrev => "<",
                    SettingsControlId::HistoryNext => ">",
                    _ => "Очистить историю",
                };
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    label,
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
            SettingsControlId::OpenDataDir => {
                draw_quiet_button(
                    &mut pixmap,
                    r,
                    "Открыть...",
                    false,
                    is_hover,
                    appearance.accent_color,
                    &pal,
                    font,
                    dpi_scale,
                );
            }
        }
    }

    Some(pixmap)
}

fn truncate_label_to_width(font: &fontdue::Font, text: &str, font_px: f32, max_w: f32) -> String {
    if measure_text_width(font, text, font_px) <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let candidate = format!("{out}{ch}…");
        if measure_text_width(font, &candidate, font_px) > max_w {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "…".to_string()
    } else {
        format!("{out}…")
    }
}

fn draw_group_card(pixmap: &mut Pixmap, r: LogicalRect, pal: &UiPalette, dpi_scale: f32) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 12.0) {
        let mut bg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bg.set_color_rgba8(pal.surface.0, pal.surface.1, pal.surface.2, 255);
        pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);

        let mut border = Paint {
            anti_alias: true,
            ..Default::default()
        };
        border.set_color_rgba8(
            pal.border_rgba.0,
            pal.border_rgba.1,
            pal.border_rgba.2,
            pal.border_rgba.3,
        );
        pixmap.stroke_path(
            &path,
            &border,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }
}

fn draw_hairline(
    pixmap: &mut Pixmap,
    x0: f32,
    x1: f32,
    y: f32,
    pal: &UiPalette,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + 1.0, y);
    pb.line_to(x1 - 1.0, y);
    if let Some(line) = pb.finish() {
        let mut p = Paint::default();
        p.set_color_rgba8(
            pal.hairline_rgba.0,
            pal.hairline_rgba.1,
            pal.hairline_rgba.2,
            pal.hairline_rgba.3,
        );
        pixmap.stroke_path(
            &line,
            &p,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }
}

fn draw_v_hairline(
    pixmap: &mut Pixmap,
    x: f32,
    y0: f32,
    y1: f32,
    pal: &UiPalette,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let mut pb = PathBuilder::new();
    pb.move_to(x, y0);
    pb.line_to(x, y1);
    if let Some(line) = pb.finish() {
        let mut p = Paint::default();
        p.set_color_rgba8(
            pal.hairline_rgba.0,
            pal.hairline_rgba.1,
            pal.hairline_rgba.2,
            pal.hairline_rgba.3,
        );
        pixmap.stroke_path(
            &line,
            &p,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }
}

fn draw_recessed_track(pixmap: &mut Pixmap, r: LogicalRect, pal: &UiPalette, dpi_scale: f32) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 8.0) {
        let mut bg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bg.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segment_item(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    label: &str,
    selected: bool,
    hovered: bool,
    pal: &UiPalette,
    font: Option<&fontdue::Font>,
    semibold: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    if selected || hovered {
        if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 6.0) {
            let mut bg = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if selected {
                bg.set_color_rgba8(pal.seg_active.0, pal.seg_active.1, pal.seg_active.2, 255);
            } else if pal.is_light {
                bg.set_color_rgba8(255, 255, 255, 130);
            } else {
                bg.set_color_rgba8(255, 255, 255, 16);
            }
            pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);

            if selected {
                let mut border = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                if pal.is_light {
                    border.set_color_rgba8(15, 23, 42, 24);
                } else {
                    border.set_color_rgba8(255, 255, 255, 22);
                }
                pixmap.stroke_path(
                    &path,
                    &border,
                    &Stroke {
                        width: 1.0,
                        ..Default::default()
                    },
                    xform,
                    None,
                );
            }
        }
    }

    let text_font = if selected { semibold.or(font) } else { font };
    if let Some(f) = text_font {
        let font_px = 11.0;
        let lbl = truncate_label_to_width(f, label, font_px, (r.w - 8.0).max(8.0));
        let tw = measure_text_width(f, &lbl, font_px);
        let tx = r.x + (r.w - tw) * 0.5;
        let ty = r.y + r.h * 0.5 + 3.8;
        let col = if selected || hovered { pal.text } else { pal.muted };
        draw_text_line(pixmap, f, &lbl, tx, ty, font_px, dpi_scale, col, 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_quiet_button(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    label: &str,
    active: bool,
    hovered: bool,
    accent: AccentColor,
    pal: &UiPalette,
    font: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let (ar, ag, ab) = accent.rgb();
    if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 7.0) {
        let mut bg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if active {
            bg.set_color_rgba8(ar, ag, ab, if pal.is_light { 42 } else { 52 });
        } else if hovered {
            bg.set_color_rgba8(
                pal.surface_hover.0,
                pal.surface_hover.1,
                pal.surface_hover.2,
                255,
            );
        } else {
            bg.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        }
        pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);

        let mut border = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if active {
            border.set_color_rgba8(ar, ag, ab, 175);
        } else {
            border.set_color_rgba8(
                pal.border_rgba.0,
                pal.border_rgba.1,
                pal.border_rgba.2,
                pal.border_rgba.3,
            );
        }
        pixmap.stroke_path(
            &path,
            &border,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    if let Some(f) = font {
        let font_px = 11.0;
        let lbl = truncate_label_to_width(f, label, font_px, (r.w - 10.0).max(8.0));
        let tw = measure_text_width(f, &lbl, font_px);
        let tx = r.x + (r.w - tw) * 0.5;
        let ty = r.y + r.h * 0.5 + 3.8;
        draw_text_line(pixmap, f, &lbl, tx, ty, font_px, dpi_scale, pal.text, 1.0);
    }
}

fn draw_test_animation_button(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    hovered: bool,
    accent: AccentColor,
    pal: &UiPalette,
    font: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let (ar, ag, ab) = accent.rgb();
    if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 7.0) {
        let mut bg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if hovered {
            bg.set_color_rgba8(ar, ag, ab, if pal.is_light { 44 } else { 52 });
        } else {
            bg.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        }
        pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);

        let mut border = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if hovered {
            border.set_color_rgba8(ar, ag, ab, 150);
        } else {
            border.set_color_rgba8(
                pal.border_rgba.0,
                pal.border_rgba.1,
                pal.border_rgba.2,
                pal.border_rgba.3,
            );
        }
        pixmap.stroke_path(
            &path,
            &border,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    let label = "Тест анимации";
    if let Some(f) = font {
        let font_px = 11.0;
        let tw = measure_text_width(f, label, font_px);
        let icon_w = 10.0;
        let total_w = icon_w + tw;
        let start_x = r.x + (r.w - total_w) * 0.5;
        draw_play_icon(pixmap, start_x + 3.5, r.y + r.h * 0.5, (ar, ag, ab), dpi_scale);
        draw_text_line(
            pixmap,
            f,
            label,
            start_x + icon_w,
            r.y + r.h * 0.5 + 3.8,
            font_px,
            dpi_scale,
            pal.text,
            1.0,
        );
    }
}

fn draw_play_icon(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    rgb: (u8, u8, u8),
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 2.5, cy - 3.8);
    pb.line_to(cx + 3.8, cy);
    pb.line_to(cx - 2.5, cy + 3.8);
    pb.close();
    if let Some(tri) = pb.finish() {
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(rgb.0, rgb.1, rgb.2, 240);
        pixmap.fill_path(&tri, &p, FillRule::Winding, xform, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_sidebar_item(
    pixmap: &mut Pixmap,
    tab_idx: usize,
    r: LogicalRect,
    label: &str,
    selected: bool,
    hovered: bool,
    accent: AccentColor,
    pal: &UiPalette,
    font: Option<&fontdue::Font>,
    semibold: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let (ar, ag, ab) = accent.rgb();
    if selected || hovered {
        if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 8.0) {
            let mut bg = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if selected {
                bg.set_color_rgba8(ar, ag, ab, if pal.is_light { 34 } else { 38 });
            } else if pal.is_light {
                bg.set_color_rgba8(15, 23, 42, 12);
            } else {
                bg.set_color_rgba8(255, 255, 255, 14);
            }
            pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);
        }
    }

    if selected {
        if let Some(bar) = rounded_rect_path(r.x + 2.0, r.y + 8.0, 3.0, r.h - 16.0, 1.5) {
            let mut bp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            bp.set_color_rgba8(ar, ag, ab, 245);
            pixmap.fill_path(&bar, &bp, FillRule::Winding, xform, None);
        }
    }

    let icon_color = if selected {
        (ar, ag, ab)
    } else if hovered {
        pal.text
    } else {
        pal.muted
    };
    draw_sidebar_icon(
        pixmap,
        tab_idx,
        r.x + 19.0,
        r.y + r.h * 0.5,
        icon_color,
        dpi_scale,
    );

    let text_font = if selected { semibold.or(font) } else { font };
    if let Some(f) = text_font {
        let lbl = truncate_label_to_width(f, label, 12.0, r.w - 38.0);
        let col = if selected || hovered { pal.text } else { pal.muted };
        draw_text_line(
            pixmap,
            f,
            &lbl,
            r.x + 32.0,
            r.y + r.h * 0.5 + 4.0,
            12.0,
            dpi_scale,
            col,
            1.0,
        );
    }
}

fn draw_sidebar_icon(
    pixmap: &mut Pixmap,
    tab_idx: usize,
    cx: f32,
    cy: f32,
    rgb: (u8, u8, u8),
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let mut stroke_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    stroke_paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 240);
    let stroke = Stroke {
        width: 1.4,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let mut fill_paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    fill_paint.set_color_rgba8(rgb.0, rgb.1, rgb.2, 240);

    match tab_idx {
        TAB_DICTATION => {
            // Minimal monochrome microphone capsule + U-cradle + stem
            if let Some(cap) = rounded_rect_path(cx - 2.3, cy - 6.0, 4.6, 7.6, 2.3) {
                pixmap.stroke_path(&cap, &stroke_paint, &stroke, xform, None);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 4.6, cy - 1.2);
            pb.cubic_to(cx - 4.6, cy + 4.2, cx + 4.6, cy + 4.2, cx + 4.6, cy - 1.2);
            pb.move_to(cx, cy + 3.2);
            pb.line_to(cx, cy + 6.0);
            pb.move_to(cx - 2.8, cy + 6.0);
            pb.line_to(cx + 2.8, cy + 6.0);
            if let Some(stand) = pb.finish() {
                pixmap.stroke_path(&stand, &stroke_paint, &stroke, xform, None);
            }
        }
        TAB_COMPANION => {
            // Minimal monochrome paw print (1 pad + 3 toes)
            if let Some(pad) = PathBuilder::from_circle(cx, cy + 1.8, 3.0) {
                pixmap.fill_path(&pad, &fill_paint, FillRule::Winding, xform, None);
            }
            for (dx, dy, rad) in [(-4.2, -2.0, 1.35), (0.0, -4.0, 1.45), (4.2, -2.0, 1.35)] {
                if let Some(toe) = PathBuilder::from_circle(cx + dx, cy + dy, rad) {
                    pixmap.fill_path(&toe, &fill_paint, FillRule::Winding, xform, None);
                }
            }
        }
        TAB_APPEARANCE => {
            // Two minimalist horizontal adjustment sliders
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 5.5, cy - 3.0);
            pb.line_to(cx + 5.5, cy - 3.0);
            pb.move_to(cx - 5.5, cy + 3.0);
            pb.line_to(cx + 5.5, cy + 3.0);
            if let Some(lines) = pb.finish() {
                pixmap.stroke_path(&lines, &stroke_paint, &stroke, xform, None);
            }
            for (kx, ky) in [(cx - 1.8, cy - 3.0), (cx + 2.2, cy + 3.0)] {
                if let Some(knob) = PathBuilder::from_circle(kx, ky, 1.8) {
                    pixmap.fill_path(&knob, &fill_paint, FillRule::Winding, xform, None);
                }
            }
        }
        TAB_HISTORY => {
            // Minimal clock face
            if let Some(face) = PathBuilder::from_circle(cx, cy, 5.6) {
                pixmap.stroke_path(&face, &stroke_paint, &stroke, xform, None);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(cx, cy - 3.0);
            pb.line_to(cx, cy);
            pb.line_to(cx + 2.4, cy + 1.4);
            if let Some(hands) = pb.finish() {
                pixmap.stroke_path(&hands, &stroke_paint, &stroke, xform, None);
            }
        }
        _ => {
            // Minimal speaker cone + acoustic arc
            let mut cone = PathBuilder::new();
            cone.move_to(cx - 5.2, cy - 2.0);
            cone.line_to(cx - 2.6, cy - 2.0);
            cone.line_to(cx + 0.6, cy - 4.8);
            cone.line_to(cx + 0.6, cy + 4.8);
            cone.line_to(cx - 2.6, cy + 2.0);
            cone.line_to(cx - 5.2, cy + 2.0);
            cone.close();
            if let Some(path) = cone.finish() {
                pixmap.stroke_path(&path, &stroke_paint, &stroke, xform, None);
            }
            let mut arc = PathBuilder::new();
            arc.move_to(cx + 3.0, cy - 2.6);
            arc.quad_to(cx + 5.0, cy, cx + 3.0, cy + 2.6);
            arc.move_to(cx + 4.8, cy - 4.4);
            arc.quad_to(cx + 7.6, cy, cx + 4.8, cy + 4.4);
            if let Some(waves) = arc.finish() {
                pixmap.stroke_path(&waves, &stroke_paint, &stroke, xform, None);
            }
        }
    }
}

fn draw_mascot_tile(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    selected: bool,
    hovered: bool,
    accent: AccentColor,
    pal: &UiPalette,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let (ar, ag, ab) = accent.rgb();
    if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 10.0) {
        let mut bg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if selected {
            bg.set_color_rgba8(ar, ag, ab, if pal.is_light { 34 } else { 38 });
        } else if hovered {
            bg.set_color_rgba8(
                pal.surface_hover.0,
                pal.surface_hover.1,
                pal.surface_hover.2,
                255,
            );
        } else {
            bg.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        }
        pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);

        if selected {
            let mut stroke_paint = Paint {
                anti_alias: true,
                ..Default::default()
            };
            stroke_paint.set_color_rgba8(ar, ag, ab, 235);
            pixmap.stroke_path(
                &path,
                &stroke_paint,
                &Stroke {
                    width: 1.5,
                    ..Default::default()
                },
                xform,
                None,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_toggle_row(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    label: &str,
    enabled: bool,
    hovered: bool,
    accent_rgb: (u8, u8, u8),
    pal: &UiPalette,
    font: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    if hovered {
        if let Some(path) = rounded_rect_path(r.x + 3.0, r.y + 2.0, r.w - 6.0, r.h - 4.0, 8.0) {
            let mut bg = Paint {
                anti_alias: true,
                ..Default::default()
            };
            bg.set_color_rgba8(
                pal.surface_hover.0,
                pal.surface_hover.1,
                pal.surface_hover.2,
                if pal.is_light { 220 } else { 180 },
            );
            pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);
        }
    }

    if let Some(f) = font {
        let max_w = (r.w - 66.0).max(40.0);
        let lbl = truncate_label_to_width(f, label, 11.5, max_w);
        draw_text_line(
            pixmap,
            f,
            &lbl,
            r.x + 13.0,
            r.y + r.h * 0.5 + 4.0,
            11.5,
            dpi_scale,
            pal.text,
            1.0,
        );
    }

    // Toggle switch track + thumb on right
    let sw_w = 34.0;
    let sw_h = 19.0;
    let sw_x = r.x + r.w - sw_w - 12.0;
    let sw_y = r.y + (r.h - sw_h) * 0.5;
    if let Some(track) = rounded_rect_path(sw_x, sw_y, sw_w, sw_h, sw_h * 0.5) {
        let mut tp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if enabled {
            tp.set_color_rgba8(accent_rgb.0, accent_rgb.1, accent_rgb.2, 240);
        } else if pal.is_light {
            tp.set_color_rgba8(15, 23, 42, 42);
        } else {
            tp.set_color_rgba8(255, 255, 255, 38);
        }
        pixmap.fill_path(&track, &tp, FillRule::Winding, xform, None);
    }

    let thumb_x = if enabled {
        sw_x + sw_w - 9.5
    } else {
        sw_x + 9.5
    };
    let thumb_y = sw_y + sw_h * 0.5;
    if let Some(thumb) = PathBuilder::from_circle(thumb_x, thumb_y, 7.0) {
        let mut thp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        thp.set_color_rgba8(255, 255, 255, 252);
        pixmap.fill_path(&thumb, &thp, FillRule::Winding, xform, None);
    }
}

fn draw_volume_slider(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    volume: u8,
    hovered: bool,
    accent_rgb: (u8, u8, u8),
    pal: &UiPalette,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let track_x = r.x + 8.0;
    let track_w = (r.w - 16.0).max(1.0);
    let track_h = 5.0;
    let cy = r.y + r.h * 0.5;
    let track_y = cy - track_h * 0.5;

    if let Some(bg_track) = rounded_rect_path(track_x, track_y, track_w, track_h, 2.5) {
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        pixmap.fill_path(&bg_track, &p, FillRule::Winding, xform, None);
    }

    let frac = (volume.min(100) as f32) / 100.0;
    let fill_w = (track_w * frac).max(3.0);
    if let Some(fill_track) = rounded_rect_path(track_x, track_y, fill_w, track_h, 2.5) {
        let mut fp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        fp.set_color_rgba8(accent_rgb.0, accent_rgb.1, accent_rgb.2, 240);
        pixmap.fill_path(&fill_track, &fp, FillRule::Winding, xform, None);
    }

    let thumb_x = track_x + track_w * frac;
    let thumb_r = if hovered { 7.8 } else { 6.8 };
    if let Some(halo) = PathBuilder::from_circle(thumb_x, cy, thumb_r + 2.0) {
        let mut hp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        hp.set_color_rgba8(accent_rgb.0, accent_rgb.1, accent_rgb.2, 72);
        pixmap.fill_path(&halo, &hp, FillRule::Winding, xform, None);
    }
    if let Some(thumb) = PathBuilder::from_circle(thumb_x, cy, thumb_r) {
        let mut tp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        tp.set_color_rgba8(255, 255, 255, 252);
        pixmap.fill_path(&thumb, &tp, FillRule::Winding, xform, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_mic_meter(
    pixmap: &mut Pixmap,
    bar: LogicalRect,
    active: bool,
    level: f32,
    db: f32,
    peak_hold: f32,
    pal: &UiPalette,
    font: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);

    // Track background
    if let Some(bg) = rounded_rect_path(bar.x, bar.y, bar.w, bar.h, 6.0) {
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(pal.recessed.0, pal.recessed.1, pal.recessed.2, 255);
        pixmap.fill_path(&bg, &p, FillRule::Winding, xform, None);

        let mut bp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bp.set_color_rgba8(
            pal.border_rgba.0,
            pal.border_rgba.1,
            pal.border_rgba.2,
            pal.border_rgba.3,
        );
        pixmap.stroke_path(
            &bg,
            &bp,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    // Active green -> amber -> red gradient fill clipped to level width
    let norm = if active { level.clamp(0.0, 1.0) } else { 0.0 };
    if norm > 0.01 {
        let fill_w = (bar.w * norm).max(6.0);
        if let Some(fill) = rounded_rect_path(bar.x + 1.5, bar.y + 1.5, fill_w - 3.0, bar.h - 3.0, 4.5) {
            let mut fp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if let Some(grad) = LinearGradient::new(
                Point::from_xy(bar.x, bar.y),
                Point::from_xy(bar.x + bar.w, bar.y),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(52, 211, 153, 240)),
                    GradientStop::new(0.70, Color::from_rgba8(251, 191, 36, 245)),
                    GradientStop::new(0.90, Color::from_rgba8(239, 68, 68, 250)),
                    GradientStop::new(1.0, Color::from_rgba8(220, 38, 38, 255)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                fp.shader = grad;
            } else {
                fp.set_color_rgba8(52, 211, 153, 240);
            }
            pixmap.fill_path(&fill, &fp, FillRule::Winding, xform, None);
        }
    }

    // Tick marks (-45, -30, -18, -6 dB)
    for frac in [0.25f32, 0.50, 0.70, 0.90] {
        let tx = bar.x + bar.w * frac;
        let mut pb = PathBuilder::new();
        pb.move_to(tx, bar.y + 2.0);
        pb.line_to(tx, bar.y + bar.h - 2.0);
        if let Some(tick) = pb.finish() {
            let mut tp = Paint::default();
            tp.set_color_rgba8(
                pal.hairline_rgba.0,
                pal.hairline_rgba.1,
                pal.hairline_rgba.2,
                pal.hairline_rgba.3,
            );
            pixmap.stroke_path(
                &tick,
                &tp,
                &Stroke {
                    width: 1.0,
                    ..Default::default()
                },
                xform,
                None,
            );
        }
    }

    // Decaying peak-hold marker
    if active && peak_hold > 0.02 {
        let px = bar.x + (bar.w - 3.0) * peak_hold.clamp(0.0, 1.0);
        let mut pb = PathBuilder::new();
        pb.move_to(px, bar.y + 1.5);
        pb.line_to(px, bar.y + bar.h - 1.5);
        if let Some(line) = pb.finish() {
            let mut lp = Paint::default();
            lp.set_color_rgba8(255, 255, 255, 235);
            pixmap.stroke_path(
                &line,
                &lp,
                &Stroke {
                    width: 2.0,
                    ..Default::default()
                },
                xform,
                None,
            );
        }
    }

    if let Some(f) = font {
        let status = if active {
            format!("Уровень: {:.1} дБ", db.clamp(-60.0, 0.0))
        } else {
            "Нажмите «Тест микрофона» для проверки уровня сигнала".to_string()
        };
        draw_text_line(
            pixmap,
            f,
            &status,
            bar.x,
            bar.y + bar.h + 20.0,
            10.5,
            dpi_scale,
            pal.muted,
            1.0,
        );
    }
}

fn ensure_settings_class_registered() -> Result<(), String> {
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
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: SETTINGS_CLASS_NAME,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_win32();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.into() {
                reg_err = Some(format!("RegisterClassExW(settings) failed: {err}"));
            }
        }
    });

    if let Some(e) = reg_err {
        Err(e)
    } else {
        Ok(())
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = lparam.0 as *const CREATESTRUCTW;
        if !cs.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        as *mut SettingsWindowInner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                state.paint_to_hdc(hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == SETTINGS_TIMER_ID {
                let now = Instant::now();
                let dt = now
                    .duration_since(state.last_tick)
                    .as_secs_f32()
                    .clamp(1.0 / 240.0, 1.0 / 20.0);
                state.last_tick = now;
                state.preview_time_s += dt;
                let t = state.preview_time_s;
                let demo_bands = [
                    0.35 + 0.30 * (t * 4.0).sin().abs(),
                    0.55 + 0.30 * (t * 5.2 + 0.6).sin().abs(),
                    0.72 + 0.22 * (t * 6.0 + 1.2).sin().abs(),
                    0.85,
                    0.92,
                    0.82,
                    0.65 + 0.25 * (t * 5.4 + 2.1).sin().abs(),
                    0.48 + 0.25 * (t * 4.7 + 2.8).sin().abs(),
                    0.32 + 0.22 * (t * 4.1 + 3.4).sin().abs(),
                ];
                let demo_level = (0.58 + 0.28 * (t * 3.6).sin().abs()).clamp(0.2, 0.95);
                state
                    .preview_waveform
                    .step(dt, &demo_bands, demo_level, true);
                state.preview_dot_scope.advance(
                    dt,
                    DotScopeFrame {
                        stage: DotScopeStage::Recording,
                        visible: true,
                        loudness: demo_loudness(t),
                        reduce_motion: false,
                    },
                );
                state
                    .card_rig
                    .step(dt, MascotActivity::Idle, 0.0, state.hovered.is_some());
                if state.mic_test_active && state.mic_peak_hold > state.mic_level {
                    state.mic_peak_hold = (state.mic_peak_hold - 0.36 * dt).max(state.mic_level);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let lx = x_px / state.dpi_scale.max(0.5);
            let ly = y_px / state.dpi_scale.max(0.5);
            if state.dragging_slider {
                let new_vol = state.slider_volume_from_x(lx);
                if new_vol != state.state.sound_volume {
                    state.state.sound_volume = new_vol;
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            let new_hover = build_settings_layout(
                state.active_tab,
                state.custom_packs.len(),
                state.custom_pack_page,
                &state.state.history,
                state.history_page,
            )
            .into_iter()
            .find(|t| t.rect.contains(lx, ly))
            .map(|t| t.id);
            if new_hover != state.hovered {
                state.hovered = new_hover;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let lx = x_px / state.dpi_scale.max(0.5);
            let ly = y_px / state.dpi_scale.max(0.5);
            state.handle_mouse_down(lx, ly);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            state.finish_slider_drag();
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            state.finish_slider_drag();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                state.finish_slider_drag();
                state.stop_mic_test_if_active();
                let _ = KillTimer(hwnd, SETTINGS_TIMER_ID);
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                state.dpi_scale = (new_dpi as f32 / 96.0).clamp(0.5, 4.0);
                let suggested = lparam.0 as *const RECT;
                if !suggested.is_null() {
                    let r = *suggested;
                    let _ = SetWindowPos(
                        hwnd,
                        HWND::default(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER,
                    );
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            state.finish_slider_drag();
            state.stop_mic_test_if_active();
            let _ = KillTimer(hwnd, SETTINGS_TIMER_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            state.finish_slider_drag();
            state.stop_mic_test_if_active();
            let _ = KillTimer(hwnd, SETTINGS_TIMER_ID);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_controls_are_within_bounds_and_non_overlapping_all_tabs() {
        for tab in 0..SETTINGS_TAB_COUNT {
            for pack_count in [0usize, 2usize, 5usize] {
                let items = build_settings_layout(tab, pack_count, 0, &sample_history(18), 0);
                assert!(
                    items.len() >= 8,
                    "tab {tab} with {pack_count} packs had too few items"
                );

                for (i, a) in items.iter().enumerate() {
                    assert!(
                        a.rect.x >= 0.0 && a.rect.y >= 0.0,
                        "negative coord on tab {tab}: {:?}",
                        a.id
                    );
                    assert!(
                        a.rect.x + a.rect.w <= SETTINGS_LOGICAL_W + 0.01,
                        "width overflow on tab {tab}: {:?} ({})",
                        a.id,
                        a.rect.x + a.rect.w
                    );
                    assert!(
                        a.rect.y + a.rect.h <= SETTINGS_LOGICAL_H + 0.01,
                        "height overflow on tab {tab}: {:?} ({})",
                        a.id,
                        a.rect.y + a.rect.h
                    );

                    for (j, b) in items.iter().enumerate() {
                        if i < j {
                            assert!(
                                !a.rect.intersects(&b.rect),
                                "overlapping controls on tab {tab} (packs={pack_count}): {:?} vs {:?}: {:?} vs {:?}",
                                a.id,
                                b.id,
                                a.rect,
                                b.rect
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn history_tab_pages_through_every_entry_once() {
        let copy_ids = |history: &[HistoryEntry], page: usize| -> Vec<u64> {
            build_settings_layout(TAB_HISTORY, 0, 0, history, page)
                .into_iter()
                .filter_map(|t| match t.id {
                    SettingsControlId::CopyHistoryItem(id) => Some(id),
                    _ => None,
                })
                .collect()
        };
        let has = |history: &[HistoryEntry], id: SettingsControlId| {
            build_settings_layout(TAB_HISTORY, 0, 0, history, 0)
                .iter()
                .any(|t| t.id == id)
        };

        let full = sample_history(18);
        let paged: Vec<u64> = (0..history_page_count(full.len()))
            .flat_map(|page| copy_ids(&full, page))
            .collect();
        assert_eq!(paged, (1..=18).rev().collect::<Vec<u64>>());
        // A stale page index falls back to the last page.
        assert_eq!(copy_ids(&sample_history(7), 2), [1]);

        assert!(has(&full, SettingsControlId::HistoryNext));
        assert!(!has(&sample_history(6), SettingsControlId::HistoryNext));
        assert!(has(&sample_history(1), SettingsControlId::ClearHistory));
        assert!(!has(&[], SettingsControlId::ClearHistory));
        assert!(copy_ids(&[], 0).is_empty());
    }

    #[test]
    fn history_preview_line_is_single_line_and_bounded() {
        assert_eq!(history_preview_line("  один\nдва\t три "), "один два три");
        assert_eq!(history_preview_line(&"ы".repeat(10_000)).chars().count(), 161);
    }

    #[test]
    fn history_age_labels() {
        let now = 1_700_000_000;
        assert_eq!(history_age_label(now, now + 5), "только что");
        assert_eq!(history_age_label(now, now - 59), "только что");
        assert_eq!(history_age_label(now, now - 60), "1 мин назад");
        assert_eq!(history_age_label(now, now - 7_200), "2 ч назад");
        assert_eq!(history_age_label(now, now - 3 * 86_400), "3 дн. назад");
    }

    #[test]
    fn render_settings_preview_all_tabs_write_valid_pngs() {
        for tab in 0..SETTINGS_TAB_COUNT {
            let out_path =
                std::env::temp_dir().join(format!("dictator-settings-tab{tab}-preview-test.png"));
            let _ = std::fs::remove_file(&out_path);
            render_settings_tab_preview(tab, &out_path, 1.25).expect("render_settings_tab_preview");
            let bytes = std::fs::read(&out_path).expect("read settings preview PNG");
            assert!(bytes.len() > 3000);
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            let _ = std::fs::remove_file(&out_path);
        }
    }
}
