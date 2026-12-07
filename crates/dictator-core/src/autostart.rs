use std::env;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "Dictator";

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Formats the quoted executable command line stored in the Windows Run registry key.
pub fn format_run_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Returns `true` if `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Dictator` exists.
pub fn is_autostart_enabled() -> bool {
    let subkey_w = to_wide_nul(RUN_SUBKEY);
    let value_w = to_wide_nul(VALUE_NAME);
    let mut hkey = HKEY::default();

    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let _guard = RegKeyGuard(hkey);

    let mut data_type = REG_VALUE_TYPE::default();
    let mut data_len = 0u32;
    let query = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut data_type),
            None,
            Some(&mut data_len),
        )
    };
    query == ERROR_SUCCESS && data_type == REG_SZ && data_len > 2
}

/// Enables or disables autostart via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Dictator`.
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    let subkey_w = to_wide_nul(RUN_SUBKEY);
    let value_w = to_wide_nul(VALUE_NAME);
    let mut hkey = HKEY::default();

    let open_status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_status != ERROR_SUCCESS {
        if !enabled && open_status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        return Err(format!("RegOpenKeyExW failed: {:?}", open_status));
    }
    let _guard = RegKeyGuard(hkey);

    if enabled {
        let exe = env::current_exe()
            .map_err(|e| format!("failed to resolve current_exe for autostart: {e}"))?;
        let cmd = format_run_command(&exe);
        let wide = to_wide_nul(&cmd);
        let bytes: Vec<u8> = wide.iter().flat_map(|w| w.to_le_bytes()).collect();
        let set_status = unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                0,
                REG_SZ,
                Some(&bytes),
            )
        };
        if set_status != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW failed: {:?}", set_status));
        }
    } else {
        let del_status = unsafe { RegDeleteValueW(hkey, PCWSTR(value_w.as_ptr())) };
        if del_status != ERROR_SUCCESS && del_status != ERROR_FILE_NOT_FOUND {
            return Err(format!("RegDeleteValueW failed: {:?}", del_status));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn format_run_command_quotes_paths_with_spaces_and_plus() {
        let p = PathBuf::from(r"C:\Program Files\awoo + Voice\awoo.exe");
        assert_eq!(
            format_run_command(&p),
            r#""C:\Program Files\awoo + Voice\awoo.exe""#
        );
    }
}
