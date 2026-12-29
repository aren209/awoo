use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dictator_protocol::{
    CaptureMode, GlassStrength, HudAnchor, HudAppearance, HudCommand, HudEvent, HudSink,
    InsertionMode,
};
use tiny_skia::{Pixmap, Transform};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE,
    WPARAM,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, CreateWindowExW, DefWindowProcW, DeferWindowPos, DestroyWindow,
    DispatchMessageW, EndDeferWindowPos, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetMessageW, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TranslateMessage, UpdateLayeredWindow, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    GWL_STYLE, HTCLIENT, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, MSG, SM_CXSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
    SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, ULW_ALPHA, WM_APP, WM_CAPTURECHANGED,
    WM_DESTROY, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::bubble::BubbleOverlay;
use crate::composition::{detect_system_light_theme, CompositionGlass};
use crate::flight::{split_flight_pieces, FlightOverlay, FLIGHT_MAX_WORDS};
use crate::renderer::{
    render_hud_frame_reusing, AnchorHorizontal, HudVisualState, MAX_CANVAS_H_LOGICAL,
    MAX_CANVAS_W_LOGICAL, SHADOW_MARGIN_LOGICAL,
};
use crate::settings_window::{SettingsAction, SettingsState, SettingsWindowController};
use crate::waveform::rounded_rect_path;

const WM_APP_UPDATE: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;
const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 3;
const WM_APP_RESET_POSITION: u32 = WM_APP + 4;
const WM_APP_VSYNC: u32 = WM_APP + 5;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

const ANIM_TIMER_ID: usize = 1;
const FULLSCREEN_TIMER_ID: usize = 2;
const IDLE_INTERVAL_MS: u32 = 90; // ~11 Hz during resting Idle (< 0.1% CPU)
const FULLSCREEN_POLL_MS: u32 = 500;

const DONE_CELEBRATE_DURATION: Duration = Duration::from_millis(350);
const CANCELLED_SETTLE_DURATION: Duration = Duration::from_millis(240);
const NOTICE_DURATION: Duration = Duration::from_millis(2200);

const GLASS_CLASS_NAME: PCWSTR = w!("DictatorHudGlassVisualWindow");
const HIT_CLASS_NAME: PCWSTR = w!("DictatorHudHitProxyWindow");

pub type CommandCallback = Arc<dyn Fn(HudCommand) + Send + Sync>;

struct SharedQueue {
    events: Mutex<VecDeque<HudEvent>>,
    local_appearance: Mutex<Option<HudAppearance>>,
    local_insertion: Mutex<Option<InsertionMode>>,
    local_show_live: Mutex<Option<bool>>,
}

/// Native Win32 Liquid Glass floating HUD companion that never steals foreground focus.
pub struct Win32HudSink {
    shared: Arc<SharedQueue>,
    hwnd: Arc<AtomicIsize>,
    shutdown_requested: Arc<AtomicBool>,
    gui_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Win32HudSink {
    /// Creates and starts the dedicated Win32 GUI thread for the floating Liquid Glass HUD.
    pub fn new(
        initial_position: Option<(i32, i32)>,
        show_live_text: bool,
        command_cb: Option<CommandCallback>,
    ) -> Self {
        let shared = Arc::new(SharedQueue {
            events: Mutex::new(VecDeque::new()),
            local_appearance: Mutex::new(None),
            local_insertion: Mutex::new(None),
            local_show_live: Mutex::new(None),
        });
        let hwnd_atomic = Arc::new(AtomicIsize::new(0));
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let ready = Arc::new((Mutex::new(false), Condvar::new()));

        let shared_thread = Arc::clone(&shared);
        let hwnd_thread = Arc::clone(&hwnd_atomic);
        let shutdown_thread = Arc::clone(&shutdown_requested);
        let ready_thread = Arc::clone(&ready);

        let handle = thread::Builder::new()
            .name("dictator-hud-ui".to_string())
            .spawn(move || {
                run_gui_loop(
                    initial_position,
                    show_live_text,
                    command_cb,
                    shared_thread,
                    hwnd_thread,
                    shutdown_thread,
                    ready_thread,
                );
            });

        let join_handle = match handle {
            Ok(h) => {
                let (lock, cvar) = &*ready;
                if let Ok(mut guard) = lock.lock() {
                    while !*guard {
                        guard = match cvar.wait(guard) {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                    }
                }
                Some(h)
            }
            Err(err) => {
                log::error!("Failed to spawn dictator-hud UI thread: {err}");
                None
            }
        };

        Self {
            shared,
            hwnd: hwnd_atomic,
            shutdown_requested,
            gui_thread: Mutex::new(join_handle),
        }
    }

    /// Opens (or brings to front) the single-instance native Appearance Customizer window.
    pub fn open_settings(&self) {
        if self.shutdown_requested.load(Ordering::Acquire) {
            return;
        }
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Gracefully closes the HUD windows and joins the Win32 GUI thread.
    pub fn shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::SeqCst);
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_SHUTDOWN, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = self.gui_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for Win32HudSink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl HudSink for Win32HudSink {
    fn send(&self, event: HudEvent) {
        if self.shutdown_requested.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut q) = self.shared.events.lock() {
            // Coalesce consecutive Listening or MicTestLevel updates to keep UI responsive.
            if matches!(event, HudEvent::Listening { .. })
                && matches!(q.back(), Some(HudEvent::Listening { .. }))
            {
                q.pop_back();
            } else if matches!(event, HudEvent::MicTestLevel { .. }) {
                q.retain(|e| !matches!(e, HudEvent::MicTestLevel { .. }));
            }
            q.push_back(event);
        }
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_UPDATE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub(crate) struct DibCache {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    pub(crate) bits: *mut u8,
}

impl DibCache {
    pub(crate) fn ensure_size(&mut self, w: u32, h: u32) -> Result<(), &'static str> {
        if self.width == w && self.height == h && !self.bits.is_null() {
            return Ok(());
        }
        self.release();

        unsafe {
            let screen_dc = GetDC(HWND::default());
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                if !screen_dc.is_invalid() {
                    ReleaseDC(HWND::default(), screen_dc);
                }
                return Err("CreateCompatibleDC failed");
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                screen_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                None,
                0,
            )
            .map_err(|_| {
                let _ = DeleteDC(mem_dc);
                if !screen_dc.is_invalid() {
                    ReleaseDC(HWND::default(), screen_dc);
                }
                "CreateDIBSection failed"
            })?;

            if !screen_dc.is_invalid() {
                ReleaseDC(HWND::default(), screen_dc);
            }

            let old_obj = SelectObject(mem_dc, bitmap);
            self.width = w;
            self.height = h;
            self.mem_dc = mem_dc;
            self.bitmap = bitmap;
            self.old_obj = old_obj;
            self.bits = bits_ptr as *mut u8;
            Ok(())
        }
    }

    fn release(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    SelectObject(self.mem_dc, self.old_obj);
                }
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap);
            }
        }
        self.width = 0;
        self.height = 0;
        self.mem_dc = HDC::default();
        self.bitmap = HBITMAP::default();
        self.old_obj = HGDIOBJ::default();
        self.bits = std::ptr::null_mut();
    }
}

impl Default for DibCache {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            mem_dc: HDC::default(),
            bitmap: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
        }
    }
}

impl Drop for DibCache {
    fn drop(&mut self) {
        self.release();
    }
}

pub(crate) fn swizzle_rgba_to_bgra(pixmap: &Pixmap, dst_ptr: *mut u8) {
    let src = pixmap.data();
    let len = src.len();
    unsafe {
        let dst = std::slice::from_raw_parts_mut(dst_ptr, len);
        for (s, d) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            d[0] = s[2]; // B
            d[1] = s[1]; // G
            d[2] = s[0]; // R
            d[3] = s[3]; // A
        }
    }
}

enum RenderBackend {
    Composition(CompositionGlass),
    LayeredFallback(DibCache),
}

struct PacerState {
    active: bool,
    shutdown: bool,
}

struct VsyncShared {
    state: Mutex<PacerState>,
    cv: Condvar,
    pending: AtomicBool,
}

/// DWM VSync-locked frame pacer posting `WM_APP_VSYNC` at native display refresh (60–120 Hz)
/// while sleeping with 0% CPU whenever the HUD and overlays are idle.
struct VsyncPacer {
    shared: Arc<VsyncShared>,
    thread: Option<JoinHandle<()>>,
}

impl VsyncPacer {
    fn start(hwnd: HWND) -> Self {
        let raw_hwnd = hwnd.0 as isize;
        let shared = Arc::new(VsyncShared {
            state: Mutex::new(PacerState {
                active: false,
                shutdown: false,
            }),
            cv: Condvar::new(),
            pending: AtomicBool::new(false),
        });
        let shared_bg = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("dictator-hud-vsync".to_string())
            .spawn(move || {
                let mut last_post = Instant::now() - Duration::from_millis(16);
                loop {
                    {
                        let mut guard = shared_bg.state.lock().unwrap_or_else(|e| e.into_inner());
                        while !guard.active && !guard.shutdown {
                            guard = shared_bg.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.shutdown {
                            break;
                        }
                    }

                    let t0 = Instant::now();
                    let dwm_res = unsafe { DwmFlush() };
                    let elapsed = t0.elapsed();
                    if dwm_res.is_err() || elapsed < Duration::from_millis(3) {
                        let rem = Duration::from_millis(8).saturating_sub(elapsed);
                        if !rem.is_zero() {
                            thread::sleep(rem);
                        }
                    }

                    if shared_bg
                        .state
                        .lock()
                        .map(|g| g.shutdown || !g.active)
                        .unwrap_or(true)
                    {
                        continue;
                    }

                    // Cap 240/360 Hz monitors cleanly to <= ~125 Hz while running 60–120 Hz natively.
                    if last_post.elapsed() < Duration::from_millis(6) {
                        continue;
                    }
                    last_post = Instant::now();

                    if !shared_bg.pending.swap(true, Ordering::AcqRel) && raw_hwnd != 0 {
                        let target = HWND(raw_hwnd as *mut c_void);
                        if unsafe { PostMessageW(target, WM_APP_VSYNC, WPARAM(0), LPARAM(0)) }
                            .is_err()
                        {
                            shared_bg.pending.store(false, Ordering::Release);
                        }
                    }
                }
            })
            .ok();
        Self { shared, thread }
    }

    fn set_active(&self, active: bool) {
        if let Ok(mut guard) = self.shared.state.lock() {
            if guard.active != active {
                guard.active = active;
                if !active {
                    self.shared.pending.store(false, Ordering::Release);
                }
                self.shared.cv.notify_all();
            }
        }
    }

    fn clear_pending(&self) {
        self.shared.pending.store(false, Ordering::Release);
    }

    fn stop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.shutdown = true;
            guard.active = false;
            self.shared.cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for VsyncPacer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct WindowState {
    hinstance: HINSTANCE,
    glass_hwnd: HWND,
    hit_hwnd: HWND,
    shared: Arc<SharedQueue>,
    command_cb: Option<CommandCallback>,
    visual: HudVisualState,
    settings_state: SettingsState,
    backend: RenderBackend,
    hud_pixmap: Option<Pixmap>,
    hit_dib: DibCache,
    last_hit_rect: Option<(u32, u32, i32, i32, i32, i32)>,
    bubble_overlay: BubbleOverlay,
    flight_overlay: FlightOverlay,
    settings_ctrl: SettingsWindowController,
    vsync_pacer: VsyncPacer,
    high_fps_running: bool,
    last_tick: Instant,
    return_to_idle_at: Option<Instant>,
    visible: bool,
    fullscreen_hidden: bool,
    fullscreen_timer_active: bool,
    timer_interval_ms: u32,
    custom_position: Option<(i32, i32)>,
    canvas_pos: (i32, i32),
    dpi_scale: f32,
    dragging: bool,
    drag_moved: bool,
    drag_start_cursor: POINT,
    drag_start_win: (i32, i32),
    tracking_leave: bool,
}

impl WindowState {
    fn canvas_px_size(&self) -> (u32, u32) {
        let w = (MAX_CANVAS_W_LOGICAL * self.dpi_scale).round().max(1.0) as u32;
        let h = (MAX_CANVAS_H_LOGICAL * self.dpi_scale).round().max(1.0) as u32;
        (w, h)
    }

    fn drain_events(&mut self) {
        let local_app = self
            .shared
            .local_appearance
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(app) = local_app {
            if let RenderBackend::Composition(comp) = &mut self.backend {
                comp.set_glass_strength(app.glass_strength);
            }
            let prev_anchor = self.visual.appearance.default_anchor;
            self.settings_state.appearance = app.clone();
            self.visual.set_appearance(app);
            if self.visual.appearance.default_anchor != prev_anchor
                && self.custom_position.is_none()
            {
                self.reposition_to_anchor();
            }
        }
        let local_ins = self
            .shared
            .local_insertion
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(mode) = local_ins {
            self.settings_state.insertion_mode = mode;
            self.visual.insertion_mode = mode;
        }
        let local_show = self
            .shared
            .local_show_live
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(show) = local_show {
            self.settings_state.show_live_text = show;
            self.visual.show_live_text = show;
        }

        let drained: Vec<HudEvent> = if let Ok(mut q) = self.shared.events.lock() {
            q.drain(..).collect()
        } else {
            return;
        };

        for event in drained {
            match &event {
                HudEvent::Hidden | HudEvent::Idle | HudEvent::Listening { .. } | HudEvent::Processing { .. } => {
                    self.return_to_idle_at = None;
                }
                HudEvent::Done { .. } => {
                    self.return_to_idle_at = Some(Instant::now() + DONE_CELEBRATE_DURATION);
                }
                HudEvent::Cancelled => {
                    self.return_to_idle_at = Some(Instant::now() + CANCELLED_SETTLE_DURATION);
                }
                HudEvent::CopiedFallback { .. } | HudEvent::Error { .. } => {
                    self.return_to_idle_at = Some(Instant::now() + NOTICE_DURATION);
                }
                HudEvent::MicTestLevel { active, level, db } => {
                    self.settings_ctrl.update_mic_level(*active, *level, *db);
                    continue;
                }
                HudEvent::HistoryUpdate { entries } => {
                    self.settings_state.history = entries.clone();
                    self.settings_ctrl.sync_state(&self.settings_state);
                    continue;
                }
                HudEvent::TextFlight {
                    text,
                    target_x,
                    target_y,
                    caret_height,
                    dbfs,
                    duration_s,
                    target_bounds,
                    caret_exact,
                } => {
                    if self.visual.appearance.flight_animation {
                        let count = split_flight_pieces(text)
                            .into_iter()
                            .filter(|p| !p.trim().is_empty())
                            .count()
                            .min(FLIGHT_MAX_WORDS);
                        let origins = self.bubble_overlay.take_flight_origins(count);
                        let fallback_origin =
                            if let Some((bx, by)) = self.bubble_overlay.center_screen_pos() {
                                (bx, by)
                            } else {
                                let (mcx, mcy) = self.visual.mascot_center_logical();
                                (
                                    self.canvas_pos.0 as f32 + mcx * self.dpi_scale,
                                    self.canvas_pos.1 as f32 + mcy * self.dpi_scale,
                                )
                            };
                        self.flight_overlay.launch_words(
                            text,
                            &origins,
                            fallback_origin,
                            *target_x,
                            *target_y,
                            *caret_height,
                            *dbfs,
                            *duration_s,
                            *target_bounds,
                            caret_exact.unwrap_or(true),
                            self.visual.appearance.accent_color,
                            self.visual.is_light_glass(),
                            self.dpi_scale,
                        );
                    }
                    continue;
                }
                HudEvent::ConfigUpdate {
                    appearance,
                    insertion_mode,
                    lang_mode,
                    hotkey,
                    strip_trailing_ellipsis,
                    strip_trailing_period,
                    sound_enabled,
                    sound_preset,
                    sound_volume,
                    autostart,
                    persist_history,
                    microphone,
                    show_live_text,
                } => {
                    if let RenderBackend::Composition(comp) = &mut self.backend {
                        comp.set_glass_strength(appearance.glass_strength);
                    }
                    self.settings_state = SettingsState {
                        appearance: appearance.clone(),
                        insertion_mode: *insertion_mode,
                        lang_mode: *lang_mode,
                        hotkey: *hotkey,
                        strip_trailing_ellipsis: *strip_trailing_ellipsis,
                        strip_trailing_period: *strip_trailing_period,
                        sound_enabled: *sound_enabled,
                        sound_preset: *sound_preset,
                        sound_volume: *sound_volume,
                        autostart: *autostart,
                        persist_history: *persist_history,
                        history: std::mem::take(&mut self.settings_state.history),
                        microphone: microphone.clone(),
                        show_live_text: *show_live_text,
                        system_is_light: self.visual.system_is_light,
                    };
                    self.settings_ctrl.sync_state(&self.settings_state);
                }
            }

            if (matches!(event, HudEvent::Listening { .. })
                && !matches!(
                    self.visual.event,
                    HudEvent::Listening { .. } | HudEvent::Processing { .. }
                ))
                || matches!(event, HudEvent::Cancelled)
            {
                self.flight_overlay.clear_landing_anchor();
            }

            let prev_anchor = self.visual.appearance.default_anchor;
            self.visual.apply_event(event);
            if self.visual.appearance.default_anchor != prev_anchor && self.custom_position.is_none()
            {
                self.reposition_to_anchor();
            }
        }
    }

    fn update_bubble_target(&mut self) {
        let show_allowed = matches!(
            self.visual.insertion_mode,
            InsertionMode::BubblePhrases | InsertionMode::ClipboardPaste
        ) || self.visual.show_live_text;
        if !show_allowed || !self.visible {
            self.bubble_overlay.set_transcript("", "", 0, false);
            return;
        }
        match &self.visual.event {
            HudEvent::Listening {
                partial,
                committed,
                volatile,
                sent_words,
                ..
            } => {
                if committed.trim().is_empty() && volatile.trim().is_empty() {
                    let trimmed = partial.trim();
                    if trimmed.is_empty() {
                        self.bubble_overlay.set_transcript("", "", 0, false);
                    } else {
                        self.bubble_overlay.set_transcript("", trimmed, 0, true);
                    }
                } else {
                    self.bubble_overlay
                        .set_transcript(committed, volatile, *sent_words, true);
                }
            }
            HudEvent::Processing {
                partial,
                committed,
                volatile,
                sent_words,
            } => {
                if committed.trim().is_empty() && volatile.trim().is_empty() {
                    let trimmed = partial.trim();
                    if trimmed.is_empty() {
                        self.bubble_overlay.set_transcript("", "", 0, false);
                    } else {
                        self.bubble_overlay
                            .set_transcript(trimmed, "", *sent_words, true);
                    }
                } else {
                    self.bubble_overlay
                        .set_transcript(committed, volatile, *sent_words, true);
                }
            }
            _ => {
                self.bubble_overlay.set_transcript("", "", 0, false);
            }
        }
    }

    fn present_bubble(&mut self, dt: f32) {
        let (lx, ly, lw, lh) = self.visual.current_pill_rect_logical();
        let (mcx, _mcy) = self.visual.mascot_center_logical();
        let pill_screen = (
            self.canvas_pos.0 as f32 + lx * self.dpi_scale,
            self.canvas_pos.1 as f32 + ly * self.dpi_scale,
            lw * self.dpi_scale,
            lh * self.dpi_scale,
        );
        let mascot_screen_x = self.canvas_pos.0 as f32 + mcx * self.dpi_scale;
        let work_area = monitor_rect_for_hwnd(self.glass_hwnd);
        self.bubble_overlay.step_and_present(
            dt,
            pill_screen,
            mascot_screen_x,
            self.visual.anchor_h,
            work_area,
            &self.visual.appearance,
            self.visual.is_light_glass(),
            self.dpi_scale,
        );
    }

    fn on_events_updated(&mut self) {
        let was_visible = self.visible;
        let was_high_fps = self.high_fps_running;
        let prev_appearance = self.visual.appearance.clone();

        self.drain_events();
        if !self.visual.appearance.hide_in_fullscreen || !matches!(self.visual.event, HudEvent::Idle)
        {
            self.fullscreen_hidden = false;
        }
        self.update_anchor_horizontal();
        self.update_bubble_target();
        self.sync_timer_pacing();

        if was_high_fps
            && self.high_fps_running
            && was_visible
            && self.visual.appearance == prev_appearance
        {
            // VSync loop is already stepping at 60-120 FPS; avoid resetting `last_tick`
            // or stalling the GUI thread with redundant synchronous renders on 62.5 Hz bursts.
            return;
        }

        self.last_tick = Instant::now();
        self.render_and_present();
        self.present_bubble(0.0);
        self.sync_timer_pacing();
    }

    fn on_vsync_tick(&mut self) {
        let now = Instant::now();
        if let Some(deadline) = self.return_to_idle_at {
            if now >= deadline {
                self.return_to_idle_at = None;
                let next = if self.visual.appearance.always_visible_idle {
                    HudEvent::Idle
                } else {
                    HudEvent::Hidden
                };
                self.visual.apply_event(next);
            }
        }

        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(1.0 / 240.0, 1.0 / 20.0);
        self.last_tick = now;

        if self.visible || self.visual.is_visible() {
            self.visual.step(dt);
            self.render_and_present();
            self.update_bubble_target();
            self.present_bubble(dt);
        }
        if self.flight_overlay.has_active_flights() {
            self.flight_overlay.tick_and_present(now);
        }
        self.sync_timer_pacing();
        self.vsync_pacer.clear_pending();
    }

    fn on_timer_tick(&mut self) {
        if self.high_fps_running {
            return;
        }
        let now = Instant::now();
        if let Some(deadline) = self.return_to_idle_at {
            if now >= deadline {
                self.return_to_idle_at = None;
                let next = if self.visual.appearance.always_visible_idle {
                    HudEvent::Idle
                } else {
                    HudEvent::Hidden
                };
                self.visual.apply_event(next);
            }
        }

        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.0, 0.25);
        self.last_tick = now;

        self.visual.step(dt);
        self.render_and_present();
        self.update_bubble_target();
        self.present_bubble(dt);
        self.sync_timer_pacing();
    }

    fn sync_timer_pacing(&mut self) {
        let should_poll_fs = self.visual.is_visible()
            && self.visual.appearance.hide_in_fullscreen
            && matches!(self.visual.event, HudEvent::Idle);
        if should_poll_fs && !self.fullscreen_timer_active {
            unsafe {
                let _ = SetTimer(self.glass_hwnd, FULLSCREEN_TIMER_ID, FULLSCREEN_POLL_MS, None);
            }
            self.fullscreen_timer_active = true;
        } else if !should_poll_fs && self.fullscreen_timer_active {
            unsafe {
                let _ = KillTimer(self.glass_hwnd, FULLSCREEN_TIMER_ID);
            }
            self.fullscreen_timer_active = false;
        }

        let want_high_fps = (self.visual.is_visible()
            && (self.visual.needs_high_fps() || self.bubble_overlay.is_animating()))
            || self.flight_overlay.has_active_flights();

        if want_high_fps {
            if self.timer_interval_ms != 0 {
                unsafe {
                    let _ = KillTimer(self.glass_hwnd, ANIM_TIMER_ID);
                }
                self.timer_interval_ms = 0;
            }
            if !self.high_fps_running {
                self.last_tick = Instant::now();
                self.high_fps_running = true;
            }
            self.vsync_pacer.set_active(true);
            return;
        }

        self.vsync_pacer.set_active(false);
        self.high_fps_running = false;

        if !self.visible {
            if self.timer_interval_ms != 0 {
                unsafe {
                    let _ = KillTimer(self.glass_hwnd, ANIM_TIMER_ID);
                }
                self.timer_interval_ms = 0;
            }
            return;
        }

        if self.timer_interval_ms != IDLE_INTERVAL_MS {
            unsafe {
                let _ = SetTimer(self.glass_hwnd, ANIM_TIMER_ID, IDLE_INTERVAL_MS, None);
            }
            self.timer_interval_ms = IDLE_INTERVAL_MS;
        }
    }

    fn on_fullscreen_poll_tick(&mut self) {
        let should_hide = self.visual.appearance.hide_in_fullscreen
            && matches!(self.visual.event, HudEvent::Idle)
            && is_fullscreen_covering_hud(self.glass_hwnd, self.hit_hwnd);
        if should_hide != self.fullscreen_hidden {
            self.fullscreen_hidden = should_hide;
            self.render_and_present();
            self.sync_timer_pacing();
        }
    }

    fn update_anchor_horizontal(&mut self) {
        if self.custom_position.is_none() {
            self.visual.anchor_h = match self.visual.appearance.default_anchor {
                HudAnchor::TopLeft | HudAnchor::BottomLeft => AnchorHorizontal::Left,
                HudAnchor::BottomCenter => AnchorHorizontal::Center,
                HudAnchor::TopRight | HudAnchor::BottomRight => AnchorHorizontal::Right,
            };
            return;
        }

        let (cw, _) = self.canvas_px_size();
        let canvas_center_x = self.canvas_pos.0 + (cw as i32) / 2;
        let mon = monitor_rect_for_hwnd(self.glass_hwnd);
        let mon_w = (mon.right - mon.left).max(1);
        let rel = (canvas_center_x - mon.left) as f32 / mon_w as f32;
        self.visual.anchor_h = if rel < 0.40 {
            AnchorHorizontal::Left
        } else if rel > 0.60 {
            AnchorHorizontal::Right
        } else {
            AnchorHorizontal::Center
        };
    }

    fn reposition_to_anchor(&mut self) {
        let (cw, ch) = self.canvas_px_size();
        let (nx, ny) = compute_canvas_position(
            self.custom_position,
            self.visual.appearance.default_anchor,
            cw as i32,
            ch as i32,
            self.dpi_scale,
        );
        self.canvas_pos = (nx, ny);
        self.update_anchor_horizontal();
        self.move_both_windows(nx, ny);
    }

    fn move_both_windows(&self, x: i32, y: i32) {
        unsafe {
            if let Ok(hdwp) = BeginDeferWindowPos(2) {
                let mut dwp = hdwp;
                if let Ok(next) = DeferWindowPos(
                    dwp,
                    self.glass_hwnd,
                    HWND::default(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                ) {
                    dwp = next;
                }
                if let Ok(next) = DeferWindowPos(
                    dwp,
                    self.hit_hwnd,
                    HWND::default(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                ) {
                    dwp = next;
                }
                let _ = EndDeferWindowPos(dwp);
            } else {
                let _ = SetWindowPos(
                    self.glass_hwnd,
                    HWND::default(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                );
                let _ = SetWindowPos(
                    self.hit_hwnd,
                    HWND::default(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                );
            }
        }
    }

    fn show_both_windows(&mut self) {
        if self.visible {
            return;
        }
        let (cw, ch) = self.canvas_px_size();
        let (nx, ny) = self.canvas_pos;
        unsafe {
            let _ = ShowWindow(self.glass_hwnd, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(self.hit_hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                self.glass_hwnd,
                HWND_TOPMOST,
                nx,
                ny,
                cw as i32,
                ch as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            // Z-order HitProxyHwnd strictly ABOVE GlassVisualHwnd
            let _ = SetWindowPos(
                self.hit_hwnd,
                HWND_TOPMOST,
                nx,
                ny,
                cw as i32,
                ch as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.visible = true;
        self.last_hit_rect = None;
    }

    fn hide_both_windows(&mut self) {
        self.bubble_overlay.set_transcript("", "", 0, false);
        self.bubble_overlay.hide();
        if !self.visible {
            return;
        }
        unsafe {
            let _ = KillTimer(self.glass_hwnd, ANIM_TIMER_ID);
            let _ = ShowWindow(self.hit_hwnd, SW_HIDE);
            let _ = ShowWindow(self.glass_hwnd, SW_HIDE);
        }
        self.timer_interval_ms = 0;
        self.visible = false;
        self.last_hit_rect = None;
    }

    fn render_and_present(&mut self) {
        if !self.visual.is_visible() {
            self.fullscreen_hidden = false;
            self.hide_both_windows();
            return;
        }

        if self.fullscreen_hidden
            && self.visual.appearance.hide_in_fullscreen
            && matches!(self.visual.event, HudEvent::Idle)
        {
            self.hide_both_windows();
            return;
        }
        self.fullscreen_hidden = false;

        self.show_both_windows();

        let backdrop_active = matches!(self.backend, RenderBackend::Composition(_));
        let Some(meta) = render_hud_frame_reusing(
            &mut self.hud_pixmap,
            &self.visual,
            self.dpi_scale,
            backdrop_active,
        ) else {
            return;
        };
        let Some(pixmap) = self.hud_pixmap.as_ref() else {
            return;
        };

        let w = pixmap.width();
        let h = pixmap.height();

        match &mut self.backend {
            RenderBackend::Composition(comp) => {
                let (px, py, pw, ph) = meta.pill_px;
                if let Err(err) = comp.present(pixmap, px, py, pw, ph, meta.show_backdrop) {
                    log::warn!("Composition present error: {err}; switching to Layered fallback");
                    let _ = err;
                }
            }
            RenderBackend::LayeredFallback(dib) => {
                if dib.ensure_size(w, h).is_ok() {
                    swizzle_rgba_to_bgra(pixmap, dib.bits);
                    let pt_dst = POINT {
                        x: self.canvas_pos.0,
                        y: self.canvas_pos.1,
                    };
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
                            self.glass_hwnd,
                            HDC::default(),
                            Some(&pt_dst),
                            Some(&size),
                            dib.mem_dc,
                            Some(&pt_src),
                            COLORREF(0),
                            Some(&blend),
                            ULW_ALPHA,
                        );
                    }
                }
            }
        }

        // Update HitProxyHwnd strictly when settled pill rect changes (zero per-frame overhead during springs!)
        if self.visual.pill_w.is_settled(0.5, 1.0) || self.last_hit_rect.is_none() {
            let (lx, ly, lw, lh) = meta.pill_logical;
            let key = (
                w,
                h,
                lx.round() as i32,
                ly.round() as i32,
                lw.round() as i32,
                lh.round() as i32,
            );
            if self.last_hit_rect != Some(key) {
                self.update_hit_proxy_mask(w, h, lx, ly, lw, lh);
                self.last_hit_rect = Some(key);
            }
        }
    }

    fn update_hit_proxy_mask(&mut self, w: u32, h: u32, lx: f32, ly: f32, lw: f32, lh: f32) {
        let Some(mut mask) = Pixmap::new(w, h) else {
            return;
        };
        if let Some(pill) = rounded_rect_path(lx, ly, lw, lh, lh * 0.5) {
            let mut paint = tiny_skia::Paint {
                anti_alias: false,
                ..Default::default()
            };
            paint.set_color_rgba8(0, 0, 0, 1);
            mask.fill_path(
                &pill,
                &paint,
                tiny_skia::FillRule::Winding,
                Transform::from_scale(self.dpi_scale, self.dpi_scale),
                None,
            );
        }

        if self.hit_dib.ensure_size(w, h).is_err() {
            return;
        }
        swizzle_rgba_to_bgra(&mask, self.hit_dib.bits);

        let pt_dst = POINT {
            x: self.canvas_pos.0,
            y: self.canvas_pos.1,
        };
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
                self.hit_hwnd,
                HDC::default(),
                Some(&pt_dst),
                Some(&size),
                self.hit_dib.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn open_settings_window(&mut self) {
        let glass_hwnd = self.glass_hwnd;
        let cmd_cb = self.command_cb.clone();
        let queue_ref = Arc::clone(&self.shared);
        self.settings_state.appearance = self.visual.appearance.clone();
        self.settings_state.insertion_mode = self.visual.insertion_mode;
        self.settings_state.system_is_light = self.visual.system_is_light;
        let settings_state = self.settings_state.clone();

        self.settings_ctrl.open_or_focus(
            self.hinstance,
            settings_state,
            Box::new(move |action| {
                match action {
                    SettingsAction::AppearanceChanged(app) => {
                        if let Ok(mut g) = queue_ref.local_appearance.lock() {
                            *g = Some(app.clone());
                        }
                        unsafe {
                            let _ = PostMessageW(glass_hwnd, WM_APP_UPDATE, WPARAM(0), LPARAM(0));
                        }
                        if let Some(cb) = &cmd_cb {
                            cb(HudCommand::UpdateAppearance(app));
                        }
                    }
                    SettingsAction::InsertionModeChanged(mode) => {
                        if let Ok(mut g) = queue_ref.local_insertion.lock() {
                            *g = Some(mode);
                        }
                        unsafe {
                            let _ = PostMessageW(glass_hwnd, WM_APP_UPDATE, WPARAM(0), LPARAM(0));
                        }
                        if let Some(cb) = &cmd_cb {
                            cb(HudCommand::SetInsertionMode(mode));
                        }
                    }
                    SettingsAction::Command(cmd) => {
                        if let HudCommand::SetShowLiveText(show) = cmd {
                            if let Ok(mut g) = queue_ref.local_show_live.lock() {
                                *g = Some(show);
                            }
                            unsafe {
                                let _ = PostMessageW(glass_hwnd, WM_APP_UPDATE, WPARAM(0), LPARAM(0));
                            }
                        }
                        if matches!(cmd, HudCommand::ResetPosition) {
                            unsafe {
                                let _ = PostMessageW(
                                    glass_hwnd,
                                    WM_APP_RESET_POSITION,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                        if let Some(cb) = &cmd_cb {
                            cb(cmd);
                        }
                    }
                }
            }),
        );
    }
}

fn is_fullscreen_covering_hud(glass_hwnd: HWND, hit_hwnd: HWND) -> bool {
    unsafe {
        // Stage 1: Windows User Notification State (D3D fullscreen games / presentation mode)
        let quns = SHQueryUserNotificationState();
        if let Ok(state) = quns {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
                return true;
            }
        }

        // Stage 2: Borderless fullscreen window covering the same monitor as the HUD
        let fg = GetForegroundWindow();
        if fg.is_invalid()
            || fg == glass_hwnd
            || fg == hit_hwnd
            || !IsWindowVisible(fg).as_bool()
            || IsIconic(fg).as_bool()
        {
            return false;
        }

        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        if fg_pid == std::process::id() {
            return false;
        }

        let mut cls_buf = [0u16; 64];
        let len = GetClassNameW(fg, &mut cls_buf);
        if len > 0 {
            let cls = String::from_utf16_lossy(&cls_buf[..len as usize]);
            if matches!(
                cls.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
        }

        let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let hud_mon = MonitorFromWindow(glass_hwnd, MONITOR_DEFAULTTONEAREST);
        if fg_mon != hud_mon {
            return false;
        }

        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hud_mon, &mut mi).as_bool() {
            return false;
        }

        let mut wr = RECT::default();
        if GetWindowRect(fg, &mut wr).is_err() {
            return false;
        }
        let covers_monitor = wr.left <= mi.rcMonitor.left
            && wr.top <= mi.rcMonitor.top
            && wr.right >= mi.rcMonitor.right
            && wr.bottom >= mi.rcMonitor.bottom;
        if !covers_monitor {
            return false;
        }

        let style = GetWindowLongW(fg, GWL_STYLE);
        let borderless = (style & WS_CAPTION.0 as i32) == 0;
        let is_quns_busy = matches!(quns, Ok(s) if s == QUNS_BUSY);
        borderless || is_quns_busy
    }
}

fn compute_canvas_position(
    custom_position: Option<(i32, i32)>,
    anchor: HudAnchor,
    canvas_w: i32,
    canvas_h: i32,
    dpi_scale: f32,
) -> (i32, i32) {
    if let Some((cx, cy)) = custom_position {
        return clamp_to_virtual_screen(cx, cy, canvas_w, canvas_h);
    }

    let work = primary_work_area();
    let edge_gap = (18.0 * dpi_scale).round() as i32;
    let shadow_px = (SHADOW_MARGIN_LOGICAL * dpi_scale).round() as i32;

    let x = match anchor {
        HudAnchor::TopLeft | HudAnchor::BottomLeft => work.left + edge_gap - shadow_px,
        HudAnchor::TopRight | HudAnchor::BottomRight => {
            work.right - edge_gap - (canvas_w - shadow_px)
        }
        HudAnchor::BottomCenter => work.left + (work.right - work.left - canvas_w) / 2,
    };

    let y = match anchor {
        HudAnchor::TopLeft | HudAnchor::TopRight => work.top + edge_gap - shadow_px,
        HudAnchor::BottomLeft | HudAnchor::BottomRight | HudAnchor::BottomCenter => {
            work.bottom - edge_gap - (canvas_h - shadow_px)
        }
    };

    clamp_to_virtual_screen(x, y, canvas_w, canvas_h)
}

fn monitor_rect_for_hwnd(hwnd: HWND) -> RECT {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return info.rcWork;
        }
    }
    primary_work_area()
}

fn primary_work_area() -> RECT {
    let mut rect = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rect as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() && rect.right > rect.left && rect.bottom > rect.top {
        rect
    } else {
        unsafe {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }
}

fn clamp_to_virtual_screen(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return (x, y);
        }
        let max_x = (vx + vw - w).max(vx);
        let max_y = (vy + vh - h).max(vy);
        (x.clamp(vx, max_x), y.clamp(vy, max_y))
    }
}

fn query_window_dpi_scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        (dpi as f32 / 96.0).clamp(0.5, 4.0)
    }
}

fn ensure_classes_registered() -> Result<(), String> {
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

        let glass_wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(glass_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: GLASS_CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&glass_wc) == 0 {
            let err = windows::core::Error::from_win32();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.into() {
                reg_err = Some(format!("RegisterClassExW(glass) failed: {err}"));
                return;
            }
        }

        let hit_wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hit_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: HIT_CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&hit_wc) == 0 {
            let err = windows::core::Error::from_win32();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.into() {
                reg_err = Some(format!("RegisterClassExW(hit) failed: {err}"));
            }
        }
    });

    if let Some(e) = reg_err {
        Err(e)
    } else {
        Ok(())
    }
}

fn run_gui_loop(
    initial_position: Option<(i32, i32)>,
    show_live_text: bool,
    command_cb: Option<CommandCallback>,
    shared: Arc<SharedQueue>,
    hwnd_atomic: Arc<AtomicIsize>,
    shutdown_requested: Arc<AtomicBool>,
    ready: Arc<(Mutex<bool>, Condvar)>,
) {
    let signal_ready = || {
        let (lock, cvar) = &*ready;
        if let Ok(mut g) = lock.lock() {
            *g = true;
            cvar.notify_all();
        }
    };

    if let Err(err) = ensure_classes_registered() {
        log::error!("{err}");
        signal_ready();
        return;
    }

    let hinstance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h.into(),
        Err(e) => {
            log::error!("GetModuleHandleW failed: {e}");
            signal_ready();
            return;
        }
    };

    let init_w = MAX_CANVAS_W_LOGICAL as i32;
    let init_h = MAX_CANVAS_H_LOGICAL as i32;

    // Try Composition-backed GlassVisualHwnd first (WS_EX_NOREDIRECTIONBITMAP)
    let glass_hwnd_comp = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE,
            GLASS_CLASS_NAME,
            w!("awoo Glass HUD"),
            WS_POPUP,
            0,
            0,
            init_w,
            init_h,
            HWND::default(),
            None,
            hinstance,
            None,
        )
    };

    let mut glass_hwnd = match glass_hwnd_comp {
        Ok(h) if !h.is_invalid() => h,
        _ => {
            log::error!("CreateWindowExW(glass) failed");
            signal_ready();
            return;
        }
    };

    let dpi_scale = query_window_dpi_scale(glass_hwnd);
    let canvas_w = (MAX_CANVAS_W_LOGICAL * dpi_scale).round().max(1.0) as u32;
    let canvas_h = (MAX_CANVAS_H_LOGICAL * dpi_scale).round().max(1.0) as u32;

    let backend = match CompositionGlass::new(glass_hwnd, canvas_w, canvas_h, GlassStrength::Balanced) {
        Ok(comp) => {
            log::info!("HUD renderer initialized: Liquid Glass (Windows.UI.Composition HostBackdropBrush)");
            RenderBackend::Composition(comp)
        }
        Err(err) => {
            log::info!(
                "HUD renderer initialized: Layered fallback (Windows.UI.Composition unavailable: {err})"
            );
            unsafe {
                let _ = DestroyWindow(glass_hwnd);
            }
            let fallback_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    GLASS_CLASS_NAME,
                    w!("awoo Glass HUD"),
                    WS_POPUP,
                    0,
                    0,
                    canvas_w as i32,
                    canvas_h as i32,
                    HWND::default(),
                    None,
                    hinstance,
                    None,
                )
            };
            match fallback_hwnd {
                Ok(h) if !h.is_invalid() => glass_hwnd = h,
                _ => {
                    log::error!("CreateWindowExW(layered fallback) failed");
                    signal_ready();
                    return;
                }
            }
            RenderBackend::LayeredFallback(DibCache::default())
        }
    };

    let hit_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            HIT_CLASS_NAME,
            w!("awoo Hit Proxy"),
            WS_POPUP,
            0,
            0,
            canvas_w as i32,
            canvas_h as i32,
            HWND::default(),
            None,
            hinstance,
            None,
        )
    };

    let hit_hwnd = match hit_hwnd {
        Ok(h) if !h.is_invalid() => h,
        _ => {
            log::error!("CreateWindowExW(hit_proxy) failed");
            unsafe {
                let _ = DestroyWindow(glass_hwnd);
            }
            signal_ready();
            return;
        }
    };

    let mut visual = HudVisualState::new(show_live_text);
    visual.system_is_light = detect_system_light_theme();
    let settings_state = SettingsState {
        appearance: visual.appearance.clone(),
        insertion_mode: visual.insertion_mode,
        show_live_text,
        system_is_light: visual.system_is_light,
        ..SettingsState::default()
    };
    let canvas_pos = compute_canvas_position(
        initial_position,
        visual.appearance.default_anchor,
        canvas_w as i32,
        canvas_h as i32,
        dpi_scale,
    );

    let mut state = Box::new(WindowState {
        hinstance,
        glass_hwnd,
        hit_hwnd,
        shared,
        command_cb,
        visual,
        settings_state,
        backend,
        hud_pixmap: None,
        hit_dib: DibCache::default(),
        last_hit_rect: None,
        bubble_overlay: BubbleOverlay::new(hinstance),
        flight_overlay: FlightOverlay::new(hinstance),
        settings_ctrl: SettingsWindowController::default(),
        vsync_pacer: VsyncPacer::start(glass_hwnd),
        high_fps_running: false,
        last_tick: Instant::now(),
        return_to_idle_at: None,
        visible: false,
        fullscreen_hidden: false,
        fullscreen_timer_active: false,
        timer_interval_ms: 0,
        custom_position: initial_position,
        canvas_pos,
        dpi_scale,
        dragging: false,
        drag_moved: false,
        drag_start_cursor: POINT::default(),
        drag_start_win: canvas_pos,
        tracking_leave: false,
    });

    let state_ptr = &mut *state as *mut WindowState as isize;
    unsafe {
        SetWindowLongPtrW(glass_hwnd, GWLP_USERDATA, state_ptr);
        SetWindowLongPtrW(hit_hwnd, GWLP_USERDATA, state_ptr);
        let _ = SetWindowPos(
            glass_hwnd,
            HWND_TOPMOST,
            canvas_pos.0,
            canvas_pos.1,
            canvas_w as i32,
            canvas_h as i32,
            SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            hit_hwnd,
            HWND_TOPMOST,
            canvas_pos.0,
            canvas_pos.1,
            canvas_w as i32,
            canvas_h as i32,
            SWP_NOACTIVATE,
        );
    }

    hwnd_atomic.store(glass_hwnd.0 as isize, Ordering::Release);
    signal_ready();

    if shutdown_requested.load(Ordering::Acquire) {
        unsafe {
            let _ = DestroyWindow(hit_hwnd);
            let _ = DestroyWindow(glass_hwnd);
        }
    } else {
        state.on_events_updated();

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        state.vsync_pacer.stop();
    }

    hwnd_atomic.store(0, Ordering::Release);
    unsafe {
        SetWindowLongPtrW(hit_hwnd, GWLP_USERDATA, 0);
        SetWindowLongPtrW(glass_hwnd, GWLP_USERDATA, 0);
    }
}

unsafe extern "system" fn glass_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = lparam.0 as *const CREATESTRUCTW;
        if !cs.is_null() && !(*cs).lpCreateParams.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        as *mut WindowState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_APP_UPDATE => {
            state.on_events_updated();
            LRESULT(0)
        }
        WM_APP_OPEN_SETTINGS => {
            state.open_settings_window();
            LRESULT(0)
        }
        WM_APP_RESET_POSITION => {
            state.custom_position = None;
            state.reposition_to_anchor();
            state.last_hit_rect = None;
            state.render_and_present();
            LRESULT(0)
        }
        WM_APP_VSYNC => {
            state.on_vsync_tick();
            LRESULT(0)
        }
        WM_APP_SHUTDOWN => {
            let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            let _ = KillTimer(hwnd, FULLSCREEN_TIMER_ID);
            state.fullscreen_timer_active = false;
            state.vsync_pacer.stop();
            state.bubble_overlay.destroy();
            state.flight_overlay.destroy();
            state.settings_ctrl.destroy();
            let _ = DestroyWindow(state.hit_hwnd);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == ANIM_TIMER_ID {
                state.on_timer_tick();
            } else if wparam.0 == FULLSCREEN_TIMER_ID {
                state.on_fullscreen_poll_tick();
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            state.visual.system_is_light = detect_system_light_theme();
            state.settings_state.system_is_light = state.visual.system_is_light;
            state.settings_ctrl.sync_state(&state.settings_state);
            if state.visible {
                state.render_and_present();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                state.dpi_scale = (new_dpi as f32 / 96.0).clamp(0.5, 4.0);
                let (cw, ch) = state.canvas_px_size();
                if let RenderBackend::Composition(comp) = &mut state.backend {
                    let _ = comp.resize_canvas(cw, ch);
                }
                let _ = SetWindowPos(
                    state.glass_hwnd,
                    HWND::default(),
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
                );
                let _ = SetWindowPos(
                    state.hit_hwnd,
                    HWND::default(),
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
                );
                state.reposition_to_anchor();
                state.last_hit_rect = None;
                if state.visible {
                    state.render_and_present();
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            let _ = KillTimer(hwnd, FULLSCREEN_TIMER_ID);
            state.fullscreen_timer_active = false;
            state.visible = false;
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn hit_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        as *mut WindowState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_LBUTTONDOWN => {
            let mut cursor = POINT::default();
            let mut rect = RECT::default();
            if GetCursorPos(&mut cursor).is_ok() && GetWindowRect(hwnd, &mut rect).is_ok() {
                state.dragging = true;
                state.drag_moved = false;
                state.drag_start_cursor = cursor;
                state.drag_start_win = (rect.left, rect.top);
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tme).is_ok() {
                    state.tracking_leave = true;
                }
            }
            if !state.visual.hovered {
                state.visual.hovered = true;
                state.sync_timer_pacing();
            }

            if state.dragging {
                let mut cursor = POINT::default();
                let (cw, ch) = state.canvas_px_size();
                if GetCursorPos(&mut cursor).is_ok() {
                    let dx = cursor.x - state.drag_start_cursor.x;
                    let dy = cursor.y - state.drag_start_cursor.y;
                    if !state.drag_moved && (dx * dx + dy * dy) >= 16 {
                        state.drag_moved = true;
                    }
                    if state.drag_moved {
                        let (nx, ny) = clamp_to_virtual_screen(
                            state.drag_start_win.0 + dx,
                            state.drag_start_win.1 + dy,
                            cw as i32,
                            ch as i32,
                        );
                        state.custom_position = Some((nx, ny));
                        state.canvas_pos = (nx, ny);
                        state.update_anchor_horizontal();
                        state.move_both_windows(nx, ny);
                        if state.visible {
                            state.render_and_present();
                            state.present_bubble(0.0);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            state.tracking_leave = false;
            if state.visual.hovered {
                state.visual.hovered = false;
                state.sync_timer_pacing();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if state.dragging {
                state.dragging = false;
                let _ = ReleaseCapture();
                if state.drag_moved {
                    let mut rect = RECT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok() {
                        state.custom_position = Some((rect.left, rect.top));
                        state.canvas_pos = (rect.left, rect.top);
                        if let Some(cb) = &state.command_cb {
                            cb(HudCommand::SetPosition {
                                x: rect.left,
                                y: rect.top,
                            });
                        }
                    }
                } else if matches!(
                    state.visual.event,
                    HudEvent::Listening {
                        mode: CaptureMode::Locked,
                        ..
                    }
                ) {
                    if let Some(cb) = &state.command_cb {
                        cb(HudCommand::StopAndPaste);
                    }
                } else if matches!(state.visual.event, HudEvent::Idle) {
                    if state.visual.rig.pet_timer_s > 0.0 {
                        state.visual.rig.trigger_moon_howl();
                    } else {
                        state.visual.rig.trigger_pet();
                    }
                    state.sync_timer_pacing();
                    state.render_and_present();
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            state.open_settings_window();
            if let Some(cb) = &state.command_cb {
                cb(HudCommand::OpenSettings);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            state.dragging = false;
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_hud_sink_lifecycle_open_settings_and_shutdown() {
        let sink = Win32HudSink::new(Some((120, 120)), false, None);
        sink.send(HudEvent::Idle);
        sink.send(HudEvent::Listening {
            mode: CaptureMode::Hold,
            level: 0.45,
            db: -32.0,
            bands: [0.2; 9],
            partial: String::new(),
            committed: String::new(),
            volatile: String::new(),
            sent_words: 0,
        });
        sink.send(HudEvent::TextFlight {
            text: "привет".to_string(),
            target_x: 400,
            target_y: 300,
            caret_height: Some(20),
            dbfs: Some(-28.0),
            duration_s: Some(0.32),
            target_bounds: Some((100, 100, 800, 600)),
            caret_exact: Some(true),
        });
        sink.send(HudEvent::Hidden);
        sink.shutdown();
        sink.shutdown();
    }
}
