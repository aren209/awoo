use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once};
use std::thread;

use dictator_protocol::{AccentColor, MascotKind, MascotStyle, APP_DISPLAY_NAME};
use tiny_skia::{Color, FillRule, GradientStop, LinearGradient, Paint, Pixmap, Point, SpreadMode, Stroke, Transform};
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
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage,
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN,
    SPI_GETWORKAREA, SWP_NOZORDER, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_OVERLAPPED,
    WS_SYSMENU,
};

use crate::mascots::{draw_mascot, MascotActivity, MascotRig};
use crate::renderer::{cached_system_font, draw_text_line, measure_text_width};
use crate::settings_window::LogicalRect;
use crate::waveform::rounded_rect_path;
use crate::window::{swizzle_rgba_to_bgra, DibCache};

pub const DOWNLOADER_LOGICAL_W: f32 = 420.0;
pub const DOWNLOADER_LOGICAL_H: f32 = 216.0;

const DOWNLOADER_CLASS_NAME: PCWSTR = w!("DictatorHudDownloaderWindow");
const DOWNLOADER_TIMER_ID: usize = 31;
const DWMWA_USE_IMMERSIVE_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);
const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
const DWMWCP_ROUND: i32 = 2;

const BTN_RETRY_RECT: LogicalRect = LogicalRect::new(194.0, 166.0, 98.0, 32.0);
const BTN_CANCEL_RECT: LogicalRect = LogicalRect::new(302.0, 166.0, 96.0, 32.0);

/// Current stage of an asset download operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadStage {
    Downloading,
    Unpacking,
    Done,
    Error(String),
}

/// Progress update emitted by the background model downloader thread.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub file_index: usize,
    pub total_files: usize,
    pub label: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub stage: DownloadStage,
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self {
            file_index: 1,
            total_files: 2,
            label: "Подготовка загрузки...".to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            stage: DownloadStage::Downloading,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownloaderBtn {
    Retry,
    Cancel,
}

type StartDownloadBox = Arc<Mutex<Box<dyn FnMut(Sender<DownloadProgress>, Arc<AtomicBool>) + Send>>>;

struct DownloaderState {
    hwnd: HWND,
    progress: DownloadProgress,
    rig: MascotRig,
    dpi_scale: f32,
    anim_time_s: f32,
    hovered: Option<DownloaderBtn>,
    dib: DibCache,
    rx: Receiver<DownloadProgress>,
    cancel_flag: Arc<AtomicBool>,
    start_fn: StartDownloadBox,
    result_flag: Arc<AtomicBool>,
    finished: bool,
}

impl DownloaderState {
    fn spawn_worker(&mut self) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.rx = rx;
        self.cancel_flag = Arc::clone(&cancel);
        self.progress = DownloadProgress::default();

        let fn_arc = Arc::clone(&self.start_fn);
        let _ = thread::Builder::new()
            .name("dictator-model-download".to_string())
            .spawn(move || {
                if let Ok(mut f) = fn_arc.lock() {
                    f(tx, cancel);
                }
            });
    }

    fn poll_progress(&mut self) {
        if self.finished {
            return;
        }
        let mut updated = false;
        while let Ok(msg) = self.rx.try_recv() {
            let is_done = matches!(msg.stage, DownloadStage::Done);
            self.progress = msg;
            updated = true;
            if is_done {
                self.finished = true;
                self.result_flag.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
                return;
            }
        }
        if updated {
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, false);
            }
        }
    }

    fn cancel_and_close(&mut self) {
        self.finished = true;
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.result_flag.store(false, Ordering::SeqCst);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn handle_click(&mut self, lx: f32, ly: f32) {
        if BTN_CANCEL_RECT.contains(lx, ly) {
            self.cancel_and_close();
            return;
        }
        if matches!(self.progress.stage, DownloadStage::Error(_)) && BTN_RETRY_RECT.contains(lx, ly) {
            self.spawn_worker();
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, false);
            }
        }
    }

    fn paint_to_hdc(&mut self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;

        let Some(pixmap) = render_downloader_pixmap(
            &self.progress,
            &self.rig,
            self.anim_time_s,
            self.hovered,
            self.dpi_scale,
            w,
            h,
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

/// Runs a blocking native Win11 model-downloader window on the calling thread.
///
/// Calls `start_download(progress_tx, cancel_flag)` on a worker thread (and again if the user
/// clicks «Повторить» after an error). Returns `true` when `DownloadStage::Done` is reported,
/// or `false` if the user cancels or closes the window.
pub fn run_downloader_window<F>(start_download: F) -> bool
where
    F: FnMut(Sender<DownloadProgress>, Arc<AtomicBool>) + Send + 'static,
{
    if let Err(err) = ensure_downloader_class_registered() {
        log::error!("{err}");
        return false;
    }

    let hinstance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h.into(),
        Err(err) => {
            log::error!("GetModuleHandleW(downloader) failed: {err}");
            return false;
        }
    };

    let result_flag = Arc::new(AtomicBool::new(false));
    let (_dummy_tx, dummy_rx) = mpsc::channel();
    let start_fn: StartDownloadBox = Arc::new(Mutex::new(Box::new(start_download)));

    let mut state = Box::new(DownloaderState {
        hwnd: HWND::default(),
        progress: DownloadProgress::default(),
        rig: MascotRig::new(),
        dpi_scale: 1.0,
        anim_time_s: 0.0,
        hovered: None,
        dib: DibCache::default(),
        rx: dummy_rx,
        cancel_flag: Arc::new(AtomicBool::new(false)),
        start_fn,
        result_flag: Arc::clone(&result_flag),
        finished: false,
    });
    state.spawn_worker();

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: DOWNLOADER_LOGICAL_W as i32,
        bottom: DOWNLOADER_LOGICAL_H as i32,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, Default::default(), 96);
    }
    let init_w = (rect.right - rect.left).max(DOWNLOADER_LOGICAL_W as i32);
    let init_h = (rect.bottom - rect.top).max(DOWNLOADER_LOGICAL_H as i32);

    let title = format!("{APP_DISPLAY_NAME} — Загрузка моделей");
    let raw_ptr = Box::into_raw(state);
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            DOWNLOADER_CLASS_NAME,
            &HSTRING::from(title),
            style,
            200,
            200,
            init_w,
            init_h,
            HWND::default(),
            None,
            hinstance,
            Some(raw_ptr as *const c_void),
        )
    };

    let Ok(hwnd) = hwnd else {
        unsafe {
            drop(Box::from_raw(raw_ptr));
        }
        return false;
    };
    if hwnd.is_invalid() {
        unsafe {
            drop(Box::from_raw(raw_ptr));
        }
        return false;
    }

    unsafe {
        let st = &mut *raw_ptr;
        st.hwnd = hwnd;
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 {
            1.0
        } else {
            (dpi as f32 / 96.0).clamp(0.5, 4.0)
        };
        st.dpi_scale = scale;

        let mut adj = RECT {
            left: 0,
            top: 0,
            right: (DOWNLOADER_LOGICAL_W * scale).round() as i32,
            bottom: (DOWNLOADER_LOGICAL_H * scale).round() as i32,
        };
        let _ = AdjustWindowRectExForDpi(&mut adj, style, false, Default::default(), dpi);
        let win_w = adj.right - adj.left;
        let win_h = adj.bottom - adj.top;

        let work = primary_work_area();
        let x = work.left + (work.right - work.left - win_w) / 2;
        let y = work.top + (work.bottom - work.top - win_h) / 2;

        let dark = 1i32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &round as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );

        let _ = SetWindowPos(hwnd, HWND::default(), x, y, win_w, win_h, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetTimer(hwnd, DOWNLOADER_TIMER_ID, 33, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    result_flag.load(Ordering::Acquire)
}

#[allow(clippy::too_many_arguments)]
fn render_downloader_pixmap(
    progress: &DownloadProgress,
    rig: &MascotRig,
    anim_time_s: f32,
    hovered: Option<DownloaderBtn>,
    dpi_scale: f32,
    px_w: u32,
    px_h: u32,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(px_w.max(1), px_h.max(1))?;
    pixmap.fill(Color::from_rgba8(24, 27, 34, 255));
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    let font = cached_system_font();

    // Soft glowing backdrop card behind awoo
    if let Some(card) = rounded_rect_path(18.0, 18.0, 80.0, 118.0, 14.0) {
        let mut cp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        cp.set_color_rgba8(34, 39, 49, 255);
        pixmap.fill_path(&card, &cp, FillRule::Winding, xform, None);

        let mut bp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bp.set_color_rgba8(58, 66, 82, 220);
        pixmap.stroke_path(
            &card,
            &bp,
            &Stroke {
                width: 1.0,
                ..Default::default()
            },
            xform,
            None,
        );
    }

    let activity = match &progress.stage {
        DownloadStage::Downloading | DownloadStage::Unpacking => MascotActivity::Processing,
        DownloadStage::Done => MascotActivity::Done,
        DownloadStage::Error(_) => MascotActivity::Error,
    };

    draw_mascot(
        &mut pixmap,
        MascotKind::Fox,
        MascotStyle::Cartoon2d,
        None,
        rig,
        activity,
        AccentColor::Amber,
        58.0,
        77.0,
        64.0,
        dpi_scale,
    );

    // Status heading + subtext
    let (title_text, sub_text) = match &progress.stage {
        DownloadStage::Downloading => {
            let head = if progress.total_files > 0 {
                format!(
                    "Загрузка локальных моделей ({}/{})...",
                    progress.file_index.max(1).min(progress.total_files),
                    progress.total_files
                )
            } else {
                "Загрузка локальных моделей...".to_string()
            };
            let mb_done = progress.downloaded_bytes as f64 / (1024.0 * 1024.0);
            let sub = if let Some(tot) = progress.total_bytes.filter(|&b| b > 0) {
                let mb_tot = tot as f64 / (1024.0 * 1024.0);
                format!("{mb_done:.1} / {mb_tot:.1} МБ  •  {}", progress.label)
            } else {
                format!("{mb_done:.1} МБ  •  {}", progress.label)
            };
            (head, sub)
        }
        DownloadStage::Unpacking => {
            let head = if progress.total_files > 0 {
                format!(
                    "Загрузка локальных моделей ({}/{})",
                    progress.file_index.max(1).min(progress.total_files),
                    progress.total_files
                )
            } else {
                "Загрузка локальных моделей".to_string()
            };
            (head, format!("Распаковка...  •  {}", progress.label))
        }
        DownloadStage::Done => (
            "Модели готовы!".to_string(),
            "Запуск приложения...".to_string(),
        ),
        DownloadStage::Error(err) => (
            "Не удалось загрузить модели".to_string(),
            err.clone(),
        ),
    };

    if let Some(f) = font {
        let head_trim = trim_to_width(f, &title_text, 13.0, 286.0);
        draw_text_line(
            &mut pixmap,
            f,
            &head_trim,
            114.0,
            42.0,
            13.0,
            dpi_scale,
            (244, 247, 252),
            1.0,
        );
        let sub_color = if matches!(progress.stage, DownloadStage::Error(_)) {
            (248, 113, 113)
        } else {
            (158, 168, 186)
        };
        let sub_trim = trim_to_width(f, &sub_text, 11.2, 286.0);
        draw_text_line(
            &mut pixmap,
            f,
            &sub_trim,
            114.0,
            66.0,
            11.2,
            dpi_scale,
            sub_color,
            1.0,
        );
    }

    // Fox-orange progress bar (114, 96, 284, 12)
    let bar_x = 114.0;
    let bar_y = 96.0;
    let bar_w = 284.0;
    let bar_h = 12.0;
    if let Some(track) = rounded_rect_path(bar_x, bar_y, bar_w, bar_h, 6.0) {
        let mut tp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        tp.set_color_rgba8(38, 44, 56, 255);
        pixmap.fill_path(&track, &tp, FillRule::Winding, xform, None);
    }

    let frac = match &progress.stage {
        DownloadStage::Done => Some(1.0f32),
        DownloadStage::Unpacking => Some(1.0f32),
        DownloadStage::Error(_) => Some(0.0f32),
        DownloadStage::Downloading => progress
            .total_bytes
            .filter(|&tot| tot > 0)
            .map(|tot| (progress.downloaded_bytes as f32 / tot as f32).clamp(0.0, 1.0)),
    };

    if let Some(f_val) = frac {
        let fill_w = (bar_w * f_val).max(if f_val > 0.01 { 12.0 } else { 0.0 });
        if fill_w > 0.5 {
            if let Some(fill) = rounded_rect_path(bar_x, bar_y, fill_w, bar_h, 6.0) {
                let mut fp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                if let Some(grad) = LinearGradient::new(
                    Point::from_xy(bar_x, bar_y),
                    Point::from_xy(bar_x + bar_w, bar_y),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(238, 120, 46, 255)),
                        GradientStop::new(1.0, Color::from_rgba8(251, 168, 66, 255)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    fp.shader = grad;
                } else {
                    fp.set_color_rgba8(238, 120, 46, 255);
                }
                pixmap.fill_path(&fill, &fp, FillRule::Winding, xform, None);
            }
        }
    } else {
        // Indeterminate sliding pill
        let seg_w = 78.0;
        let t = (anim_time_s * 0.95).fract();
        let seg_x = bar_x + (bar_w - seg_w) * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos());
        if let Some(seg) = rounded_rect_path(seg_x, bar_y, seg_w, bar_h, 6.0) {
            let mut fp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            fp.set_color_rgba8(238, 120, 46, 240);
            pixmap.fill_path(&seg, &fp, FillRule::Winding, xform, None);
        }
    }

    // Buttons
    if matches!(progress.stage, DownloadStage::Error(_)) {
        draw_dl_button(
            &mut pixmap,
            BTN_RETRY_RECT,
            "Повторить",
            true,
            hovered == Some(DownloaderBtn::Retry),
            font,
            dpi_scale,
        );
    }
    draw_dl_button(
        &mut pixmap,
        BTN_CANCEL_RECT,
        "Отмена",
        false,
        hovered == Some(DownloaderBtn::Cancel),
        font,
        dpi_scale,
    );

    Some(pixmap)
}

fn draw_dl_button(
    pixmap: &mut Pixmap,
    r: LogicalRect,
    label: &str,
    primary: bool,
    hovered: bool,
    font: Option<&fontdue::Font>,
    dpi_scale: f32,
) {
    let xform = Transform::from_scale(dpi_scale, dpi_scale);
    if let Some(path) = rounded_rect_path(r.x, r.y, r.w, r.h, 8.0) {
        let mut bg = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if primary {
            bg.set_color_rgba8(
                if hovered { 248 } else { 226 },
                if hovered { 132 } else { 112 },
                if hovered { 58 } else { 42 },
                255,
            );
        } else {
            bg.set_color_rgba8(
                if hovered { 52 } else { 38 },
                if hovered { 60 } else { 44 },
                if hovered { 76 } else { 56 },
                255,
            );
        }
        pixmap.fill_path(&path, &bg, FillRule::Winding, xform, None);

        let mut border = Paint {
            anti_alias: true,
            ..Default::default()
        };
        border.set_color_rgba8(
            if primary { 253 } else { 68 },
            if primary { 174 } else { 78 },
            if primary { 108 } else { 96 },
            255,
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
    if let Some(f) = font {
        let tw = measure_text_width(f, label, 11.5);
        draw_text_line(
            pixmap,
            f,
            label,
            r.x + (r.w - tw) * 0.5,
            r.y + r.h * 0.5 + 4.0,
            11.5,
            dpi_scale,
            (248, 250, 254),
            1.0,
        );
    }
}

fn trim_to_width(font: &fontdue::Font, text: &str, font_px: f32, max_w: f32) -> String {
    if measure_text_width(font, text, font_px) <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let cand = format!("{out}{ch}…");
        if measure_text_width(font, &cand, font_px) > max_w {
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

fn ensure_downloader_class_registered() -> Result<(), String> {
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
            lpfnWndProc: Some(downloader_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: DOWNLOADER_CLASS_NAME,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_win32();
            if err.code() != ERROR_CLASS_ALREADY_EXISTS.into() {
                reg_err = Some(format!("RegisterClassExW(downloader) failed: {err}"));
            }
        }
    });

    if let Some(e) = reg_err {
        Err(e)
    } else {
        Ok(())
    }
}

unsafe extern "system" fn downloader_wnd_proc(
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
        as *mut DownloaderState;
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
            if wparam.0 == DOWNLOADER_TIMER_ID {
                state.anim_time_s += 0.033;
                let act = match &state.progress.stage {
                    DownloadStage::Error(_) => MascotActivity::Error,
                    DownloadStage::Done => MascotActivity::Done,
                    _ => MascotActivity::Processing,
                };
                state.rig.step(0.033, act, 0.0, state.hovered.is_some());
                state.poll_progress();
                if !state.finished {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let lx = x_px / state.dpi_scale.max(0.5);
            let ly = y_px / state.dpi_scale.max(0.5);
            let new_hover = if BTN_CANCEL_RECT.contains(lx, ly) {
                Some(DownloaderBtn::Cancel)
            } else if matches!(state.progress.stage, DownloadStage::Error(_))
                && BTN_RETRY_RECT.contains(lx, ly)
            {
                Some(DownloaderBtn::Retry)
            } else {
                None
            };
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
            state.handle_click(lx, ly);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                state.cancel_and_close();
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
            state.cancel_and_close();
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, DOWNLOADER_TIMER_ID);
            if !state.finished {
                state.cancel_flag.store(true, Ordering::SeqCst);
            }
            PostQuitMessage(0);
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
    fn downloader_renders_all_stages_and_buttons_within_bounds() {
        assert!(!BTN_RETRY_RECT.intersects(&BTN_CANCEL_RECT));
        for rect in [BTN_RETRY_RECT, BTN_CANCEL_RECT] {
            assert!(rect.x >= 0.0 && rect.y >= 0.0);
            assert!(rect.x + rect.w <= DOWNLOADER_LOGICAL_W);
            assert!(rect.y + rect.h <= DOWNLOADER_LOGICAL_H);
        }

        let rig = MascotRig::new();
        for stage in [
            DownloadStage::Downloading,
            DownloadStage::Unpacking,
            DownloadStage::Error("Сетевая ошибка".to_string()),
        ] {
            let prog = DownloadProgress {
                file_index: 1,
                total_files: 2,
                label: "model.onnx".to_string(),
                downloaded_bytes: 14_900_000,
                total_bytes: Some(33_450_000),
                stage,
            };
            let pm = render_downloader_pixmap(&prog, &rig, 0.5, None, 1.25, 525, 270)
                .expect("render downloader pixmap");
            let non_empty = pm.pixels().iter().filter(|p| p.alpha() > 0).count();
            assert!(non_empty > 10_000);
        }
    }
}
