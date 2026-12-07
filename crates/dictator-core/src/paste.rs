use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::copy_nonoverlapping;
use std::thread;
use std::time::Duration;

use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, ERROR_ACCESS_DENIED, HANDLE, HGLOBAL, HWND};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_CONTROL, VK_INSERT,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
};

use crate::hotkey::INJECTED_MAGIC;

const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
const CF_PALETTE: u32 = 9;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
const CF_OWNERDISPLAY: u32 = 0x0080;
const CF_GDIOBJFIRST: u32 = 0x0300;
const CF_GDIOBJLAST: u32 = 0x03FF;
const VK_V_CODE: u16 = 0x56;

const MAX_SNAPSHOT_BYTES: usize = 25 * 1024 * 1024;
const CLIPBOARD_RETRY_COUNT: usize = 10;
const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(8);
const RESTORE_DELAY: Duration = Duration::from_millis(220);

/// Metadata about the active Win32 foreground window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ForegroundInfo {
    pub hwnd: isize,
    pub is_elevated: bool,
    pub is_legacy_console: bool,
}

/// Result of attempting to paste dictated text into the foreground window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteOutcome {
    Pasted,
    CopiedElevatedFallback,
    SkippedEmpty,
    Error(String),
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn encode_utf16_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_legacy_console_class(class_name: &str) -> bool {
    matches!(
        class_name.to_ascii_lowercase().as_str(),
        "consolewindowclass" | "mintty" | "putty" | "virtualconsoleclass"
    )
}

fn should_skip_snapshot_format(fmt: u32) -> bool {
    matches!(
        fmt,
        CF_BITMAP | CF_METAFILEPICT | CF_PALETTE | CF_ENHMETAFILE | CF_OWNERDISPLAY
    ) || (0x81..=0x8E).contains(&fmt)
        || (CF_GDIOBJFIRST..=CF_GDIOBJLAST).contains(&fmt)
}

fn is_access_denied(err: &windows::core::Error) -> bool {
    err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
}

pub(crate) fn inspect_foreground_window() -> ForegroundInfo {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return ForegroundInfo {
                hwnd: 0,
                is_elevated: false,
                is_legacy_console: false,
            };
        }

        let mut class_buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut class_buf);
        let class_name = if len > 0 {
            String::from_utf16_lossy(&class_buf[..len as usize])
        } else {
            String::new()
        };
        let is_legacy_console = is_legacy_console_class(&class_name);

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return ForegroundInfo {
                hwnd: hwnd.0 as isize,
                is_elevated: false,
                is_legacy_console,
            };
        }

        let is_elevated = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Err(e) => is_access_denied(&e),
            Ok(proc_handle) => {
                let _proc_guard = HandleGuard(proc_handle);
                let mut token = HANDLE::default();
                match OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token) {
                    Err(e) => is_access_denied(&e),
                    Ok(()) => {
                        let _tok_guard = HandleGuard(token);
                        let mut elevation = TOKEN_ELEVATION::default();
                        let mut ret_len = 0u32;
                        if GetTokenInformation(
                            token,
                            TokenElevation,
                            Some(&mut elevation as *mut _ as *mut c_void),
                            size_of::<TOKEN_ELEVATION>() as u32,
                            &mut ret_len,
                        )
                        .is_ok()
                        {
                            elevation.TokenIsElevated != 0
                        } else {
                            false
                        }
                    }
                }
            }
        };

        ForegroundInfo {
            hwnd: hwnd.0 as isize,
            is_elevated,
            is_legacy_console,
        }
    }
}

fn open_clipboard_with_retry() -> Result<ClipboardGuard, String> {
    let mut last_err = String::new();
    for attempt in 0..CLIPBOARD_RETRY_COUNT {
        match unsafe { OpenClipboard(HWND::default()) } {
            Ok(()) => return Ok(ClipboardGuard),
            Err(e) => {
                last_err = e.to_string();
                if attempt + 1 < CLIPBOARD_RETRY_COUNT {
                    thread::sleep(CLIPBOARD_RETRY_DELAY);
                }
            }
        }
    }
    Err(format!("OpenClipboard failed after retries: {last_err}"))
}

fn snapshot_clipboard() -> Vec<(u32, Vec<u8>)> {
    let mut entries = Vec::new();
    unsafe {
        let mut fmt = EnumClipboardFormats(0);
        while fmt != 0 {
            if !should_skip_snapshot_format(fmt) {
                if let Ok(handle) = GetClipboardData(fmt) {
                    let hglobal = HGLOBAL(handle.0);
                    let size = GlobalSize(hglobal);
                    if size > 0 && size <= MAX_SNAPSHOT_BYTES {
                        let ptr = GlobalLock(hglobal);
                        if !ptr.is_null() {
                            let slice = std::slice::from_raw_parts(ptr as *const u8, size);
                            entries.push((fmt, slice.to_vec()));
                            let _ = GlobalUnlock(hglobal);
                        }
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }
    }
    entries
}

fn set_clipboard_bytes(fmt: u32, data: &[u8]) -> Result<(), String> {
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, data.len())
            .map_err(|e| format!("GlobalAlloc({} bytes) failed: {e}", data.len()))?;
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            let _ = GlobalFree(hglobal);
            return Err("GlobalLock failed".to_string());
        }
        if !data.is_empty() {
            copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        }
        let _ = GlobalUnlock(hglobal);

        if let Err(e) = SetClipboardData(fmt, HANDLE(hglobal.0)) {
            let _ = GlobalFree(hglobal);
            return Err(format!("SetClipboardData(fmt={fmt}) failed: {e}"));
        }
    }
    Ok(())
}

fn register_format(name: PCWSTR) -> u32 {
    unsafe { RegisterClipboardFormatW(name) }
}

fn restore_snapshot(snapshot: &[(u32, Vec<u8>)]) {
    let Ok(_guard) = open_clipboard_with_retry() else {
        log::warn!("Could not open clipboard to restore prior contents");
        return;
    };
    unsafe {
        if EmptyClipboard().is_err() {
            return;
        }
    }
    for (fmt, bytes) in snapshot {
        let _ = set_clipboard_bytes(*fmt, bytes);
    }
}

fn scancode_input(vk: u16, extended: bool, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if scan != 0 {
        KEYEVENTF_SCANCODE
    } else {
        Default::default()
    };
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(if scan != 0 { 0 } else { vk }),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_MAGIC,
            },
        },
    }
}

fn send_paste_shortcut(is_legacy_console: bool) -> Result<(), String> {
    let inputs = if is_legacy_console {
        [
            scancode_input(VK_SHIFT.0, false, false),
            scancode_input(VK_INSERT.0, true, false),
            scancode_input(VK_INSERT.0, true, true),
            scancode_input(VK_SHIFT.0, false, true),
        ]
    } else {
        [
            scancode_input(VK_CONTROL.0, false, false),
            scancode_input(VK_V_CODE, false, false),
            scancode_input(VK_V_CODE, false, true),
            scancode_input(VK_CONTROL.0, false, true),
        ]
    };

    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(format!("SendInput sent {sent}/{} events", inputs.len()));
    }
    Ok(())
}

fn write_unicode_clipboard_inner(text: &str) -> Result<(), String> {
    let utf16 = encode_utf16_nul(text);
    let utf16_bytes = unsafe {
        std::slice::from_raw_parts(utf16.as_ptr() as *const u8, utf16.len() * size_of::<u16>())
    };

    if let Err(e) = unsafe { EmptyClipboard() } {
        return Err(format!("EmptyClipboard failed: {e}"));
    }

    set_clipboard_bytes(CF_UNICODETEXT, utf16_bytes)?;

    let zero_dword = 0u32.to_le_bytes();
    let fmt_monitor = register_format(w!("ExcludeClipboardContentFromMonitorProcessing"));
    if fmt_monitor != 0 {
        let _ = set_clipboard_bytes(fmt_monitor, &zero_dword);
    }
    let fmt_history = register_format(w!("CanIncludeInClipboardHistory"));
    if fmt_history != 0 {
        let _ = set_clipboard_bytes(fmt_history, &zero_dword);
    }
    Ok(())
}

/// Copies `text` to the Windows clipboard as Unicode text without sending a paste keystroke.
pub fn copy_to_clipboard_fallback(text: &str) -> Result<(), String> {
    let _guard = open_clipboard_with_retry()?;
    write_unicode_clipboard_inner(text)
}

/// Writes `text` to the clipboard (preserving prior contents for non-elevated windows)
/// and sends a layout-safe paste shortcut (`Ctrl+V`, or `Shift+Insert` for legacy consoles).
pub fn insert_text(text: &str) -> PasteOutcome {
    if text.trim().is_empty() {
        return PasteOutcome::SkippedEmpty;
    }

    let fg = inspect_foreground_window();

    let (snapshot, seq) = {
        let _guard = match open_clipboard_with_retry() {
            Ok(g) => g,
            Err(e) => return PasteOutcome::Error(e),
        };

        let snapshot = if fg.is_elevated {
            Vec::new()
        } else {
            snapshot_clipboard()
        };

        if let Err(e) = write_unicode_clipboard_inner(text) {
            return PasteOutcome::Error(e);
        }

        let seq = unsafe { GetClipboardSequenceNumber() };
        (snapshot, seq)
    };

    if fg.is_elevated {
        return PasteOutcome::CopiedElevatedFallback;
    }

    if let Err(e) = send_paste_shortcut(fg.is_legacy_console) {
        restore_snapshot(&snapshot);
        return PasteOutcome::Error(e);
    }

    thread::Builder::new()
        .name("dictator-clip-restore".to_string())
        .spawn(move || {
            thread::sleep(RESTORE_DELAY);
            if unsafe { GetClipboardSequenceNumber() } == seq {
                restore_snapshot(&snapshot);
            }
        })
        .ok();

    PasteOutcome::Pasted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_encoding_includes_nul_and_cyrillic() {
        let encoded = encode_utf16_nul("Привет!");
        assert_eq!(encoded.last(), Some(&0));
        let decoded = String::from_utf16(&encoded[..encoded.len() - 1]).unwrap();
        assert_eq!(decoded, "Привет!");
    }

    #[test]
    fn legacy_console_class_matching() {
        assert!(is_legacy_console_class("ConsoleWindowClass"));
        assert!(is_legacy_console_class("mintty"));
        assert!(is_legacy_console_class("PuTTY"));
        assert!(is_legacy_console_class("VirtualConsoleClass"));
        assert!(!is_legacy_console_class("CASCADIA_HOSTING_WINDOW_CLASS"));
        assert!(!is_legacy_console_class("Notepad"));
    }

    #[test]
    fn insert_text_skips_empty_or_whitespace() {
        assert_eq!(insert_text(""), PasteOutcome::SkippedEmpty);
        assert_eq!(insert_text("   \r\n\t "), PasteOutcome::SkippedEmpty);
    }
}
