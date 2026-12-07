use std::ffi::c_void;
use std::mem::size_of;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromWindow, CUIAutomation, CUIAutomation8, IAccessible, IUIAutomation,
    IUIAutomationTextPattern, IUIAutomationTextPattern2, IUIAutomationTextRange,
    TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit_Character,
    UIA_TextPattern2Id, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId, CHILDID_SELF, GUITHREADINFO,
    OBJID_CARET,
};

const UIA_QUERY_TIMEOUT: Duration = Duration::from_millis(100);

struct SafeArrayGuard(*mut SAFEARRAY);

impl Drop for SafeArrayGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = SafeArrayDestroy(self.0);
            }
        }
    }
}

fn resolve_target_hwnd(target_hwnd: isize) -> windows::Win32::Foundation::HWND {
    if target_hwnd != 0 {
        windows::Win32::Foundation::HWND(target_hwnd as *mut c_void)
    } else {
        unsafe { GetForegroundWindow() }
    }
}

/// Screen position, height, container bounds `(left, top, right, bottom)`, and exactness flag of the active text caret in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretRect {
    pub x: i32,
    pub y: i32,
    pub height: i32,
    pub bounds: Option<(i32, i32, i32, i32)>,
    pub exact: bool,
}

fn window_rect_tuple(hwnd: windows::Win32::Foundation::HWND) -> Option<(i32, i32, i32, i32)> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        Some((rect.left, rect.top, rect.right, rect.bottom))
    } else {
        None
    }
}

fn client_rect_screen(hwnd: windows::Win32::Foundation::HWND) -> Option<(i32, i32, i32, i32)> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err()
        || rc.right <= rc.left
        || rc.bottom <= rc.top
    {
        return None;
    }
    let mut tl = POINT {
        x: rc.left,
        y: rc.top,
    };
    let mut br = POINT {
        x: rc.right,
        y: rc.bottom,
    };
    unsafe {
        if !ClientToScreen(hwnd, &mut tl).as_bool() || !ClientToScreen(hwnd, &mut br).as_bool() {
            return None;
        }
    }
    if br.x > tl.x && br.y > tl.y {
        Some((tl.x, tl.y, br.x, br.y))
    } else {
        None
    }
}

fn intersect_rect(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let left = a.0.max(b.0);
    let top = a.1.max(b.1);
    let right = a.2.min(b.2);
    let bottom = a.3.min(b.3);
    if right - left >= 24 && bottom - top >= 12 {
        Some((left, top, right, bottom))
    } else {
        None
    }
}

fn validate_bounds_for_caret(bounds: (i32, i32, i32, i32), x: i32, y: i32) -> bool {
    let (l, t, r, b) = bounds;
    (r - l) >= 24
        && (b - t) >= 12
        && x >= l - 48
        && x <= r + 48
        && y >= t - 48
        && y <= b + 48
}

/// Tier 1 (Win32): `GetGUIThreadInfo` + `ClientToScreen` on `hwndCaret`.
fn detect_via_gui_thread_info(hwnd: windows::Win32::Foundation::HWND) -> Option<CaretRect> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let fg_tid = GetWindowThreadProcessId(hwnd, None);
        if fg_tid == 0 {
            return None;
        }
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(fg_tid, &mut gui).is_err() {
            return None;
        }
        if gui.hwndCaret.0.is_null() {
            return None;
        }
        let rc = gui.rcCaret;
        let non_empty = rc.right >= rc.left && rc.bottom - rc.top >= 4;
        if !non_empty {
            return None;
        }
        let height = (rc.bottom - rc.top).clamp(12, 64);
        let mut pt = POINT {
            x: rc.left,
            y: (rc.top + rc.bottom) / 2,
        };
        if !ClientToScreen(gui.hwndCaret, &mut pt).as_bool() {
            return None;
        }
        let win_bounds = window_rect_tuple(hwnd);
        let client_bounds = client_rect_screen(gui.hwndCaret);
        let bounds = match (client_bounds, win_bounds) {
            (Some(cb), Some(wb)) => intersect_rect(cb, wb).or(Some(wb)),
            (Some(cb), None) => Some(cb),
            (None, wb) => wb,
        }
        .filter(|&b| validate_bounds_for_caret(b, pt.x, pt.y))
        .or_else(|| win_bounds.filter(|&b| validate_bounds_for_caret(b, pt.x, pt.y)));

        Some(CaretRect {
            x: pt.x,
            y: pt.y,
            height,
            bounds,
            exact: true,
        })
    }
}

fn validate_msaa_caret_rect(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    win_bounds: Option<(i32, i32, i32, i32)>,
) -> Option<CaretRect> {
    if !(4..=120).contains(&height) || !(0..=48).contains(&width) {
        return None;
    }
    if left == 0 && top == 0 && width == 0 {
        return None;
    }
    let x = left;
    let y = top + height / 2;
    if let Some(wb) = win_bounds {
        if !validate_bounds_for_caret(wb, x, y) {
            return None;
        }
    }
    Some(CaretRect {
        x,
        y,
        height: height.clamp(12, 64),
        bounds: None,
        exact: true,
    })
}

fn looks_like_whole_element_rect(width: f64, elem_bounds: Option<(i32, i32, i32, i32)>) -> bool {
    if width > 48.0 && elem_bounds.is_none() {
        return true;
    }
    if let Some((el, _, er, _)) = elem_bounds {
        let ew = er - el;
        if ew > 64 && width > 24.0 && width >= (ew as f64) * 0.45 {
            return true;
        }
    }
    false
}

fn choose_preferred_exact_caret(
    msaa: Option<CaretRect>,
    uia: Option<CaretRect>,
) -> Option<CaretRect> {
    match (msaa, uia) {
        (Some(m), Some(u)) => {
            let line_tol = u.height.max(m.height);
            if (u.y - m.y).abs() <= line_tol {
                if u.x > m.x {
                    Some(u)
                } else {
                    Some(m)
                }
            } else {
                Some(u)
            }
        }
        (Some(m), None) => Some(m),
        (None, Some(u)) => Some(u),
        (None, None) => None,
    }
}

unsafe fn query_msaa_caret_on_hwnd(
    cand: HWND,
    win_bounds: Option<(i32, i32, i32, i32)>,
) -> Option<CaretRect> {
    if cand.0.is_null() {
        return None;
    }
    let mut raw: *mut c_void = std::ptr::null_mut();
    if AccessibleObjectFromWindow(cand, OBJID_CARET.0 as u32, &IAccessible::IID, &mut raw).is_err()
        || raw.is_null()
    {
        return None;
    }
    let acc = IAccessible::from_raw(raw);
    let mut left = 0i32;
    let mut top = 0i32;
    let mut width = 0i32;
    let mut height = 0i32;
    let child_id = VARIANT::from(CHILDID_SELF as i32);
    if acc
        .accLocation(&mut left, &mut top, &mut width, &mut height, &child_id)
        .is_err()
    {
        return None;
    }
    validate_msaa_caret_rect(left, top, width, height, win_bounds)
}

unsafe extern "system" fn collect_chrome_render_children(child: HWND, lparam: LPARAM) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<HWND>);
    if list.len() >= 8 {
        return BOOL(0);
    }
    let mut buf = [0u16; 64];
    let len = GetClassNameW(child, &mut buf);
    if len > 0 {
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        if cls.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND") {
            list.push(child);
            if list.len() >= 8 {
                return BOOL(0);
            }
        }
    }
    BOOL(1)
}

fn push_unique_hwnd(list: &mut Vec<HWND>, cand: HWND) {
    if !cand.0.is_null() && !list.iter().any(|h| h.0 == cand.0) {
        list.push(cand);
    }
}

fn probe_msaa_candidate(
    cand: HWND,
    elem_bounds: Option<(i32, i32, i32, i32)>,
    win_bounds: Option<(i32, i32, i32, i32)>,
    best_in_elem: &mut Option<CaretRect>,
    best_in_win: &mut Option<CaretRect>,
) {
    let Some(c) = (unsafe { query_msaa_caret_on_hwnd(cand, win_bounds) }) else {
        return;
    };
    let in_elem = elem_bounds.is_some_and(|eb| validate_bounds_for_caret(eb, c.x, c.y));
    if in_elem {
        if best_in_elem.is_none_or(|b| c.x > b.x) {
            *best_in_elem = Some(c);
        }
    } else if best_in_win.is_none() {
        *best_in_win = Some(c);
    }
}

fn detect_via_msaa_caret(
    hwnd: HWND,
    elem_bounds: Option<(i32, i32, i32, i32)>,
    win_bounds: Option<(i32, i32, i32, i32)>,
) -> (Option<CaretRect>, Option<CaretRect>) {
    unsafe {
        let mut candidates: Vec<HWND> = Vec::with_capacity(4);
        if !hwnd.0.is_null() {
            let fg_tid = GetWindowThreadProcessId(hwnd, None);
            if fg_tid != 0 {
                let mut gui = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if GetGUIThreadInfo(fg_tid, &mut gui).is_ok() {
                    push_unique_hwnd(&mut candidates, gui.hwndCaret);
                    push_unique_hwnd(&mut candidates, gui.hwndFocus);
                }
            }
            push_unique_hwnd(&mut candidates, hwnd);
        }

        let mut best_in_elem: Option<CaretRect> = None;
        let mut best_in_win: Option<CaretRect> = None;

        for &cand in &candidates {
            probe_msaa_candidate(
                cand,
                elem_bounds,
                win_bounds,
                &mut best_in_elem,
                &mut best_in_win,
            );
        }

        if best_in_elem.is_none() && !hwnd.0.is_null() {
            let mut chrome_children: Vec<HWND> = Vec::new();
            let _ = EnumChildWindows(
                hwnd,
                Some(collect_chrome_render_children),
                LPARAM(&mut chrome_children as *mut Vec<HWND> as isize),
            );
            for child in chrome_children {
                if !candidates.iter().any(|h| h.0 == child.0) {
                    probe_msaa_candidate(
                        child,
                        elem_bounds,
                        win_bounds,
                        &mut best_in_elem,
                        &mut best_in_win,
                    );
                }
            }
        }

        (best_in_elem, best_in_win)
    }
}

fn bounding_rects_from_text_range(range: &IUIAutomationTextRange) -> Vec<(f64, f64, f64, f64)> {
    unsafe {
        let Ok(psa) = range.GetBoundingRectangles() else {
            return Vec::new();
        };
        let _guard = SafeArrayGuard(psa);
        if psa.is_null() {
            return Vec::new();
        }
        let Ok(lbound) = SafeArrayGetLBound(psa, 1) else {
            return Vec::new();
        };
        let Ok(ubound) = SafeArrayGetUBound(psa, 1) else {
            return Vec::new();
        };
        let count = ubound - lbound + 1;
        if count < 4 {
            return Vec::new();
        }

        let mut data_ptr: *mut c_void = std::ptr::null_mut();
        if SafeArrayAccessData(psa, &mut data_ptr).is_err() {
            return Vec::new();
        }
        let mut rects = Vec::new();
        if !data_ptr.is_null() {
            let slice = std::slice::from_raw_parts(data_ptr as *const f64, count as usize);
            for &quad in slice.as_chunks::<4>().0 {
                let left = quad[0];
                let top = quad[1];
                let width = quad[2];
                let height = quad[3];
                if left.is_finite()
                    && top.is_finite()
                    && width.is_finite()
                    && height.is_finite()
                    && width >= 0.0
                    && height > 0.0
                    && (left != 0.0 || top != 0.0 || width != 0.0)
                {
                    rects.push((left, top, width, height));
                }
            }
        }
        let _ = SafeArrayUnaccessData(psa);
        rects
    }
}

fn rect_to_caret(
    x_pos: f64,
    top: f64,
    height: f64,
    elem_bounds: Option<(i32, i32, i32, i32)>,
) -> CaretRect {
    CaretRect {
        x: x_pos.round() as i32,
        y: (top + height * 0.5).round() as i32,
        height: (height.round() as i32).clamp(12, 64),
        bounds: elem_bounds,
        exact: true,
    }
}

unsafe fn extract_caret_from_text_range(
    range: &IUIAutomationTextRange,
    doc_range: Option<&IUIAutomationTextRange>,
    elem_bounds: Option<(i32, i32, i32, i32)>,
) -> Option<CaretRect> {
    let is_degenerate = range
        .CompareEndpoints(
            TextPatternRangeEndpoint_Start,
            range,
            TextPatternRangeEndpoint_End,
        )
        .map(|c| c == 0)
        .unwrap_or(true);

    if !is_degenerate {
        let rects = bounding_rects_from_text_range(range);
        return rects
            .first()
            .map(|&(l, t, _w, h)| rect_to_caret(l, t, h, elem_bounds));
    }

    let direct = bounding_rects_from_text_range(range)
        .into_iter()
        .find(|&(_, _, w, _)| !looks_like_whole_element_rect(w, elem_bounds))
        .map(|(l, t, _w, h)| rect_to_caret(l, t, h, elem_bounds));

    if let Some(d) = direct {
        if elem_bounds.is_none_or(|(el, ..)| d.x > el + 16) {
            return Some(d);
        }
    }

    let mut prev_was_newline = false;
    if let Ok(prev) = range.Clone() {
        if prev
            .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
            .is_ok_and(|moved| moved == -1)
        {
            if prev.GetText(4).ok().is_some_and(|s| {
                let txt = s.to_string();
                txt.ends_with('\n') || txt.ends_with('\r')
            }) {
                prev_was_newline = true;
            } else if let Some(&(l, t, w, h)) = bounding_rects_from_text_range(&prev).last() {
                if w > 0.0 && !looks_like_whole_element_rect(w, elem_bounds) {
                    let prev_caret = rect_to_caret(l + w, t, h, elem_bounds);
                    if let Some(d) = direct {
                        if (prev_caret.y - d.y).abs() > (h * 0.6).round() as i32 {
                            return Some(d);
                        }
                    }
                    return Some(prev_caret);
                }
            }
        }
    }

    if !prev_was_newline {
        if let Some(doc) = doc_range {
            if let Ok(prefix) = doc.Clone() {
                if prefix
                    .MoveEndpointByRange(
                        TextPatternRangeEndpoint_End,
                        range,
                        TextPatternRangeEndpoint_Start,
                    )
                    .is_ok()
                    && prefix
                        .CompareEndpoints(
                            TextPatternRangeEndpoint_Start,
                            &prefix,
                            TextPatternRangeEndpoint_End,
                        )
                        .is_ok_and(|c| c < 0)
                {
                    if let Some(&(l, t, w, h)) = bounding_rects_from_text_range(&prefix).last() {
                        if w > 0.0 {
                            let suspicious_whole_box = elem_bounds.is_some_and(|(el, _, er, _)| {
                                (er - el) > 120
                                    && (l - el as f64).abs() <= 24.0
                                    && w >= ((er - el) as f64) * 0.85
                            });
                            let long_enough = !suspicious_whole_box
                                || prefix
                                    .GetText(32)
                                    .ok()
                                    .is_some_and(|s| s.to_string().chars().count() >= 12);
                            if long_enough {
                                return Some(rect_to_caret(l + w, t, h, elem_bounds));
                            }
                        }
                    }
                }
            }
        }
    }

    if direct.is_none() {
        if let Ok(next) = range.Clone() {
            if next
                .MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, 1)
                .is_ok_and(|moved| moved == 1)
            {
                if let Some((l, t, _w, h)) = bounding_rects_from_text_range(&next)
                    .into_iter()
                    .find(|&(_, _, w, _)| !looks_like_whole_element_rect(w, elem_bounds))
                {
                    return Some(rect_to_caret(l, t, h, elem_bounds));
                }
            }
        }
    }

    direct
}

fn query_accessible_caret(uia: Option<&IUIAutomation>, hwnd: HWND) -> Option<CaretRect> {
    unsafe {
        let win_bounds = window_rect_tuple(hwnd);
        let elem = uia.and_then(|u| u.GetFocusedElement().ok());
        let elem_bounds = elem.as_ref().and_then(|e| {
            e.CurrentBoundingRectangle().ok().and_then(|rect| {
                if rect.right > rect.left && rect.bottom > rect.top {
                    Some((rect.left, rect.top, rect.right, rect.bottom))
                } else {
                    None
                }
            })
        });

        let (msaa_in_elem, msaa_in_win) = detect_via_msaa_caret(hwnd, elem_bounds, win_bounds);
        if let Some(mut m) = msaa_in_elem {
            if elem_bounds.is_none_or(|(el, ..)| m.x > el + 16) {
                m.bounds = elem_bounds;
                log::debug!(
                    "caret: MSAA in-element ({}, {}) h={} bounds={:?}",
                    m.x,
                    m.y,
                    m.height,
                    m.bounds
                );
                return Some(m);
            }
        }

        let uia_exact = elem.as_ref().and_then(|elem| {
            let tp = elem
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok();
            let tp2 = elem
                .GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
                .ok();
            let doc_range = tp2
                .as_ref()
                .and_then(|p| p.DocumentRange().ok())
                .or_else(|| tp.as_ref().and_then(|p| p.DocumentRange().ok()));

            if let Some(ref tp2) = tp2 {
                let mut is_active = BOOL::default();
                if let Ok(range) = tp2.GetCaretRange(&mut is_active) {
                    if let Some(caret) =
                        extract_caret_from_text_range(&range, doc_range.as_ref(), elem_bounds)
                    {
                        return Some(caret);
                    }
                }
            }

            if let Some(ref tp) = tp {
                if let Ok(sel) = tp.GetSelection() {
                    if let Ok(len) = sel.Length() {
                        if len > 0 {
                            if let Ok(range) = sel.GetElement(0) {
                                if let Some(caret) = extract_caret_from_text_range(
                                    &range,
                                    doc_range.as_ref(),
                                    elem_bounds,
                                ) {
                                    return Some(caret);
                                }
                            }
                        }
                    }
                }
            }

            None
        });

        if let Some(mut c) = choose_preferred_exact_caret(msaa_in_elem, uia_exact) {
            c.bounds = elem_bounds;
            log::debug!(
                "caret: exact ({}, {}) h={} bounds={:?}",
                c.x,
                c.y,
                c.height,
                c.bounds
            );
            return Some(c);
        }

        if let Some(mut m) = msaa_in_win {
            m.bounds = win_bounds;
            log::debug!(
                "caret: MSAA window ({}, {}) h={} bounds={:?}",
                m.x,
                m.y,
                m.height,
                m.bounds
            );
            return Some(m);
        }

        if let Some((left, top, right, bottom)) = elem_bounds {
            let x = left + ((right - left) / 2).min(12);
            let y = (top + bottom) / 2;
            let height = if bottom - top <= 64 {
                ((bottom - top) * 6 / 10).clamp(12, 32)
            } else {
                18
            };
            log::debug!(
                "caret: element-bounds fallback ({x}, {y}) h={height} bounds={:?}",
                elem_bounds
            );
            return Some(CaretRect {
                x,
                y,
                height,
                bounds: Some((left, top, right, bottom)),
                exact: false,
            });
        }

        None
    }
}

type CaretReplyTx = mpsc::Sender<Option<CaretRect>>;
type CaretRequest = (isize, Instant, CaretReplyTx);

struct UiaWorker {
    req_tx: Mutex<Sender<CaretRequest>>,
}

fn uia_worker() -> &'static UiaWorker {
    static WORKER: OnceLock<UiaWorker> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (req_tx, req_rx) = mpsc::channel::<CaretRequest>();
        let _ = thread::Builder::new()
            .name("dictator-uia-caret".to_string())
            .spawn(move || unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                let should_uninit = hr.is_ok();
                let mut cached_uia: Option<IUIAutomation> =
                    CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_ALL)
                        .ok()
                        .or_else(|| CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok());

                while let Ok((raw_hwnd, deadline, reply_tx)) = req_rx.recv() {
                    if Instant::now() > deadline {
                        continue;
                    }
                    if cached_uia.is_none() {
                        cached_uia =
                            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_ALL)
                                .ok()
                                .or_else(|| {
                                    CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()
                                });
                    }
                    let target = HWND(raw_hwnd as *mut c_void);
                    let pos = query_accessible_caret(cached_uia.as_ref(), target);
                    let _ = reply_tx.send(pos);
                }

                drop(cached_uia);
                if should_uninit {
                    CoUninitialize();
                }
            });
        UiaWorker {
            req_tx: Mutex::new(req_tx),
        }
    })
}

/// Tier 2 (MSAA `OBJID_CARET` + UI Automation COM) on a dedicated cached MTA helper thread so caller STA is untouched.
fn detect_via_accessibility(hwnd: HWND) -> Option<CaretRect> {
    let worker = uia_worker();
    let (reply_tx, reply_rx) = mpsc::channel();
    {
        let guard = worker.req_tx.lock().ok()?;
        guard
            .send((hwnd.0 as isize, Instant::now() + UIA_QUERY_TIMEOUT, reply_tx))
            .ok()?;
    }
    reply_rx.recv_timeout(UIA_QUERY_TIMEOUT).ok().flatten()
}

/// Tier 3 (Fallback): cursor if inside foreground window rect, else bottom-center of window rect.
fn detect_fallback(hwnd: windows::Win32::Foundation::HWND) -> Option<CaretRect> {
    unsafe {
        let mut cursor = POINT::default();
        let has_cursor = GetCursorPos(&mut cursor).is_ok();
        let win_bounds = window_rect_tuple(hwnd);

        if let Some((left, top, right, bottom)) = win_bounds {
            if has_cursor
                && cursor.x >= left
                && cursor.x <= right
                && cursor.y >= top
                && cursor.y <= bottom
            {
                return Some(CaretRect {
                    x: cursor.x,
                    y: cursor.y,
                    height: 18,
                    bounds: win_bounds,
                    exact: false,
                });
            }
            let x = (left + right) / 2;
            let y = bottom - ((bottom - top) / 6).clamp(24, 80);
            return Some(CaretRect {
                x,
                y,
                height: 18,
                bounds: win_bounds,
                exact: false,
            });
        }

        if has_cursor {
            Some(CaretRect {
                x: cursor.x,
                y: cursor.y,
                height: 18,
                bounds: None,
                exact: false,
            })
        } else {
            None
        }
    }
}

/// Detects the active text caret rect `(x, y, height, bounds, exact)` using a 3-tier strategy:
/// 1. Win32 `GetGUIThreadInfo` + `ClientToScreen`
/// 2. MSAA `OBJID_CARET` (`IAccessible::accLocation`) + UI Automation (`TextPattern2::GetCaretRange` / `TextPattern::GetSelection` with degenerate-range char/prefix probing -> `CurrentBoundingRectangle`)
/// 3. Fallback (`GetCursorPos` inside window rect, else bottom-center of foreground window)
pub fn detect_caret_rect(target_hwnd: isize) -> Option<CaretRect> {
    let hwnd = resolve_target_hwnd(target_hwnd);

    if let Some(caret) = detect_via_gui_thread_info(hwnd) {
        return Some(caret);
    }
    if let Some(mut caret) = detect_via_accessibility(hwnd) {
        let win_bounds = window_rect_tuple(hwnd);
        caret.bounds = match (caret.bounds, win_bounds) {
            (Some(ub), Some(wb)) => intersect_rect(ub, wb),
            (Some(ub), None) => Some(ub),
            (None, wb) => wb,
        }
        .filter(|&b| validate_bounds_for_caret(b, caret.x, caret.y))
        .or_else(|| win_bounds.filter(|&b| validate_bounds_for_caret(b, caret.x, caret.y)));
        return Some(caret);
    }
    detect_fallback(hwnd)
}

/// Detects the active text caret screen coordinates `(x, y)`.
pub fn detect_caret_screen_pos(target_hwnd: isize) -> Option<(i32, i32)> {
    detect_caret_rect(target_hwnd).map(|c| (c.x, c.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_caret_screen_pos_does_not_panic_and_returns_valid_screen_pos() {
        // Calling with 0 falls back cleanly through Tier 1 -> Tier 2 -> Tier 3 without panicking.
        let pos = detect_caret_screen_pos(0);
        assert!(pos.is_some(), "expected fallback to yield a screen coordinate");
    }

    #[test]
    fn detect_caret_rect_returns_bounded_height() {
        let caret = detect_caret_rect(0).expect("expected fallback caret rect");
        assert!(
            (12..=64).contains(&caret.height),
            "expected caret height in 12..=64, got {}",
            caret.height
        );
    }

    #[test]
    fn intersect_and_validate_bounds_filter_tiny_or_detached_rects() {
        assert_eq!(
            intersect_rect((100, 100, 500, 400), (200, 150, 700, 350)),
            Some((200, 150, 500, 350))
        );
        // Width < 24 -> rejected
        assert_eq!(intersect_rect((100, 100, 115, 300), (100, 100, 500, 400)), None);
        // Height < 12 -> rejected
        assert_eq!(intersect_rect((100, 100, 300, 108), (100, 100, 500, 400)), None);

        assert!(validate_bounds_for_caret((100, 100, 500, 300), 495, 180));
        assert!(validate_bounds_for_caret((100, 100, 500, 300), 540, 180));
        assert!(!validate_bounds_for_caret((100, 100, 500, 300), 600, 180));
        assert!(!validate_bounds_for_caret((100, 100, 120, 300), 110, 150));
    }

    #[test]
    fn validate_msaa_caret_rect_filters_noise_and_computes_midpoint() {
        let win = Some((100, 50, 1400, 900));
        // Valid 1px or 2px caret inside browser omnibox
        let ok = validate_msaa_caret_rect(420, 84, 1, 20, win).expect("valid MSAA caret");
        assert_eq!(ok.x, 420);
        assert_eq!(ok.y, 94);
        assert_eq!(ok.height, 20);
        assert!(ok.exact);

        // Reject 1x1 dummy IME caret and zeroed (0,0,0) caret
        assert_eq!(validate_msaa_caret_rect(420, 84, 1, 1, win), None);
        assert_eq!(validate_msaa_caret_rect(0, 0, 0, 20, None), None);
        // Reject oversized box (>48px wide or >120px tall) and out-of-window rects
        assert_eq!(validate_msaa_caret_rect(200, 84, 240, 20, win), None);
        assert_eq!(validate_msaa_caret_rect(200, 84, 1, 160, win), None);
        assert_eq!(validate_msaa_caret_rect(1800, 84, 1, 20, win), None);
    }

    #[test]
    fn whole_element_rect_detection_and_exact_tie_breaking() {
        let omnibox = Some((180, 72, 980, 108)); // 800px wide
        assert!(!looks_like_whole_element_rect(1.0, omnibox));
        assert!(!looks_like_whole_element_rect(14.0, omnibox));
        assert!(looks_like_whole_element_rect(760.0, omnibox));
        assert!(looks_like_whole_element_rect(120.0, None));
        assert!(!looks_like_whole_element_rect(14.0, None));

        let left_stuck = CaretRect {
            x: 192,
            y: 90,
            height: 20,
            bounds: omnibox,
            exact: true,
        };
        let moved = CaretRect {
            x: 410,
            y: 90,
            height: 20,
            bounds: omnibox,
            exact: true,
        };
        assert_eq!(
            choose_preferred_exact_caret(Some(left_stuck), Some(moved)),
            Some(moved)
        );
        assert_eq!(
            choose_preferred_exact_caret(Some(moved), Some(left_stuck)),
            Some(moved)
        );

        let next_line = CaretRect {
            x: 195,
            y: 130,
            height: 20,
            bounds: Some((180, 72, 980, 300)),
            exact: true,
        };
        assert_eq!(
            choose_preferred_exact_caret(Some(moved), Some(next_line)),
            Some(next_line)
        );
    }
}
