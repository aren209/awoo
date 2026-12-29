#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod downloader;
mod tray;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use dictator_core::{AppConfig, DictatorEngine};
use dictator_hud::{CommandCallback, ExternalProcessHudSink, Win32HudSink};
use dictator_protocol::{HudSink, APP_DISPLAY_NAME};
use simplelog::{CombinedLogger, Config as LogConfig, LevelFilter, SharedLogger, WriteLogger};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, SW_SHOWNORMAL,
};

use crate::tray::{create_tray_channels, open_data_directory, TrayController};

const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Default, Debug, PartialEq, Eq)]
struct CliArgs {
    models_dir: Option<PathBuf>,
    external_hud: Option<String>,
    render_preview: Option<PathBuf>,
    render_settings_preview: Option<PathBuf>,
    render_settings_tab: Option<(usize, PathBuf)>,
    render_demo_frames: Option<PathBuf>,
}

fn parse_args() -> Result<CliArgs, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I: IntoIterator<Item = String>>(iter: I) -> Result<CliArgs, String> {
    let mut parsed = CliArgs::default();
    let mut args = iter.into_iter();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--models-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing path after --models-dir".to_string())?;
                parsed.models_dir = Some(PathBuf::from(val));
            }
            "--external-hud" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing command after --external-hud".to_string())?;
                parsed.external_hud = Some(val);
            }
            "--render-preview" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing PNG path after --render-preview".to_string())?;
                parsed.render_preview = Some(PathBuf::from(val));
            }
            "--render-settings-preview" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing PNG path after --render-settings-preview".to_string())?;
                parsed.render_settings_preview = Some(PathBuf::from(val));
            }
            "--render-settings-tab" => {
                let tab_str = args
                    .next()
                    .ok_or_else(|| "Missing tab index (0|1|2|3|4) after --render-settings-tab".to_string())?;
                let tab: usize = tab_str
                    .parse()
                    .map_err(|_| format!("Invalid tab index '{tab_str}'; expected 0, 1, 2, 3, or 4"))?;
                if tab > 4 {
                    return Err(format!("Tab index {tab} out of range; expected 0, 1, 2, 3, or 4"));
                }
                let png = args
                    .next()
                    .ok_or_else(|| "Missing PNG path after --render-settings-tab <tab>".to_string())?;
                parsed.render_settings_tab = Some((tab, PathBuf::from(png)));
            }
            "--render-demo-frames" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing directory path after --render-demo-frames".to_string())?;
                parsed.render_demo_frames = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("Unknown argument: {other}"));
            }
        }
    }

    Ok(parsed)
}

struct RotatingLogWriter {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    current_size: u64,
    file: Option<File>,
}

impl RotatingLogWriter {
    fn new(path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        let backup_path = PathBuf::from(format!("{}.1", path.display()));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let current_size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            backup_path,
            max_bytes: max_bytes.max(1),
            current_size,
            file: Some(file),
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        let _ = fs::remove_file(&self.backup_path);
        if self.path.exists() {
            fs::rename(&self.path, &self.backup_path)?;
        }
        let new_file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        self.current_size = 0;
        self.file = Some(new_file);
        Ok(())
    }
}

impl Write for RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !buf.is_empty() && self.current_size.saturating_add(buf.len() as u64) > self.max_bytes {
            self.rotate()?;
        }
        if self.file.is_none() {
            let f = OpenOptions::new().create(true).append(true).open(&self.path)?;
            self.file = Some(f);
        }
        let file = self.file.as_mut().expect("log file open");
        let written = file.write(buf)?;
        self.current_size = self.current_size.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }
}

fn init_logging(data_dir: &Path) {
    let _ = fs::create_dir_all(data_dir);
    let log_path = data_dir.join("dictator.log");
    let level = if cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };

    let mut loggers: Vec<Box<dyn SharedLogger>> = Vec::new();
    if let Ok(writer) = RotatingLogWriter::new(log_path, LOG_MAX_BYTES) {
        loggers.push(WriteLogger::new(level, LogConfig::default(), writer));
    }

    #[cfg(debug_assertions)]
    {
        use simplelog::{ColorChoice, TermLogger, TerminalMode};
        loggers.push(TermLogger::new(
            level,
            LogConfig::default(),
            TerminalMode::Mixed,
            ColorChoice::Auto,
        ));
    }

    if !loggers.is_empty() {
        let _ = CombinedLogger::init(loggers);
    }
}

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_single_instance_mutex() -> Result<Option<MutexGuard>, String> {
    let handle = unsafe { CreateMutexW(None, false, w!("Local\\WindowsDictatorTinyAsrMutex")) }
        .map_err(|e| format!("CreateMutexW failed: {e}"))?;
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(MutexGuard(handle)))
}

fn show_message_box(title: &str, text: &str, is_error: bool) {
    let title_h = HSTRING::from(title);
    let text_h = HSTRING::from(text);
    let flags = MB_OK
        | if is_error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
    unsafe {
        let _ = MessageBoxW(
            HWND::default(),
            PCWSTR(text_h.as_ptr()),
            PCWSTR(title_h.as_ptr()),
            flags,
        );
    }
}

pub(crate) fn open_replacements_file() {
    let path = dictator_core::replacements_path();
    if let Err(err) = dictator_core::replacements::ensure_template_exists(&path) {
        log::warn!(
            "Failed to ensure replacements template at {}: {err}",
            path.display()
        );
    }

    let verb = HSTRING::from("open");
    let exe = HSTRING::from("notepad.exe");
    let params = HSTRING::from(format!("\"{}\"", path.display()));
    let res = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb.as_ptr()),
            PCWSTR(exe.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        let path_h = HSTRING::from(path.as_os_str());
        let fallback = unsafe {
            ShellExecuteW(
                HWND::default(),
                PCWSTR(verb.as_ptr()),
                PCWSTR(path_h.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (fallback.0 as isize) <= 32 {
            let _ = std::process::Command::new("notepad.exe").arg(&path).spawn();
        }
    }
}

fn open_custom_mascots_dir() {
    let dir = dictator_core::custom_mascots_dir();
    open_data_directory(&dir);
}

fn run_preview_commands(cli: &CliArgs) -> bool {
    let mut ran = false;

    if let Some(preview_path) = &cli.render_preview {
        if let Err(err) = dictator_hud::render_preview_sheet(preview_path, 1.25) {
            eprintln!("Failed to render HUD preview: {err}");
            std::process::exit(1);
        }
        ran = true;
    }

    if let Some(settings_preview_path) = &cli.render_settings_preview {
        if let Err(err) = dictator_hud::render_settings_preview(settings_preview_path, 1.25) {
            eprintln!("Failed to render Settings preview: {err}");
            std::process::exit(1);
        }
        ran = true;
    }

    if let Some((tab, png_path)) = &cli.render_settings_tab {
        if let Err(err) = dictator_hud::render_settings_tab_preview(*tab, png_path, 1.25) {
            eprintln!("Failed to render Settings tab {tab} preview: {err}");
            std::process::exit(1);
        }
        ran = true;
    }

    if let Some(frames_dir) = &cli.render_demo_frames {
        if let Err(err) = dictator_hud::render_demo_frames(frames_dir) {
            eprintln!("Failed to render demo frames: {err}");
            std::process::exit(1);
        }
        ran = true;
    }

    ran
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cli = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{err}");
            show_message_box(APP_DISPLAY_NAME, &err, true);
            std::process::exit(2);
        }
    };

    if run_preview_commands(&cli) {
        return;
    }

    let data_dir = dictator_core::config::config_dir();
    init_logging(&data_dir);
    log::info!("Starting {APP_DISPLAY_NAME}");

    let _instance_mutex = match acquire_single_instance_mutex() {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            log::info!("Another {APP_DISPLAY_NAME} instance is already running");
            show_message_box(
                APP_DISPLAY_NAME,
                &format!("{APP_DISPLAY_NAME} уже запущен в системном трее."),
                false,
            );
            return;
        }
        Err(err) => {
            log::error!("Single-instance mutex check failed: {err}");
            show_message_box(&format!("{APP_DISPLAY_NAME} — Ошибка"), &err, true);
            std::process::exit(1);
        }
    };

    if cli.models_dir.is_none() && dictator_core::config::resolve_models_dir(None).is_err() {
        log::info!("Models not found locally; launching interactive model downloader");
        if !downloader::ensure_models_interactive() {
            log::info!("Model download cancelled by user; exiting");
            return;
        }
    }

    let cfg = AppConfig::load();
    let engine_slot: Arc<OnceLock<Weak<DictatorEngine>>> = Arc::new(OnceLock::new());

    let (win32_hud, hud_sink): (Option<Arc<Win32HudSink>>, Arc<dyn HudSink>) =
        if let Some(cmd) = cli.external_hud.as_deref() {
            match ExternalProcessHudSink::spawn(cmd, std::iter::empty::<&str>()) {
                Ok(sink) => (None, Arc::new(sink)),
                Err(err) => {
                    let msg = format!("Не удалось запустить внешний HUD ({cmd}):\n{err}");
                    log::error!("{msg}");
                    show_message_box(&format!("{APP_DISPLAY_NAME} — Ошибка"), &msg, true);
                    std::process::exit(1);
                }
            }
        } else {
            let engine_slot_cb = Arc::clone(&engine_slot);
            let command_cb: CommandCallback = Arc::new(move |cmd| {
                if let Some(weak) = engine_slot_cb.get() {
                    if let Some(engine) = weak.upgrade() {
                        engine.handle_hud_command(cmd);
                    }
                }
            });
            let win32 = Arc::new(Win32HudSink::new(
                cfg.overlay_position,
                cfg.show_live_text,
                Some(command_cb),
            ));
            let sink: Arc<dyn HudSink> = win32.clone();
            (Some(win32), sink)
        };

    let main_tid = unsafe { GetCurrentThreadId() };
    let tray_ch = create_tray_channels(main_tid);

    let engine = match DictatorEngine::new(
        cli.models_dir.as_deref(),
        Arc::clone(&hud_sink),
        Some(tray_ch.status_cb),
    ) {
        Ok(engine) => Arc::new(engine),
        Err(err) => {
            log::error!("Failed to initialize DictatorEngine: {err}");
            drop(win32_hud);
            drop(hud_sink);
            let msg = format!(
                "Не удалось запустить {APP_DISPLAY_NAME}:\n{err}\n\nЕсли модели не найдены, выполните:\nscripts\\setup-models.ps1"
            );
            show_message_box(&format!("{APP_DISPLAY_NAME} — Ошибка запуска"), &msg, true);
            std::process::exit(1);
        }
    };

    let _ = engine_slot.set(Arc::downgrade(&engine));

    engine.set_config_cb(tray_ch.config_cb);
    engine.set_history_cb(tray_ch.history_cb);
    engine.set_microphones_cb(tray_ch.microphones_cb);
    if let Some(win32) = &win32_hud {
        let win32_settings = Arc::clone(win32);
        engine.set_open_settings_cb(Arc::new(move || {
            win32_settings.open_settings();
        }));
    }
    let data_dir_cb = data_dir.clone();
    engine.set_open_data_dir_cb(Arc::new(move || {
        open_data_directory(&data_dir_cb);
    }));
    engine.set_open_replacements_cb(Arc::new(open_replacements_file));
    engine.set_open_mascots_cb(Arc::new(open_custom_mascots_dir));
    engine.set_exit_cb(tray_ch.exit_cb);

    let tray = match TrayController::new(&engine, &cfg, tray_ch.rx, data_dir) {
        Ok(tray) => tray,
        Err(err) => {
            log::error!("Failed to create tray icon: {err}");
            engine.shutdown();
            drop(engine);
            drop(win32_hud);
            drop(hud_sink);
            show_message_box(
                &format!("{APP_DISPLAY_NAME} — Ошибка трея"),
                &format!("Не удалось создать иконку в системном трее:\n{err}"),
                true,
            );
            std::process::exit(1);
        }
    };

    log::info!("{APP_DISPLAY_NAME} initialized; entering Win32 event loop");
    tray.run_event_loop(&engine);

    log::info!("Shutting down {APP_DISPLAY_NAME}");
    drop(tray);
    engine.shutdown();
    drop(engine);
    drop(win32_hud);
    drop(hud_sink);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parse_args_supports_preview_and_demo_flags() {
        let parsed = parse_args_from([
            "--render-preview".to_string(),
            "hud.png".to_string(),
            "--render-settings-preview".to_string(),
            "settings.png".to_string(),
            "--render-settings-tab".to_string(),
            "2".to_string(),
            "tab2.png".to_string(),
            "--render-demo-frames".to_string(),
            "frames_dir".to_string(),
        ])
        .expect("parse preview flags");

        assert_eq!(parsed.render_preview, Some(PathBuf::from("hud.png")));
        assert_eq!(
            parsed.render_settings_preview,
            Some(PathBuf::from("settings.png"))
        );
        assert_eq!(
            parsed.render_settings_tab,
            Some((2, PathBuf::from("tab2.png")))
        );
        assert_eq!(
            parsed.render_demo_frames,
            Some(PathBuf::from("frames_dir"))
        );
        assert_eq!(parsed.models_dir, None);
        assert_eq!(parsed.external_hud, None);
    }

    #[test]
    fn parse_args_rejects_missing_value_invalid_tab_and_unknown_flag() {
        assert!(parse_args_from(["--render-settings-preview".to_string()]).is_err());
        assert!(parse_args_from(["--render-settings-tab".to_string(), "5".to_string(), "x.png".to_string()]).is_err());
        assert!(parse_args_from(["--render-settings-tab".to_string(), "4".to_string(), "tab4.png".to_string()]).is_ok());
        assert!(parse_args_from(["--render-settings-tab".to_string(), "1".to_string()]).is_err());
        assert!(parse_args_from(["--render-demo-frames".to_string()]).is_err());
        assert!(parse_args_from(["--unknown-flag".to_string()]).is_err());
    }

    #[test]
    fn rotating_log_writer_rotates_on_limit() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("awoo-log-test-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("dictator.log");
        let backup_path = dir.join("dictator.log.1");

        let mut writer = RotatingLogWriter::new(log_path.clone(), 64).expect("create log writer");
        writer.write_all(&[b'A'; 40]).unwrap();
        writer.write_all(&[b'B'; 40]).unwrap();
        writer.flush().unwrap();

        assert!(backup_path.is_file(), "backup log.1 must exist after rotation");
        assert_eq!(fs::read(&backup_path).unwrap(), vec![b'A'; 40]);
        assert_eq!(fs::read(&log_path).unwrap(), vec![b'B'; 40]);

        writer.write_all(&[b'C'; 40]).unwrap();
        writer.flush().unwrap();
        assert_eq!(fs::read(&backup_path).unwrap(), vec![b'B'; 40]);
        assert_eq!(fs::read(&log_path).unwrap(), vec![b'C'; 40]);

        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }
}
