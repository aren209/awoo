pub mod asr;
pub mod audio;
pub mod autostart;
pub mod caret;
pub mod chime;
pub mod config;
mod history;
pub mod hotkey;
pub mod live_inject;
pub mod live_text;
pub mod paste;
pub mod replacements;

use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use config::{custom_mascots_dir, replacements_path, AppConfig};
pub use dictator_protocol as protocol;
use dictator_protocol::{
    CaptureMode, HistoryEntry, HotkeyKind, HudAppearance, HudCommand, HudEvent, HudSink,
    InsertionMode, LangMode, SoundPreset,
};
use hotkey::{HotkeyAction, HotkeyService};
pub use paste::PasteOutcome;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use crate::asr::{AsrEngine, AsrSnapshot};
use crate::audio::{AudioHotplugMonitor, AudioMetrics, AudioRecorder, MicLevelMonitor, NUM_BANDS};
use crate::chime::{ChimeKind, ChimePlayer};
use crate::history::HistoryFile;
use crate::live_inject::{LiveInjectResult, LiveInjector};
use crate::live_text::{join_continuation, MonotonicLiveTyping, StableWords};
use crate::replacements::ReplacementEngine;

const FLIGHT_THROTTLE: Duration = Duration::from_millis(280);
const MAX_HISTORY_ITEMS: usize = 18;

/// High-level engine status useful for tray icon / shell indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineStatus {
    Idle,
    ListeningHold,
    ListeningLocked,
    Processing,
    Error,
}

enum CoreMsg {
    Hotkey(HotkeyAction),
    Hud(HudCommand),
    Snapshot(AsrSnapshot),
    Metrics(AudioMetrics),
    MicrophonesChanged,
    AudioStreamLost(u64),
    SyncIdleVisibility,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DictationState {
    Idle,
    Listening(CaptureMode),
}

struct RuntimeHandles {
    hotkey_service: HotkeyService,
    hotplug_monitor: Option<AudioHotplugMonitor>,
    coordinator_thread: JoinHandle<()>,
    hotkey_fwd_thread: JoinHandle<()>,
    snapshot_fwd_thread: JoinHandle<()>,
}

type ConfigCb = Arc<dyn Fn(AppConfig) + Send + Sync>;
type ActionCb = Arc<dyn Fn() + Send + Sync>;
type HistoryCb = Arc<dyn Fn(Vec<HistoryEntry>) + Send + Sync>;
type MicrophonesCb = Arc<dyn Fn(Vec<String>) + Send + Sync>;

#[derive(Default)]
struct EngineCallbacks {
    config_cb: RwLock<Option<ConfigCb>>,
    open_settings_cb: RwLock<Option<ActionCb>>,
    open_data_dir_cb: RwLock<Option<ActionCb>>,
    open_replacements_cb: RwLock<Option<ActionCb>>,
    open_mascots_cb: RwLock<Option<ActionCb>>,
    exit_cb: RwLock<Option<ActionCb>>,
    history_cb: RwLock<Option<HistoryCb>>,
    microphones_cb: RwLock<Option<MicrophonesCb>>,
}

/// Core dictation orchestrator tying together config, multi-hotkey engine, WASAPI capture & hot-plug,
/// 62.5 Hz 9-band FFT spectrum, streaming/beam ASR, personal replacements, live inline typing,
/// 3-tier caret detection, preset chimes, clipboard/SendInput paste, history ring, and `HudSink` events.
pub struct DictatorEngine {
    config: Arc<RwLock<AppConfig>>,
    chime: Arc<ChimePlayer>,
    hud_sink: Arc<dyn HudSink>,
    msg_tx: Sender<CoreMsg>,
    callbacks: Arc<EngineCallbacks>,
    history: Arc<Mutex<VecDeque<HistoryEntry>>>,
    history_file: Arc<HistoryFile>,
    history_changed: HistoryCb,
    mic_monitor: Arc<Mutex<Option<MicLevelMonitor>>>,
    is_dictating: Arc<AtomicBool>,
    demo_gen: Arc<AtomicU64>,
    shut_down: Arc<AtomicBool>,
    handles: Mutex<Option<RuntimeHandles>>,
}

impl DictatorEngine {
    /// Initializes the engine using `AppConfig::load()`, ensures `replacements.toml` template exists,
    /// syncs Windows autostart state, loads ASR/VAD models, and starts the global hotkey & audio hot-plug listeners.
    pub fn new(
        models_dir_override: Option<&Path>,
        hud_sink: Arc<dyn HudSink>,
        status_cb: Option<Arc<dyn Fn(EngineStatus) + Send + Sync>>,
    ) -> Result<Self, String> {
        let mut config_val = AppConfig::load();
        let repl_path = config::replacements_path();
        if let Err(err) = replacements::ensure_template_exists(&repl_path) {
            log::warn!(
                "Failed to ensure replacements template at {}: {err}",
                repl_path.display()
            );
        }
        config_val.autostart = autostart::is_autostart_enabled();

        let models_dir = config::resolve_models_dir(models_dir_override)?;

        let (snapshot_tx, snapshot_rx) = mpsc::channel::<AsrSnapshot>();
        let asr = AsrEngine::new(&models_dir, config_val.threads, snapshot_tx)?;

        let (hotkey_tx, hotkey_rx) = mpsc::channel::<HotkeyAction>();
        let hotkey_service = HotkeyService::start(config_val.hotkey, hotkey_tx)?;

        let (msg_tx, msg_rx) = mpsc::channel::<CoreMsg>();
        let hotplug_tx = msg_tx.clone();
        let hotplug_monitor = match AudioHotplugMonitor::start(Arc::new(move || {
            let _ = hotplug_tx.send(CoreMsg::MicrophonesChanged);
        })) {
            Ok(mon) => Some(mon),
            Err(err) => {
                log::warn!("Audio hot-plug monitor unavailable: {err}");
                None
            }
        };

        let config = Arc::new(RwLock::new(config_val.clone()));
        let chime = Arc::new(ChimePlayer::new(
            config_val.sound_enabled,
            config_val.sound_preset,
            config_val.sound_volume,
        ));
        let callbacks = Arc::new(EngineCallbacks::default());
        let history_file = Arc::new(HistoryFile::new(
            config::history_path(),
            config_val.persist_history,
        ));
        let saved_history = history_file.load(MAX_HISTORY_ITEMS);
        let next_history_id = Arc::new(AtomicU64::new(saved_history.len() as u64 + 1));
        let history = Arc::new(Mutex::new(saved_history));
        let history_changed = make_history_changed_cb(
            Arc::clone(&history),
            Arc::clone(&history_file),
            Arc::clone(&hud_sink),
            Arc::clone(&callbacks),
        );
        let mic_monitor = Arc::new(Mutex::new(None));
        let hotkey_reset_flag = hotkey_service.reset_flag();
        let is_dictating = Arc::new(AtomicBool::new(false));
        let demo_gen = Arc::new(AtomicU64::new(0));
        let shut_down = Arc::new(AtomicBool::new(false));

        emit_config_update(hud_sink.as_ref(), &config_val);
        hud_sink.send(HudEvent::HistoryUpdate {
            entries: history_snapshot(&history),
        });
        emit_resting_state(hud_sink.as_ref(), &config_val);
        if let Some(cb) = &status_cb {
            cb(EngineStatus::Idle);
        }

        // Forward hotkey actions to coordinator
        let msg_tx_hk = msg_tx.clone();
        let hotkey_fwd_thread = thread::Builder::new()
            .name("dictator-hk-fwd".to_string())
            .spawn(move || {
                while let Ok(act) = hotkey_rx.recv() {
                    if msg_tx_hk.send(CoreMsg::Hotkey(act)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn hotkey forwarder: {e}"))?;

        // Forward ASR snapshot updates to coordinator
        let msg_tx_snap = msg_tx.clone();
        let snapshot_fwd_thread = thread::Builder::new()
            .name("dictator-snap-fwd".to_string())
            .spawn(move || {
                while let Ok(snap) = snapshot_rx.recv() {
                    if msg_tx_snap.send(CoreMsg::Snapshot(snap)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn snapshot forwarder: {e}"))?;

        let cfg_coord = Arc::clone(&config);
        let chime_coord = Arc::clone(&chime);
        let hud_coord = Arc::clone(&hud_sink);
        let callbacks_coord = Arc::clone(&callbacks);
        let history_coord = Arc::clone(&history);
        let history_changed_coord = Arc::clone(&history_changed);
        let mic_mon_coord = Arc::clone(&mic_monitor);
        let msg_tx_coord = msg_tx.clone();
        let is_dictating_coord = Arc::clone(&is_dictating);
        let demo_gen_coord = Arc::clone(&demo_gen);

        let coordinator_thread = thread::Builder::new()
            .name("dictator-core".to_string())
            .spawn(move || {
                run_coordinator(
                    msg_rx,
                    msg_tx_coord,
                    asr,
                    cfg_coord,
                    chime_coord,
                    hud_coord,
                    status_cb,
                    callbacks_coord,
                    history_coord,
                    next_history_id,
                    history_changed_coord,
                    mic_mon_coord,
                    hotkey_reset_flag,
                    is_dictating_coord,
                    demo_gen_coord,
                    ReplacementEngine::new(repl_path),
                );
            })
            .map_err(|e| format!("Failed to spawn core coordinator thread: {e}"))?;

        Ok(Self {
            config,
            chime,
            hud_sink,
            msg_tx,
            callbacks,
            history,
            history_file,
            history_changed,
            mic_monitor,
            is_dictating,
            demo_gen,
            shut_down,
            handles: Mutex::new(Some(RuntimeHandles {
                hotkey_service,
                hotplug_monitor,
                coordinator_thread,
                hotkey_fwd_thread,
                snapshot_fwd_thread,
            })),
        })
    }

    /// Registers a callback invoked whenever `AppConfig` changes (e.g. from HUD Settings).
    pub fn set_config_cb(&self, cb: ConfigCb) {
        if let Ok(mut guard) = self.callbacks.config_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked when the HUD requests opening the Settings window.
    pub fn set_open_settings_cb(&self, cb: ActionCb) {
        if let Ok(mut guard) = self.callbacks.open_settings_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked when the HUD requests opening the data directory.
    pub fn set_open_data_dir_cb(&self, cb: ActionCb) {
        if let Ok(mut guard) = self.callbacks.open_data_dir_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked when the HUD/Settings requests opening `replacements.toml`.
    pub fn set_open_replacements_cb(&self, cb: ActionCb) {
        if let Ok(mut guard) = self.callbacks.open_replacements_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked when the HUD/Settings requests opening the custom mascots directory.
    pub fn set_open_mascots_cb(&self, cb: ActionCb) {
        if let Ok(mut guard) = self.callbacks.open_mascots_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked when the HUD requests application exit.
    pub fn set_exit_cb(&self, cb: ActionCb) {
        if let Ok(mut guard) = self.callbacks.exit_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked whenever the dictation history changes.
    pub fn set_history_cb(&self, cb: HistoryCb) {
        if let Ok(mut guard) = self.callbacks.history_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a callback invoked when WASAPI audio input devices change.
    pub fn set_microphones_cb(&self, cb: MicrophonesCb) {
        if let Ok(mut guard) = self.callbacks.microphones_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Returns a snapshot of the current configuration.
    pub fn current_config(&self) -> AppConfig {
        self.config
            .read()
            .expect("config lock poisoned")
            .clone()
    }

    /// Lists available WASAPI audio input devices.
    pub fn list_microphones(&self) -> Vec<String> {
        audio::list_input_devices()
    }

    /// Refreshes available WASAPI audio input devices and notifies the registered `microphones_cb`.
    pub fn refresh_microphones(&self) -> Vec<String> {
        let devs = audio::list_input_devices();
        if let Ok(guard) = self.callbacks.microphones_cb.read() {
            if let Some(cb) = guard.as_ref() {
                cb(devs.clone());
            }
        }
        devs
    }

    /// Returns up to 18 recent dictation history entries, newest first.
    pub fn history(&self) -> Vec<HistoryEntry> {
        history_snapshot(&self.history)
    }

    /// Clears the dictation history (including `history.json`) and notifies the HUD and `history_cb`.
    pub fn clear_history(&self) {
        {
            let mut guard = self.history.lock().unwrap_or_else(|p| p.into_inner());
            guard.clear();
        }
        (self.history_changed)(Vec::new());
    }

    /// Chooses whether the history survives restarts. Turning it off deletes `history.json`
    /// but keeps the current entries in memory.
    pub fn set_persist_history(&self, persist: bool) -> Result<(), String> {
        if let Err(err) = self.history_file.set_enabled(persist, &self.history) {
            // Put the Settings toggle back to the mode that is still in effect.
            emit_config_update(self.hud_sink.as_ref(), &self.current_config());
            return Err(err);
        }
        let snap = self.update_config(|cfg| cfg.persist_history = persist)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    /// Copies a history entry by `id` into the Windows clipboard.
    pub fn copy_history_item(&self, id: u64) -> Result<(), String> {
        let text = {
            let guard = self.history.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.text.clone())
                .ok_or_else(|| format!("History item {id} not found"))?
        };
        paste::copy_to_clipboard_fallback(&text)
    }

    pub fn set_lang_mode(&self, mode: LangMode) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.lang_mode = mode)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_microphone(&self, mic: Option<String>) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.microphone = mic)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        let should_restart_test = {
            let mut guard = self.mic_monitor.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(mut mon) = guard.take() {
                mon.stop();
                true
            } else {
                false
            }
        };
        if should_restart_test {
            if let Err(err) = self.start_mic_test() {
                log::warn!("Failed to restart mic test after microphone change: {err}");
            }
        }
        Ok(())
    }

    pub fn set_hotkey(&self, kind: HotkeyKind) -> Result<(), String> {
        if self.is_dictating.load(Ordering::Acquire) {
            let _ = self.msg_tx.send(CoreMsg::Hud(HudCommand::Cancel));
        }
        if let Ok(guard) = self.handles.lock() {
            if let Some(h) = guard.as_ref() {
                h.hotkey_service.set_hotkey(kind);
            }
        }
        let snap = self.update_config(|cfg| cfg.hotkey = kind)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_sound_enabled(&self, enabled: bool) -> Result<(), String> {
        self.chime.set_enabled(enabled);
        let snap = self.update_config(|cfg| cfg.sound_enabled = enabled)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_sound_preset(&self, preset: SoundPreset) -> Result<(), String> {
        self.chime.set_preset(preset);
        let snap = self.update_config(|cfg| cfg.sound_preset = preset)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_sound_volume(&self, volume: u8) -> Result<(), String> {
        let clamped = volume.min(100);
        self.chime.set_volume(clamped);
        let snap = self.update_config(|cfg| cfg.sound_volume = clamped)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn preview_sound(&self) {
        self.chime.preview();
    }

    pub fn set_show_live_text(&self, show: bool) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.show_live_text = show)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_strip_trailing_ellipsis(&self, strip: bool) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.strip_trailing_ellipsis = strip)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_strip_trailing_period(&self, strip: bool) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.strip_trailing_period = strip)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_autostart(&self, enabled: bool) -> Result<(), String> {
        autostart::set_autostart_enabled(enabled)?;
        let actual = autostart::is_autostart_enabled();
        let snap = self.update_config(|cfg| cfg.autostart = actual)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    pub fn set_overlay_position(&self, pos: Option<(i32, i32)>) -> Result<(), String> {
        self.update_config(|cfg| cfg.overlay_position = pos)?;
        Ok(())
    }

    pub fn reset_overlay_position(&self) -> Result<(), String> {
        self.set_overlay_position(None)
    }

    pub fn update_appearance(&self, appearance: HudAppearance) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.appearance = appearance)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        let _ = self.msg_tx.send(CoreMsg::SyncIdleVisibility);
        Ok(())
    }

    pub fn set_insertion_mode(&self, mode: InsertionMode) -> Result<(), String> {
        let snap = self.update_config(|cfg| cfg.insertion_mode = mode)?;
        emit_config_update(self.hud_sink.as_ref(), &snap);
        Ok(())
    }

    /// Starts the lightweight live microphone level test (Settings UI), emitting `MicTestLevel` at ~30 Hz.
    pub fn start_mic_test(&self) -> Result<(), String> {
        if self.shut_down.load(Ordering::Acquire) {
            return Err("Engine is shutting down".to_string());
        }
        if self.is_dictating.load(Ordering::Acquire) {
            return Err("Cannot start microphone test while dictation is active".to_string());
        }
        let mic = self.current_config().microphone;
        let hud = Arc::clone(&self.hud_sink);
        let level_cb: Arc<dyn Fn(f32, f32) + Send + Sync> = Arc::new(move |level, db| {
            hud.send(HudEvent::MicTestLevel {
                active: true,
                level,
                db,
            });
        });

        let mut guard = self.mic_monitor.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut prev) = guard.take() {
            prev.stop();
        }
        let monitor = MicLevelMonitor::start(mic.as_deref(), level_cb)?;
        if self.is_dictating.load(Ordering::Acquire) || self.shut_down.load(Ordering::Acquire) {
            drop(monitor);
            return Err("Dictation started during microphone test startup".to_string());
        }
        *guard = Some(monitor);
        Ok(())
    }

    /// Stops the live microphone level test and turns off the WASAPI capture indicator.
    pub fn stop_mic_test(&self) {
        let stopped = {
            let mut guard = self.mic_monitor.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(mut mon) = guard.take() {
                mon.stop();
                true
            } else {
                false
            }
        };
        if stopped {
            self.hud_sink.send(HudEvent::MicTestLevel {
                active: false,
                level: 0.0,
                db: -80.0,
            });
        }
    }

    /// Runs a non-blocking ~3.6s visual demo sequence without opening the mic or typing into any window.
    pub fn trigger_test_animation(&self) {
        if self.shut_down.load(Ordering::Acquire) || self.is_dictating.load(Ordering::Acquire) {
            return;
        }
        let my_gen = self.demo_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let demo_gen = Arc::clone(&self.demo_gen);
        let is_dictating = Arc::clone(&self.is_dictating);
        let shut_down = Arc::clone(&self.shut_down);
        let hud_sink = Arc::clone(&self.hud_sink);
        let config = Arc::clone(&self.config);

        let _ = thread::Builder::new()
            .name("dictator-test-anim".to_string())
            .spawn(move || {
                let aborted = || {
                    shut_down.load(Ordering::Acquire)
                        || is_dictating.load(Ordering::Acquire)
                        || demo_gen.load(Ordering::Acquire) != my_gen
                };

                let caret = caret::detect_caret_rect(0).unwrap_or_else(|| {
                    let (x, y) = primary_screen_center();
                    caret::CaretRect {
                        x,
                        y,
                        height: 18,
                        bounds: None,
                        exact: true,
                    }
                });
                let tick = Duration::from_millis(16);
                let phrases: &[(&str, &str, usize)] = &[
                    ("", "Привет!", 0),
                    ("", "Привет! Фраза", 0),
                    ("", "Привет! Фраза набирается", 1),
                    ("", "Привет! Фраза набирается в пилюле", 2),
                    ("Привет! Фраза набирается в пилюле.", "И красиво", 4),
                    (
                        "Привет! Фраза набирается в пилюле.",
                        "И красиво улетает прямо к курсору",
                        6,
                    ),
                ];

                for step in 0..192usize {
                    if aborted() {
                        return;
                    }
                    let time_s = step as f32 * 0.016;
                    let (level, db, bands) = demo_wave_dbfs(time_s);
                    let mode = if step < 96 {
                        CaptureMode::Hold
                    } else {
                        CaptureMode::Locked
                    };
                    let idx = (step * phrases.len()) / 192;
                    let (committed, volatile, sent_words) = phrases[idx];
                    let partial = if committed.is_empty() {
                        volatile.to_string()
                    } else if volatile.is_empty() {
                        committed.to_string()
                    } else {
                        format!("{committed} {volatile}")
                    };
                    let flight_dur = compute_synced_flight_duration(db);
                    if step == 72 {
                        emit_text_flight(
                            hud_sink.as_ref(),
                            "Привет! Фраза".to_string(),
                            caret,
                            db,
                            flight_dur,
                        );
                    } else if step == 144 {
                        emit_text_flight(
                            hud_sink.as_ref(),
                            "улетает прямо к курсору".to_string(),
                            caret,
                            db,
                            flight_dur,
                        );
                    }
                    hud_sink.send(HudEvent::Listening {
                        mode,
                        level,
                        db,
                        bands,
                        partial,
                        committed: committed.to_string(),
                        volatile: volatile.to_string(),
                        sent_words,
                    });
                    thread::sleep(tick);
                }

                if aborted() {
                    return;
                }
                hud_sink.send(HudEvent::Processing {
                    partial: "Привет! Фраза набирается в пилюле. И красиво улетает прямо к курсору".to_string(),
                    committed: "Привет! Фраза набирается в пилюле. И красиво улетает прямо к курсору".to_string(),
                    volatile: String::new(),
                    sent_words: 10,
                });
                thread::sleep(Duration::from_millis(850));

                if aborted() {
                    return;
                }
                hud_sink.send(HudEvent::Done {
                    text: "Тест анимации завершён!".to_string(),
                });
                thread::sleep(Duration::from_millis(600));

                if !aborted() {
                    let cfg = config.read().expect("config lock poisoned").clone();
                    emit_resting_state(hud_sink.as_ref(), &cfg);
                }
            });
    }

    /// Dispatches a `HudCommand` from the HUD overlay or Settings window.
    pub fn handle_hud_command(&self, cmd: HudCommand) {
        match cmd {
            HudCommand::SetPosition { x, y } => {
                if let Err(e) = self.set_overlay_position(Some((x, y))) {
                    log::warn!("Failed to save overlay position: {e}");
                }
            }
            HudCommand::ResetPosition => {
                if let Err(e) = self.reset_overlay_position() {
                    log::warn!("Failed to reset overlay position: {e}");
                }
            }
            HudCommand::UpdateAppearance(appearance) => {
                if let Err(e) = self.update_appearance(appearance) {
                    log::warn!("Failed to update HUD appearance: {e}");
                }
            }
            HudCommand::SetInsertionMode(mode) => {
                if let Err(e) = self.set_insertion_mode(mode) {
                    log::warn!("Failed to update insertion mode: {e}");
                }
            }
            HudCommand::SetLangMode(mode) => {
                if let Err(e) = self.set_lang_mode(mode) {
                    log::warn!("Failed to update language mode: {e}");
                }
            }
            HudCommand::SetHotkey(kind) => {
                if let Err(e) = self.set_hotkey(kind) {
                    log::warn!("Failed to update hotkey: {e}");
                }
            }
            HudCommand::SetStripTrailingEllipsis(strip) => {
                if let Err(e) = self.set_strip_trailing_ellipsis(strip) {
                    log::warn!("Failed to update strip_trailing_ellipsis: {e}");
                }
            }
            HudCommand::SetStripTrailingPeriod(strip) => {
                if let Err(e) = self.set_strip_trailing_period(strip) {
                    log::warn!("Failed to update strip_trailing_period: {e}");
                }
            }
            HudCommand::SetShowLiveText(show) => {
                if let Err(e) = self.set_show_live_text(show) {
                    log::warn!("Failed to update show_live_text: {e}");
                }
            }
            HudCommand::SetSoundEnabled(enabled) => {
                if let Err(e) = self.set_sound_enabled(enabled) {
                    log::warn!("Failed to update sound setting: {e}");
                }
            }
            HudCommand::SetSoundPreset(preset) => {
                if let Err(e) = self.set_sound_preset(preset) {
                    log::warn!("Failed to update sound preset: {e}");
                }
            }
            HudCommand::SetSoundVolume(volume) => {
                if let Err(e) = self.set_sound_volume(volume) {
                    log::warn!("Failed to update sound volume: {e}");
                }
            }
            HudCommand::PreviewSound => {
                self.preview_sound();
            }
            HudCommand::SetAutostart(enabled) => {
                if let Err(e) = self.set_autostart(enabled) {
                    log::warn!("Failed to update autostart: {e}");
                    self.hud_sink.send(HudEvent::Error { message: e });
                }
            }
            HudCommand::SetPersistHistory(persist) => {
                if let Err(e) = self.set_persist_history(persist) {
                    log::warn!("Failed to update persist_history: {e}");
                    self.hud_sink.send(HudEvent::Error { message: e });
                }
            }
            HudCommand::CopyHistoryItem(id) => {
                if let Err(e) = self.copy_history_item(id) {
                    log::warn!("Failed to copy history item {id}: {e}");
                    self.hud_sink.send(HudEvent::Error { message: e });
                }
            }
            HudCommand::ClearHistory => {
                self.clear_history();
            }
            HudCommand::StartMicTest => {
                if let Err(e) = self.start_mic_test() {
                    log::warn!("Failed to start mic test: {e}");
                    self.hud_sink.send(HudEvent::Error { message: e });
                }
            }
            HudCommand::StopMicTest => {
                self.stop_mic_test();
            }
            HudCommand::OpenSettings => {
                if let Ok(guard) = self.callbacks.open_settings_cb.read() {
                    if let Some(cb) = guard.as_ref() {
                        cb();
                    }
                }
            }
            HudCommand::TestAnimation => {
                self.trigger_test_animation();
            }
            HudCommand::OpenDataDir => {
                let invoked = self
                    .callbacks
                    .open_data_dir_cb
                    .read()
                    .ok()
                    .and_then(|g| g.as_ref().map(|cb| cb()))
                    .is_some();
                if !invoked {
                    let dir = config::config_dir();
                    if let Err(e) = Command::new("explorer.exe").arg(&dir).spawn() {
                        log::warn!("Failed to open data directory {}: {e}", dir.display());
                    }
                }
            }
            HudCommand::OpenReplacementsFile => {
                let invoked = self
                    .callbacks
                    .open_replacements_cb
                    .read()
                    .ok()
                    .and_then(|g| g.as_ref().map(|cb| cb()))
                    .is_some();
                if !invoked {
                    let path = config::replacements_path();
                    if let Err(e) = replacements::ensure_template_exists(&path) {
                        log::warn!(
                            "Failed to ensure replacements template {}: {e}",
                            path.display()
                        );
                    }
                    if let Err(e) = Command::new("notepad.exe").arg(&path).spawn() {
                        log::warn!("Failed to open replacements file {}: {e}", path.display());
                    }
                }
            }
            HudCommand::OpenMascotsDir => {
                let invoked = self
                    .callbacks
                    .open_mascots_cb
                    .read()
                    .ok()
                    .and_then(|g| g.as_ref().map(|cb| cb()))
                    .is_some();
                if !invoked {
                    let dir = config::custom_mascots_dir();
                    if let Err(e) = std::fs::create_dir_all(&dir) {
                        log::warn!("Failed to create mascots directory {}: {e}", dir.display());
                    }
                    if let Err(e) = Command::new("explorer.exe").arg(&dir).spawn() {
                        log::warn!("Failed to open mascots directory {}: {e}", dir.display());
                    }
                }
            }
            HudCommand::RefreshCustomPacks => {}
            HudCommand::RequestExit => {
                if let Ok(guard) = self.callbacks.exit_cb.read() {
                    if let Some(cb) = guard.as_ref() {
                        cb();
                    }
                }
            }
            HudCommand::Cancel | HudCommand::StopAndPaste => {
                if let Ok(guard) = self.handles.lock() {
                    if let Some(h) = guard.as_ref() {
                        h.hotkey_service.request_reset();
                    }
                }
                let _ = self.msg_tx.send(CoreMsg::Hud(cmd));
            }
            HudCommand::StartLockedDictation => {
                let _ = self.msg_tx.send(CoreMsg::Hud(cmd));
            }
        }
    }

    /// Gracefully stops the global hotkey hook, hot-plug monitor, mic test, audio capture, and ASR worker thread.
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::AcqRel) {
            return;
        }
        self.demo_gen.fetch_add(1, Ordering::AcqRel);
        self.stop_mic_test();
        let handles = self.handles.lock().ok().and_then(|mut g| g.take());
        if let Some(mut h) = handles {
            if let Some(mut mon) = h.hotplug_monitor.take() {
                mon.shutdown();
            }
            h.hotkey_service.shutdown();
            let _ = self.msg_tx.send(CoreMsg::Shutdown);
            let _ = h.coordinator_thread.join();
            let _ = h.hotkey_fwd_thread.join();
            let _ = h.snapshot_fwd_thread.join();
        }
        self.hud_sink.send(HudEvent::Hidden);
    }

    fn update_config<F: FnOnce(&mut AppConfig)>(&self, f: F) -> Result<AppConfig, String> {
        let snapshot = {
            let mut guard = self.config.write().expect("config lock poisoned");
            f(&mut guard);
            guard.clone()
        };
        snapshot.save()?;
        if let Ok(guard) = self.callbacks.config_cb.read() {
            if let Some(cb) = guard.as_ref() {
                cb(snapshot.clone());
            }
        }
        Ok(snapshot)
    }
}

impl Drop for DictatorEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn emit_config_update(hud_sink: &dyn HudSink, cfg: &AppConfig) {
    hud_sink.send(HudEvent::ConfigUpdate {
        appearance: cfg.appearance.clone(),
        insertion_mode: cfg.insertion_mode,
        lang_mode: cfg.lang_mode,
        hotkey: cfg.hotkey,
        strip_trailing_ellipsis: cfg.strip_trailing_ellipsis,
        strip_trailing_period: cfg.strip_trailing_period,
        sound_enabled: cfg.sound_enabled,
        sound_preset: cfg.sound_preset,
        sound_volume: cfg.sound_volume,
        autostart: cfg.autostart,
        persist_history: cfg.persist_history,
        microphone: cfg.microphone.clone(),
        show_live_text: cfg.show_live_text,
    });
}

fn emit_resting_state(hud_sink: &dyn HudSink, cfg: &AppConfig) {
    if cfg.appearance.always_visible_idle {
        hud_sink.send(HudEvent::Idle);
    } else {
        hud_sink.send(HudEvent::Hidden);
    }
}

fn primary_screen_center() -> (i32, i32) {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        if w > 0 && h > 0 {
            (w / 2, h / 2)
        } else {
            (960, 540)
        }
    }
}

fn demo_wave_dbfs(time_s: f32) -> (f32, f32, [f32; NUM_BANDS]) {
    let phrase_len = 2.4f32;
    let spoken = 1.7f32;
    let phrase = (time_s / phrase_len).floor();
    let t = time_s - phrase * phrase_len;
    let demo_level = if t > spoken {
        0.04
    } else {
        let shape = (std::f32::consts::PI * t / spoken).sin().max(0.0).powf(0.4);
        let rate = std::f32::consts::TAU * (4.3 + 0.6 * (phrase * 1.7).sin());
        let syllable = 0.5 + 0.5 * (rate * t + phrase).sin();
        let stress = 0.75 + 0.25 * (std::f32::consts::TAU * 1.1 * t + 2.0 * phrase).sin();
        (0.08 + 0.82 * shape * syllable.powf(1.6) * stress).clamp(0.0, 1.0)
    };
    let db = -58.0 + 28.0 * demo_level;
    let mut bands = [0.0f32; NUM_BANDS];
    let phase = time_s * 11.5;
    for (i, slot) in bands.iter_mut().enumerate() {
        let env = 1.0 - ((i as f32 - 4.0).abs() * 0.11);
        let v = (0.35 + 0.60 * (phase + i as f32 * 0.65).sin().abs()) * env * (0.3 + 0.7 * demo_level);
        *slot = v.clamp(0.06, 0.96);
    }
    (demo_level.clamp(0.08, 0.95), db, bands)
}

fn start_lang_for(mode: LangMode, last_detected_lang: Option<&str>) -> String {
    match mode {
        LangMode::RuOnly => "ru".to_string(),
        LangMode::EnOnly => "en".to_string(),
        LangMode::RuEn => last_detected_lang
            .filter(|&l| l == "ru" || l == "en")
            .unwrap_or("ru")
            .to_string(),
    }
}

fn emit_status(cb: &Option<Arc<dyn Fn(EngineStatus) + Send + Sync>>, status: EngineStatus) {
    if let Some(f) = cb {
        f(status);
    }
}

fn history_snapshot(history: &Mutex<VecDeque<HistoryEntry>>) -> Vec<HistoryEntry> {
    history
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .cloned()
        .collect()
}

/// Builds the callback that saves a changed history (if enabled) and forwards it to the HUD and tray.
fn make_history_changed_cb(
    history: Arc<Mutex<VecDeque<HistoryEntry>>>,
    history_file: Arc<HistoryFile>,
    hud_sink: Arc<dyn HudSink>,
    callbacks: Arc<EngineCallbacks>,
) -> HistoryCb {
    Arc::new(move |entries| {
        if let Err(err) = history_file.sync(&history) {
            log::warn!("Failed to save dictation history: {err}");
        }
        hud_sink.send(HudEvent::HistoryUpdate {
            entries: entries.clone(),
        });
        if let Ok(guard) = callbacks.history_cb.read() {
            if let Some(cb) = guard.as_ref() {
                cb(entries);
            }
        }
    })
}

fn push_history_entry(
    history: &Mutex<VecDeque<HistoryEntry>>,
    next_id: &AtomicU64,
    text: &str,
    history_cb: Option<&HistoryCb>,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let timestamp_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let entry = HistoryEntry {
        id,
        text: trimmed.to_string(),
        timestamp_secs,
    };
    let snapshot: Vec<HistoryEntry> = {
        let mut guard = history.lock().unwrap_or_else(|p| p.into_inner());
        guard.push_front(entry);
        while guard.len() > MAX_HISTORY_ITEMS {
            guard.pop_back();
        }
        guard.iter().cloned().collect()
    };
    if let Some(cb) = history_cb {
        cb(snapshot);
    }
}

/// Splits text into word pieces preserving leading whitespace on each word.
fn split_flight_pieces(text: &str) -> Vec<String> {
    let mut pieces: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if in_word {
                pieces.push(std::mem::take(&mut current));
                in_word = false;
            }
            current.push(ch);
        } else {
            in_word = true;
            current.push(ch);
        }
    }
    if !current.is_empty() {
        if in_word || pieces.is_empty() {
            pieces.push(current);
        } else if let Some(last) = pieces.last_mut() {
            last.push_str(&current);
        }
    }
    pieces
}

/// Computes synchronized flight duration (`0.24..=0.38` s) from speech loudness.
fn compute_synced_flight_duration(dbfs: f32) -> f32 {
    let intensity = ((dbfs + 50.0) / 35.0).clamp(0.0, 1.0) * 0.8 + 0.12;
    (0.38 - 0.12 * intensity).clamp(0.24, 0.38)
}

fn emit_text_flight(
    hud_sink: &dyn HudSink,
    text: String,
    caret: caret::CaretRect,
    dbfs: f32,
    duration_s: f32,
) {
    hud_sink.send(HudEvent::TextFlight {
        text,
        target_x: caret.x,
        target_y: caret.y,
        caret_height: Some(caret.height),
        dbfs: Some(dbfs),
        duration_s: Some(duration_s),
        target_bounds: caret.bounds,
        caret_exact: Some(caret.exact),
    });
}

struct ScheduledPiece {
    target_hwnd: isize,
    text: String,
    due_at: Instant,
    generation: u64,
}

struct TypistState {
    queue: VecDeque<ScheduledPiece>,
    generation: u64,
    busy_until_idle: bool,
    shutdown: bool,
}

type PieceSenderFn = Box<dyn Fn(isize, &str) -> LiveInjectResult + Send + Sync>;

/// Delays keystroke injection so each word hits the editor when its visual sprite strikes the caret.
struct ScheduledTypist {
    inner: Arc<(Mutex<TypistState>, Condvar)>,
    focus_lost: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ScheduledTypist {
    fn new() -> Self {
        Self::with_sender(Box::new(live_inject::send_unicode_to_hwnd))
    }

    fn with_sender(sender: PieceSenderFn) -> Self {
        let inner = Arc::new((
            Mutex::new(TypistState {
                queue: VecDeque::new(),
                generation: 0,
                busy_until_idle: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let focus_lost = Arc::new(AtomicBool::new(false));

        let inner_bg = Arc::clone(&inner);
        let focus_lost_bg = Arc::clone(&focus_lost);
        let worker = thread::Builder::new()
            .name("dictator-typist".to_string())
            .spawn(move || {
                let (lock, cv) = &*inner_bg;
                loop {
                    let item = {
                        let mut state = lock.lock().expect("typist mutex poisoned");
                        loop {
                            if state.shutdown {
                                state.queue.clear();
                                state.busy_until_idle = false;
                                cv.notify_all();
                                return;
                            }
                            let Some(front) = state.queue.front() else {
                                state.busy_until_idle = false;
                                cv.notify_all();
                                state = cv.wait(state).expect("typist condvar wait failed");
                                continue;
                            };
                            let now = Instant::now();
                            if front.due_at > now {
                                let wait_dur = front.due_at - now;
                                let (next_state, _) = cv
                                    .wait_timeout(state, wait_dur)
                                    .expect("typist condvar timed wait failed");
                                state = next_state;
                                continue;
                            }
                            let item = state.queue.pop_front().expect("checked front");
                            state.busy_until_idle = true;
                            break item;
                        }
                    };

                    let res = sender(item.target_hwnd, &item.text);
                    match res {
                        LiveInjectResult::FocusLost => {
                            let mut state = lock.lock().expect("typist mutex poisoned");
                            if state.generation == item.generation {
                                focus_lost_bg.store(true, Ordering::Release);
                                state.queue.clear();
                            }
                        }
                        LiveInjectResult::Error(err) => {
                            log::warn!("ScheduledTypist SendInput error: {err}");
                        }
                        LiveInjectResult::Applied { .. }
                        | LiveInjectResult::NoOp
                        | LiveInjectResult::Elevated => {}
                    }
                }
            })
            .ok();

        Self {
            inner,
            focus_lost,
            worker,
        }
    }

    fn enqueue_pieces(&self, target_hwnd: isize, pieces: &[String], duration_s: f32) {
        if pieces.is_empty() {
            return;
        }
        let now = Instant::now();
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().expect("typist mutex poisoned");
        if state.shutdown {
            return;
        }
        let gen = state.generation;
        for (i, piece) in pieces.iter().enumerate() {
            let delay_s = (duration_s * 0.92 + 0.04 * (i.min(7) as f32)).max(0.01);
            state.queue.push_back(ScheduledPiece {
                target_hwnd,
                text: piece.clone(),
                due_at: now + Duration::from_secs_f32(delay_s),
                generation: gen,
            });
        }
        cv.notify_all();
    }

    fn cancel(&self) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().expect("typist mutex poisoned");
        state.generation = state.generation.wrapping_add(1);
        state.queue.clear();
        self.focus_lost.store(false, Ordering::Release);
        cv.notify_all();
    }

    fn drain(&self) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().expect("typist mutex poisoned");
        while (!state.queue.is_empty() || state.busy_until_idle) && !state.shutdown {
            state = cv.wait(state).expect("typist drain wait failed");
        }
    }

    fn is_focus_lost(&self) -> bool {
        self.focus_lost.load(Ordering::Acquire)
    }

    fn take_focus_lost(&self) -> bool {
        self.focus_lost.swap(false, Ordering::AcqRel)
    }

    fn shutdown(&mut self) {
        let (lock, cv) = &*self.inner;
        {
            let mut state = lock.lock().expect("typist mutex poisoned");
            state.shutdown = true;
            state.queue.clear();
            cv.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ScheduledTypist {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn maybe_emit_flight(
    hud_sink: &dyn HudSink,
    flight_enabled: bool,
    target_hwnd: isize,
    typed_suffix: &str,
    last_flight_at: &mut Option<Instant>,
    force: bool,
    dbfs: f32,
) {
    if !flight_enabled {
        return;
    }
    let trimmed = typed_suffix.trim();
    if trimmed.is_empty() {
        return;
    }
    if !force {
        if let Some(last) = *last_flight_at {
            if last.elapsed() < FLIGHT_THROTTLE {
                return;
            }
        }
    }
    if let Some(caret) = caret::detect_caret_rect(target_hwnd) {
        let dur = compute_synced_flight_duration(dbfs);
        emit_text_flight(hud_sink, trimmed.to_string(), caret, dbfs, dur);
        *last_flight_at = Some(Instant::now());
    }
}

fn stop_active_mic_test(mic_monitor: &Mutex<Option<MicLevelMonitor>>, hud_sink: &dyn HudSink) {
    let stopped = {
        let mut guard = mic_monitor.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut mon) = guard.take() {
            mon.stop();
            true
        } else {
            false
        }
    };
    if stopped {
        hud_sink.send(HudEvent::MicTestLevel {
            active: false,
            level: 0.0,
            db: -80.0,
        });
    }
}

fn emit_listening_event(
    hud_sink: &dyn HudSink,
    mode: CaptureMode,
    metrics: AudioMetrics,
    snap: &AsrSnapshot,
    sent_words: usize,
) {
    hud_sink.send(HudEvent::Listening {
        mode,
        level: metrics.level,
        db: metrics.db,
        bands: metrics.bands,
        partial: snap.full_text.clone(),
        committed: snap.committed.clone(),
        volatile: snap.volatile.clone(),
        sent_words,
    });
}

fn maybe_strip_live_trailing_period(text: &str, strip: bool) -> String {
    if strip {
        asr::strip_trailing_period(text)
    } else {
        text.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_live_snapshot(
    cfg: &AppConfig,
    inj: &mut LiveInjector,
    snap: &AsrSnapshot,
    stable_words: &mut StableWords,
    monotonic: &mut MonotonicLiveTyping,
    hud_sink: &dyn HudSink,
    target_hwnd: isize,
    last_flight_at: &mut Option<Instant>,
    force_inline: bool,
    dbfs: f32,
    typist: &ScheduledTypist,
) {
    if !inj.is_confirmed() {
        return;
    }
    match cfg.insertion_mode {
        InsertionMode::LiveStable => {
            if !snap.decided {
                return;
            }
            let typeable = stable_words.typeable(&snap.committed, &snap.volatile);
            let effective = maybe_strip_live_trailing_period(&typeable, cfg.strip_trailing_period);
            if let Some(chunk) = monotonic.chunk(&effective) {
                apply_monotonic_chunk(
                    inj,
                    monotonic,
                    &chunk,
                    cfg,
                    hud_sink,
                    target_hwnd,
                    last_flight_at,
                    false,
                    dbfs,
                    typist,
                );
            }
        }
        InsertionMode::BubblePhrases => {
            if !snap.decided || snap.committed.is_empty() {
                return;
            }
            let effective =
                maybe_strip_live_trailing_period(&snap.committed, cfg.strip_trailing_period);
            if let Some(chunk) = monotonic.chunk(&effective) {
                apply_monotonic_chunk(
                    inj,
                    monotonic,
                    &chunk,
                    cfg,
                    hud_sink,
                    target_hwnd,
                    last_flight_at,
                    true,
                    dbfs,
                    typist,
                );
            }
        }
        InsertionMode::LiveInline => {
            let effective =
                maybe_strip_live_trailing_period(&snap.live_stable, cfg.strip_trailing_period);
            if let LiveInjectResult::Applied { typed_suffix } =
                inj.apply_diff_bounded(&effective, usize::MAX, force_inline)
            {
                maybe_emit_flight(
                    hud_sink,
                    cfg.appearance.flight_animation,
                    target_hwnd,
                    &typed_suffix,
                    last_flight_at,
                    force_inline,
                    dbfs,
                );
            }
        }
        InsertionMode::ClipboardPaste => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_monotonic_chunk(
    inj: &mut LiveInjector,
    monotonic: &mut MonotonicLiveTyping,
    chunk: &str,
    cfg: &AppConfig,
    hud_sink: &dyn HudSink,
    target_hwnd: isize,
    last_flight_at: &mut Option<Instant>,
    force_flight: bool,
    dbfs: f32,
    typist: &ScheduledTypist,
) {
    if cfg.appearance.flight_animation
        && !inj.is_elevated()
        && !inj.is_aborted()
        && !typist.is_focus_lost()
        && target_hwnd != 0
        && paste::inspect_foreground_window().hwnd == target_hwnd
    {
        let pieces = split_flight_pieces(chunk);
        if pieces.is_empty() {
            return;
        }
        if let Some(caret) = caret::detect_caret_rect(target_hwnd) {
            let dur = compute_synced_flight_duration(dbfs);
            emit_text_flight(hud_sink, chunk.to_string(), caret, dbfs, dur);
            *last_flight_at = Some(Instant::now());
            typist.enqueue_pieces(target_hwnd, &pieces, dur);
            return;
        }
    }

    if typist.is_focus_lost() {
        monotonic.halt();
        return;
    }

    match inj.append_text(chunk, true) {
        LiveInjectResult::Applied { typed_suffix } => {
            maybe_emit_flight(
                hud_sink,
                cfg.appearance.flight_animation,
                target_hwnd,
                &typed_suffix,
                last_flight_at,
                force_flight,
                dbfs,
            );
        }
        LiveInjectResult::FocusLost | LiveInjectResult::Elevated => {
            monotonic.halt();
        }
        LiveInjectResult::NoOp | LiveInjectResult::Error(_) => {}
    }
}

fn start_recorder_stream(
    preferred_mic: Option<&str>,
    asr: &AsrEngine,
    msg_tx: &Sender<CoreMsg>,
    stream_gen_counter: &mut u64,
) -> Result<(AudioRecorder, u64), String> {
    *stream_gen_counter += 1;
    let gen = *stream_gen_counter;
    let tx_for_metrics = msg_tx.clone();
    let metrics_cb: Arc<dyn Fn(AudioMetrics) + Send + Sync> = Arc::new(move |m| {
        let _ = tx_for_metrics.send(CoreMsg::Metrics(m));
    });
    let tx_for_lost = msg_tx.clone();
    let on_stream_lost: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = tx_for_lost.send(CoreMsg::AudioStreamLost(gen));
    });
    let rec = AudioRecorder::start(preferred_mic, asr.command_sender(), metrics_cb, on_stream_lost)?;
    Ok((rec, gen))
}

#[allow(clippy::too_many_arguments)]
fn begin_capture(
    mode: CaptureMode,
    confirm_immediately: bool,
    asr: &AsrEngine,
    config: &Arc<RwLock<AppConfig>>,
    replacements: &mut ReplacementEngine,
    msg_tx: &Sender<CoreMsg>,
    chime: &ChimePlayer,
    hud_sink: &dyn HudSink,
    status_cb: &Option<Arc<dyn Fn(EngineStatus) + Send + Sync>>,
    mic_monitor: &Mutex<Option<MicLevelMonitor>>,
    demo_gen: &AtomicU64,
    stream_gen_counter: &mut u64,
) -> Option<(AudioRecorder, Option<LiveInjector>, isize, u64)> {
    demo_gen.fetch_add(1, Ordering::AcqRel);
    stop_active_mic_test(mic_monitor, hud_sink);
    replacements.reload_if_needed();

    let fg = paste::inspect_foreground_window();
    let cfg = config.read().expect("config lock poisoned").clone();

    let live_injector = if cfg.insertion_mode != InsertionMode::ClipboardPaste {
        let mut inj = LiveInjector::new(fg.hwnd, fg.is_elevated);
        if confirm_immediately {
            inj.confirm();
        }
        Some(inj)
    } else {
        None
    };

    let langs = cfg.lang_mode.as_langs();
    let start_lang = start_lang_for(cfg.lang_mode, cfg.last_detected_lang.as_deref());
    asr.start(
        langs,
        start_lang,
        cfg.beam_size,
        cfg.strip_trailing_ellipsis,
        cfg.strip_trailing_period,
        replacements.clone(),
    );

    match start_recorder_stream(
        cfg.microphone.as_deref(),
        asr,
        msg_tx,
        stream_gen_counter,
    ) {
        Ok((rec, gen)) => {
            chime.play(ChimeKind::Start);
            let status = match mode {
                CaptureMode::Hold => EngineStatus::ListeningHold,
                CaptureMode::Locked => EngineStatus::ListeningLocked,
            };
            emit_status(status_cb, status);
            hud_sink.send(HudEvent::Listening {
                mode,
                level: 0.0,
                db: -120.0,
                bands: [0.0; NUM_BANDS],
                partial: String::new(),
                committed: String::new(),
                volatile: String::new(),
                sent_words: 0,
            });
            Some((rec, live_injector, fg.hwnd, gen))
        }
        Err(err) => {
            asr.cancel();
            emit_status(status_cb, EngineStatus::Error);
            hud_sink.send(HudEvent::Error { message: err });
            emit_status(status_cb, EngineStatus::Idle);
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_coordinator(
    msg_rx: mpsc::Receiver<CoreMsg>,
    msg_tx: Sender<CoreMsg>,
    mut asr: AsrEngine,
    config: Arc<RwLock<AppConfig>>,
    chime: Arc<ChimePlayer>,
    hud_sink: Arc<dyn HudSink>,
    status_cb: Option<Arc<dyn Fn(EngineStatus) + Send + Sync>>,
    callbacks: Arc<EngineCallbacks>,
    history: Arc<Mutex<VecDeque<HistoryEntry>>>,
    next_history_id: Arc<AtomicU64>,
    history_changed: HistoryCb,
    mic_monitor: Arc<Mutex<Option<MicLevelMonitor>>>,
    hotkey_reset_flag: Arc<AtomicBool>,
    is_dictating: Arc<AtomicBool>,
    demo_gen: Arc<AtomicU64>,
    mut replacements: ReplacementEngine,
) {
    let mut state = DictationState::Idle;
    let mut recorder: Option<AudioRecorder> = None;
    let mut stream_gen_counter: u64 = 0;
    let mut active_stream_gen: u64 = 0;
    let mut latest_snapshot = AsrSnapshot::default();
    let mut latest_metrics = AudioMetrics::default();
    let mut live_injector: Option<LiveInjector> = None;
    let mut stable_words = StableWords::new();
    let mut monotonic_typing = MonotonicLiveTyping::new(None);
    let mut last_continuation: Option<(isize, String)> = None;
    let mut target_hwnd: isize = 0;
    let mut last_flight_at: Option<Instant> = None;
    let mut typist = ScheduledTypist::new();

    while let Ok(msg) = msg_rx.recv() {
        // Honor asynchronous hotkey reset requests from stream-loss recovery if needed.
        let _ = hotkey_reset_flag.load(Ordering::Relaxed);

        match msg {
            CoreMsg::Shutdown => {
                typist.cancel();
                if let Some(mut rec) = recorder.take() {
                    rec.stop(false);
                }
                drop(live_injector.take());
                is_dictating.store(false, Ordering::Release);
                asr.cancel();
                asr.shutdown();
                typist.shutdown();
                break;
            }

            CoreMsg::SyncIdleVisibility => {
                if state == DictationState::Idle {
                    let cfg = config.read().expect("config lock poisoned").clone();
                    emit_resting_state(hud_sink.as_ref(), &cfg);
                }
            }

            CoreMsg::MicrophonesChanged => {
                let devs = audio::list_input_devices();
                if let Ok(guard) = callbacks.microphones_cb.read() {
                    if let Some(cb) = guard.as_ref() {
                        cb(devs);
                    }
                }
            }

            CoreMsg::AudioStreamLost(gen) => {
                if gen != active_stream_gen {
                    continue;
                }
                let DictationState::Listening(_mode) = state else {
                    continue;
                };
                log::warn!("Audio input stream lost mid-dictation; attempting seamless reopen on default input device");
                if let Some(mut rec) = recorder.take() {
                    rec.stop(false);
                }
                match start_recorder_stream(None, &asr, &msg_tx, &mut stream_gen_counter) {
                    Ok((new_rec, new_gen)) => {
                        recorder = Some(new_rec);
                        active_stream_gen = new_gen;
                        log::info!("Recovered mid-dictation audio stream on default device");
                    }
                    Err(err) => {
                        log::error!("Failed to recover lost audio stream: {err}");
                        typist.cancel();
                        asr.cancel();
                        let cfg = config.read().expect("config lock poisoned").clone();
                        if cfg.insertion_mode == InsertionMode::LiveInline {
                            if let Some(mut inj) = live_injector.take() {
                                inj.rollback_on_cancel();
                            }
                        } else {
                            live_injector = None;
                        }
                        stable_words.reset();
                        monotonic_typing = MonotonicLiveTyping::new(None);
                        last_continuation = None;
                        state = DictationState::Idle;
                        is_dictating.store(false, Ordering::Release);
                        latest_snapshot = AsrSnapshot::default();
                        latest_metrics = AudioMetrics::default();
                        last_flight_at = None;
                        hotkey_reset_flag.store(true, Ordering::Release);
                        emit_status(&status_cb, EngineStatus::Error);
                        hud_sink.send(HudEvent::Error { message: err });
                        emit_status(&status_cb, EngineStatus::Idle);
                    }
                }
            }

            CoreMsg::Snapshot(snap) => {
                latest_snapshot = snap;
                if let DictationState::Listening(mode) = state {
                    let cfg = config.read().expect("config lock poisoned").clone();
                    if let Some(inj) = live_injector.as_mut() {
                        dispatch_live_snapshot(
                            &cfg,
                            inj,
                            &latest_snapshot,
                            &mut stable_words,
                            &mut monotonic_typing,
                            hud_sink.as_ref(),
                            target_hwnd,
                            &mut last_flight_at,
                            false,
                            latest_metrics.db,
                            &typist,
                        );
                    }
                    emit_listening_event(
                        hud_sink.as_ref(),
                        mode,
                        latest_metrics,
                        &latest_snapshot,
                        monotonic_typing.sent_words(),
                    );
                }
            }

            CoreMsg::Metrics(metrics) => {
                latest_metrics = metrics;
                if let DictationState::Listening(mode) = state {
                    emit_listening_event(
                        hud_sink.as_ref(),
                        mode,
                        latest_metrics,
                        &latest_snapshot,
                        monotonic_typing.sent_words(),
                    );
                }
            }

            CoreMsg::Hotkey(HotkeyAction::ReleaseAltGrLCtrl) => {}

            CoreMsg::Hotkey(HotkeyAction::StartHold) => {
                if state != DictationState::Idle {
                    continue;
                }
                typist.cancel();
                if let Some((rec, inj, hwnd, gen)) = begin_capture(
                    CaptureMode::Hold,
                    false,
                    &asr,
                    &config,
                    &mut replacements,
                    &msg_tx,
                    &chime,
                    hud_sink.as_ref(),
                    &status_cb,
                    &mic_monitor,
                    &demo_gen,
                    &mut stream_gen_counter,
                ) {
                    recorder = Some(rec);
                    active_stream_gen = gen;
                    live_injector = inj;
                    target_hwnd = hwnd;
                    stable_words.reset();
                    let prev = last_continuation
                        .as_ref()
                        .filter(|(h, _)| *h == hwnd)
                        .map(|(_, t)| t.clone());
                    monotonic_typing = MonotonicLiveTyping::new(prev);
                    state = DictationState::Listening(CaptureMode::Hold);
                    is_dictating.store(true, Ordering::Release);
                    latest_snapshot = AsrSnapshot::default();
                    latest_metrics = AudioMetrics::default();
                    last_flight_at = None;
                }
            }

            CoreMsg::Hotkey(HotkeyAction::ConfirmHold) => {
                if state == DictationState::Listening(CaptureMode::Hold) {
                    confirm_live_injector(
                        &mut live_injector,
                        &latest_snapshot,
                        &config,
                        &mut stable_words,
                        &mut monotonic_typing,
                        hud_sink.as_ref(),
                        target_hwnd,
                        &mut last_flight_at,
                        latest_metrics.db,
                        &typist,
                    );
                }
            }

            CoreMsg::Hotkey(HotkeyAction::PromoteToLocked) => {
                if state == DictationState::Listening(CaptureMode::Hold) {
                    state = DictationState::Listening(CaptureMode::Locked);
                    confirm_live_injector(
                        &mut live_injector,
                        &latest_snapshot,
                        &config,
                        &mut stable_words,
                        &mut monotonic_typing,
                        hud_sink.as_ref(),
                        target_hwnd,
                        &mut last_flight_at,
                        latest_metrics.db,
                        &typist,
                    );
                    emit_status(&status_cb, EngineStatus::ListeningLocked);
                    emit_listening_event(
                        hud_sink.as_ref(),
                        CaptureMode::Locked,
                        latest_metrics,
                        &latest_snapshot,
                        monotonic_typing.sent_words(),
                    );
                }
            }

            CoreMsg::Hud(HudCommand::StartLockedDictation) => {
                if state != DictationState::Idle {
                    continue;
                }
                typist.cancel();
                if let Some((rec, inj, hwnd, gen)) = begin_capture(
                    CaptureMode::Locked,
                    true,
                    &asr,
                    &config,
                    &mut replacements,
                    &msg_tx,
                    &chime,
                    hud_sink.as_ref(),
                    &status_cb,
                    &mic_monitor,
                    &demo_gen,
                    &mut stream_gen_counter,
                ) {
                    recorder = Some(rec);
                    active_stream_gen = gen;
                    live_injector = inj;
                    target_hwnd = hwnd;
                    stable_words.reset();
                    let prev = last_continuation
                        .as_ref()
                        .filter(|(h, _)| *h == hwnd)
                        .map(|(_, t)| t.clone());
                    monotonic_typing = MonotonicLiveTyping::new(prev);
                    state = DictationState::Listening(CaptureMode::Locked);
                    is_dictating.store(true, Ordering::Release);
                    latest_snapshot = AsrSnapshot::default();
                    latest_metrics = AudioMetrics::default();
                    last_flight_at = None;
                }
            }

            CoreMsg::Hotkey(HotkeyAction::Cancel { silent }) => {
                if matches!(state, DictationState::Listening(_)) {
                    typist.cancel();
                    if let Some(mut rec) = recorder.take() {
                        rec.stop(false);
                    }
                    asr.cancel();
                    let cfg = config.read().expect("config lock poisoned").clone();
                    if !silent && cfg.insertion_mode == InsertionMode::LiveInline {
                        if let Some(mut inj) = live_injector.take() {
                            inj.rollback_on_cancel();
                        }
                    } else {
                        live_injector = None;
                    }
                    stable_words.reset();
                    monotonic_typing = MonotonicLiveTyping::new(None);
                    last_continuation = None;
                    state = DictationState::Idle;
                    is_dictating.store(false, Ordering::Release);
                    latest_snapshot = AsrSnapshot::default();
                    latest_metrics = AudioMetrics::default();
                    last_flight_at = None;
                    emit_status(&status_cb, EngineStatus::Idle);
                    if silent {
                        emit_resting_state(hud_sink.as_ref(), &cfg);
                    } else {
                        chime.play(ChimeKind::Cancel);
                        hud_sink.send(HudEvent::Cancelled);
                    }
                }
            }

            CoreMsg::Hud(HudCommand::Cancel) => {
                if matches!(state, DictationState::Listening(_)) {
                    typist.cancel();
                    if let Some(mut rec) = recorder.take() {
                        rec.stop(false);
                    }
                    asr.cancel();
                    let cfg = config.read().expect("config lock poisoned").clone();
                    if cfg.insertion_mode == InsertionMode::LiveInline {
                        if let Some(mut inj) = live_injector.take() {
                            inj.rollback_on_cancel();
                        }
                    } else {
                        live_injector = None;
                    }
                    stable_words.reset();
                    monotonic_typing = MonotonicLiveTyping::new(None);
                    last_continuation = None;
                    state = DictationState::Idle;
                    is_dictating.store(false, Ordering::Release);
                    latest_snapshot = AsrSnapshot::default();
                    latest_metrics = AudioMetrics::default();
                    last_flight_at = None;
                    emit_status(&status_cb, EngineStatus::Idle);
                    chime.play(ChimeKind::Cancel);
                    hud_sink.send(HudEvent::Cancelled);
                }
            }

            CoreMsg::Hotkey(HotkeyAction::Finish) | CoreMsg::Hud(HudCommand::StopAndPaste) => {
                if !matches!(state, DictationState::Listening(_)) {
                    continue;
                }
                let captured_ms = if let Some(mut rec) = recorder.take() {
                    rec.stop(true)
                } else {
                    0
                };

                let cfg = config.read().expect("config lock poisoned").clone();
                if captured_ms < cfg.min_duration_ms {
                    typist.cancel();
                    asr.cancel();
                    if cfg.insertion_mode == InsertionMode::LiveInline {
                        if let Some(mut inj) = live_injector.take() {
                            inj.rollback_on_cancel();
                        }
                    } else {
                        live_injector = None;
                    }
                    stable_words.reset();
                    monotonic_typing = MonotonicLiveTyping::new(None);
                    state = DictationState::Idle;
                    is_dictating.store(false, Ordering::Release);
                    latest_snapshot = AsrSnapshot::default();
                    latest_metrics = AudioMetrics::default();
                    last_flight_at = None;
                    emit_status(&status_cb, EngineStatus::Idle);
                    emit_resting_state(hud_sink.as_ref(), &cfg);
                    continue;
                }

                emit_status(&status_cb, EngineStatus::Processing);
                chime.play(ChimeKind::Stop);
                hud_sink.send(HudEvent::Processing {
                    partial: latest_snapshot.full_text.clone(),
                    committed: latest_snapshot.committed.clone(),
                    volatile: latest_snapshot.volatile.clone(),
                    sent_words: monotonic_typing.sent_words(),
                });

                let hist_cb = Some(&history_changed);

                match asr.finish_with_lang(cfg.strip_trailing_ellipsis, cfg.strip_trailing_period) {
                    Ok((final_text, detected_lang)) => {
                        if !final_text.trim().is_empty() {
                            if let Some(lang) = detected_lang.filter(|l| l == "ru" || l == "en") {
                                let should_update = cfg.last_detected_lang.as_deref() != Some(&lang);
                                if should_update {
                                    if let Ok(mut guard) = config.write() {
                                        guard.last_detected_lang = Some(lang);
                                        if let Err(err) = guard.save() {
                                            log::warn!("Failed to persist last_detected_lang: {err}");
                                        }
                                    }
                                }
                            }
                        }

                        if final_text.trim().is_empty() {
                            typist.cancel();
                            if cfg.insertion_mode == InsertionMode::LiveInline {
                                if let Some(mut inj) = live_injector.take() {
                                    inj.rollback_on_cancel();
                                }
                            } else {
                                live_injector = None;
                            }
                            emit_resting_state(hud_sink.as_ref(), &cfg);
                        } else if matches!(
                            cfg.insertion_mode,
                            InsertionMode::LiveStable | InsertionMode::BubblePhrases
                        ) {
                            let mut inj = live_injector.take().unwrap_or_else(|| {
                                let fg = paste::inspect_foreground_window();
                                LiveInjector::new(fg.hwnd, fg.is_elevated)
                            });
                            inj.confirm();
                            typist.drain();
                            let typist_lost_focus = typist.take_focus_lost();
                            if typist_lost_focus {
                                monotonic_typing.halt();
                            }
                            let had_typed_before = !monotonic_typing.typed().is_empty();
                            let rest = monotonic_typing.remainder(&final_text);
                            if rest.trim().is_empty() && !typist_lost_focus {
                                last_continuation =
                                    Some((target_hwnd, monotonic_typing.typed().to_string()));
                                push_history_entry(
                                    &history,
                                    &next_history_id,
                                    &final_text,
                                    hist_cb,
                                );
                                hud_sink.send(HudEvent::Done { text: final_text });
                            } else if typist_lost_focus {
                                push_history_entry(
                                    &history,
                                    &next_history_id,
                                    &final_text,
                                    hist_cb,
                                );
                                emit_clipboard_fallback(
                                    hud_sink.as_ref(),
                                    &status_cb,
                                    final_text,
                                    "Window changed during flight typing".to_string(),
                                );
                            } else if MonotonicLiveTyping::should_paste(&rest) {
                                let fg_now = paste::inspect_foreground_window();
                                if inj.is_aborted()
                                    || inj.is_elevated()
                                    || (target_hwnd != 0 && fg_now.hwnd != target_hwnd)
                                {
                                    let fallback = if had_typed_before {
                                        rest.trim().to_string()
                                    } else {
                                        final_text.clone()
                                    };
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    emit_clipboard_fallback(
                                        hud_sink.as_ref(),
                                        &status_cb,
                                        fallback,
                                        "Focus changed or elevated".to_string(),
                                    );
                                } else {
                                    let rest_pieces = split_flight_pieces(&rest).len().min(8);
                                    if cfg.appearance.flight_animation && rest_pieces > 0 {
                                        if let Some(caret) = caret::detect_caret_rect(target_hwnd) {
                                            let dur =
                                                compute_synced_flight_duration(latest_metrics.db);
                                            emit_text_flight(
                                                hud_sink.as_ref(),
                                                rest.trim().to_string(),
                                                caret,
                                                latest_metrics.db,
                                                dur,
                                            );
                                            let wait_s = (dur * 0.92
                                                + 0.04 * (rest_pieces.saturating_sub(1) as f32))
                                                .min(0.45);
                                            thread::sleep(Duration::from_secs_f32(wait_s));
                                        }
                                    }
                                    match paste::insert_text(&rest) {
                                        PasteOutcome::Pasted => {
                                            last_continuation = Some((
                                                target_hwnd,
                                                monotonic_typing.typed().to_string(),
                                            ));
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            hud_sink.send(HudEvent::Done { text: final_text });
                                        }
                                        PasteOutcome::CopiedElevatedFallback => {
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            hud_sink.send(HudEvent::CopiedFallback {
                                                text: final_text,
                                                reason: "Elevated window".to_string(),
                                            });
                                        }
                                        PasteOutcome::SkippedEmpty => {
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            hud_sink.send(HudEvent::Done { text: final_text });
                                        }
                                        PasteOutcome::Error(err) => {
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            emit_clipboard_fallback(
                                                hud_sink.as_ref(),
                                                &status_cb,
                                                final_text,
                                                err,
                                            );
                                        }
                                    }
                                }
                            } else {
                                let fg_now = paste::inspect_foreground_window();
                                let tail_pieces = split_flight_pieces(&rest);
                                let used_synced_flight = if cfg.appearance.flight_animation
                                    && !inj.is_elevated()
                                    && !inj.is_aborted()
                                    && target_hwnd != 0
                                    && fg_now.hwnd == target_hwnd
                                    && !tail_pieces.is_empty()
                                {
                                    if let Some(caret) = caret::detect_caret_rect(target_hwnd) {
                                        let dur = compute_synced_flight_duration(latest_metrics.db);
                                        emit_text_flight(
                                            hud_sink.as_ref(),
                                            rest.clone(),
                                            caret,
                                            latest_metrics.db,
                                            dur,
                                        );
                                        typist.enqueue_pieces(target_hwnd, &tail_pieces, dur);
                                        typist.drain();
                                        if typist.take_focus_lost() {
                                            let reason = "Window changed or unavailable".to_string();
                                            let fallback = if had_typed_before {
                                                rest.trim().to_string()
                                            } else {
                                                final_text.clone()
                                            };
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            emit_clipboard_fallback(
                                                hud_sink.as_ref(),
                                                &status_cb,
                                                fallback,
                                                reason,
                                            );
                                        } else {
                                            last_continuation = Some((
                                                target_hwnd,
                                                monotonic_typing.typed().to_string(),
                                            ));
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            hud_sink.send(HudEvent::Done { text: final_text.clone() });
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };

                                if !used_synced_flight {
                                    match inj.append_text(&rest, true) {
                                        LiveInjectResult::Applied { typed_suffix } => {
                                            last_continuation = Some((
                                                target_hwnd,
                                                monotonic_typing.typed().to_string(),
                                            ));
                                            maybe_emit_flight(
                                                hud_sink.as_ref(),
                                                cfg.appearance.flight_animation,
                                                target_hwnd,
                                                &typed_suffix,
                                                &mut last_flight_at,
                                                true,
                                                latest_metrics.db,
                                            );
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            hud_sink.send(HudEvent::Done { text: final_text });
                                        }
                                        LiveInjectResult::NoOp => {
                                            last_continuation = Some((
                                                target_hwnd,
                                                monotonic_typing.typed().to_string(),
                                            ));
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            hud_sink.send(HudEvent::Done { text: final_text });
                                        }
                                        LiveInjectResult::Elevated
                                        | LiveInjectResult::FocusLost
                                        | LiveInjectResult::Error(_) => {
                                            let reason = "Window changed or unavailable".to_string();
                                            let fallback = if had_typed_before {
                                                rest.trim().to_string()
                                            } else {
                                                final_text.clone()
                                            };
                                            push_history_entry(
                                                &history,
                                                &next_history_id,
                                                &final_text,
                                                hist_cb,
                                            );
                                            emit_clipboard_fallback(
                                                hud_sink.as_ref(),
                                                &status_cb,
                                                fallback,
                                                reason,
                                            );
                                        }
                                    }
                                }
                            }
                        } else if cfg.insertion_mode == InsertionMode::LiveInline {
                            let mut inj = live_injector.take().unwrap_or_else(|| {
                                let fg = paste::inspect_foreground_window();
                                LiveInjector::new(fg.hwnd, fg.is_elevated)
                            });
                            inj.confirm();
                            match inj.apply_diff_bounded(&final_text, usize::MAX, true) {
                                LiveInjectResult::Applied { typed_suffix } => {
                                    last_continuation =
                                        Some((target_hwnd, final_text.clone()));
                                    maybe_emit_flight(
                                        hud_sink.as_ref(),
                                        cfg.appearance.flight_animation,
                                        target_hwnd,
                                        &typed_suffix,
                                        &mut last_flight_at,
                                        true,
                                        latest_metrics.db,
                                    );
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    hud_sink.send(HudEvent::Done { text: final_text });
                                }
                                LiveInjectResult::NoOp => {
                                    last_continuation =
                                        Some((target_hwnd, final_text.clone()));
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    hud_sink.send(HudEvent::Done { text: final_text });
                                }
                                LiveInjectResult::Elevated => {
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    emit_clipboard_fallback(
                                        hud_sink.as_ref(),
                                        &status_cb,
                                        final_text,
                                        "Elevated window".to_string(),
                                    );
                                }
                                LiveInjectResult::FocusLost => {
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    emit_clipboard_fallback(
                                        hud_sink.as_ref(),
                                        &status_cb,
                                        final_text,
                                        "Focus changed".to_string(),
                                    );
                                }
                                LiveInjectResult::Error(err) => {
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    emit_clipboard_fallback(
                                        hud_sink.as_ref(),
                                        &status_cb,
                                        final_text,
                                        err,
                                    );
                                }
                            }
                        } else {
                            live_injector = None;
                            let to_paste = match last_continuation
                                .as_ref()
                                .filter(|(h, _)| *h == target_hwnd)
                            {
                                Some((_, prev)) => join_continuation(prev, final_text.trim()),
                                None => final_text.clone(),
                            };
                            let pieces_count = split_flight_pieces(&final_text).len().min(8);
                            if cfg.appearance.flight_animation && pieces_count > 0 {
                                let fg_now = paste::inspect_foreground_window();
                                if !fg_now.is_elevated {
                                    if let Some(caret) = caret::detect_caret_rect(target_hwnd) {
                                        let dur = compute_synced_flight_duration(latest_metrics.db);
                                        emit_text_flight(
                                            hud_sink.as_ref(),
                                            final_text.clone(),
                                            caret,
                                            latest_metrics.db,
                                            dur,
                                        );
                                        let wait_s = (dur * 0.92
                                            + 0.04 * (pieces_count.saturating_sub(1) as f32))
                                            .min(0.45);
                                        thread::sleep(Duration::from_secs_f32(wait_s));
                                    }
                                }
                            }
                            match paste::insert_text(&to_paste) {
                                PasteOutcome::Pasted => {
                                    last_continuation =
                                        Some((target_hwnd, final_text.clone()));
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    hud_sink.send(HudEvent::Done { text: final_text });
                                }
                                PasteOutcome::CopiedElevatedFallback => {
                                    push_history_entry(
                                        &history,
                                        &next_history_id,
                                        &final_text,
                                        hist_cb,
                                    );
                                    hud_sink.send(HudEvent::CopiedFallback {
                                        text: final_text,
                                        reason: "Elevated window".to_string(),
                                    });
                                }
                                PasteOutcome::SkippedEmpty => {
                                    emit_resting_state(hud_sink.as_ref(), &cfg);
                                }
                                PasteOutcome::Error(err) => {
                                    emit_status(&status_cb, EngineStatus::Error);
                                    hud_sink.send(HudEvent::Error { message: err });
                                }
                            }
                        }
                    }
                    Err(err) => {
                        typist.cancel();
                        live_injector = None;
                        emit_status(&status_cb, EngineStatus::Error);
                        hud_sink.send(HudEvent::Error { message: err });
                    }
                }

                stable_words.reset();
                monotonic_typing = MonotonicLiveTyping::new(None);
                state = DictationState::Idle;
                is_dictating.store(false, Ordering::Release);
                latest_snapshot = AsrSnapshot::default();
                latest_metrics = AudioMetrics::default();
                last_flight_at = None;
                emit_status(&status_cb, EngineStatus::Idle);
            }

            CoreMsg::Hud(_) => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn confirm_live_injector(
    live_injector: &mut Option<LiveInjector>,
    snap: &AsrSnapshot,
    config: &Arc<RwLock<AppConfig>>,
    stable_words: &mut StableWords,
    monotonic: &mut MonotonicLiveTyping,
    hud_sink: &dyn HudSink,
    target_hwnd: isize,
    last_flight_at: &mut Option<Instant>,
    dbfs: f32,
    typist: &ScheduledTypist,
) {
    let Some(inj) = live_injector.as_mut() else {
        return;
    };
    let was_confirmed = inj.is_confirmed();
    inj.confirm();
    if was_confirmed {
        return;
    }
    let cfg = config.read().expect("config lock poisoned").clone();
    dispatch_live_snapshot(
        &cfg,
        inj,
        snap,
        stable_words,
        monotonic,
        hud_sink,
        target_hwnd,
        last_flight_at,
        true,
        dbfs,
        typist,
    );
}

fn emit_clipboard_fallback(
    hud_sink: &dyn HudSink,
    status_cb: &Option<Arc<dyn Fn(EngineStatus) + Send + Sync>>,
    final_text: String,
    reason: String,
) {
    match paste::copy_to_clipboard_fallback(&final_text) {
        Ok(()) => hud_sink.send(HudEvent::CopiedFallback {
            text: final_text,
            reason,
        }),
        Err(clip_err) => {
            emit_status(status_cb, EngineStatus::Error);
            hud_sink.send(HudEvent::Error {
                message: format!("{reason}; clipboard fallback failed: {clip_err}"),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_ring_buffer_caps_at_18_newest_first() {
        let ring = Mutex::new(VecDeque::with_capacity(MAX_HISTORY_ITEMS));
        let next_id = AtomicU64::new(1);
        let snapshots = Arc::new(Mutex::new(Vec::new()));
        let snaps_clone = Arc::clone(&snapshots);
        let cb: HistoryCb = Arc::new(move |items| {
            snaps_clone.lock().unwrap().push(items);
        });

        for i in 1..=22u64 {
            push_history_entry(&ring, &next_id, &format!("item-{i}"), Some(&cb));
        }

        // Blank entries are ignored.
        push_history_entry(&ring, &next_id, "   ", Some(&cb));

        let items: Vec<HistoryEntry> = ring.lock().unwrap().iter().cloned().collect();
        assert_eq!(items.len(), 18);
        assert_eq!(items[0].text, "item-22");
        assert_eq!(items[0].id, 22);
        assert_eq!(items[17].text, "item-5");
        assert_eq!(items[17].id, 5);
        assert_eq!(snapshots.lock().unwrap().len(), 22);
    }

    #[test]
    fn split_flight_pieces_preserves_leading_spaces() {
        assert_eq!(
            split_flight_pieces(" Привет, мир!"),
            vec![" Привет,".to_string(), " мир!".to_string()]
        );
        assert_eq!(
            split_flight_pieces("одно "),
            vec!["одно ".to_string()]
        );
        assert!(split_flight_pieces("").is_empty());
    }

    #[test]
    fn compute_synced_flight_duration_clamped_range() {
        let quiet = compute_synced_flight_duration(-80.0);
        let mid = compute_synced_flight_duration(-32.0);
        let loud = compute_synced_flight_duration(0.0);
        assert!((0.24..=0.38).contains(&quiet));
        assert!((0.24..=0.38).contains(&mid));
        assert!((0.24..=0.38).contains(&loud));
        assert!(quiet > loud);
    }

    #[test]
    fn scheduled_typist_preserves_fifo_order_and_supports_cancel_and_focus_loss() {
        let sent = Arc::new(Mutex::new(Vec::<(isize, String)>::new()));
        let sent_bg = Arc::clone(&sent);
        let mut typist = ScheduledTypist::with_sender(Box::new(move |hwnd, piece| {
            sent_bg.lock().unwrap().push((hwnd, piece.to_string()));
            LiveInjectResult::Applied {
                typed_suffix: piece.to_string(),
            }
        }));

        typist.enqueue_pieces(
            42,
            &[" один".to_string(), " два".to_string(), " три".to_string()],
            0.03,
        );
        typist.drain();
        assert_eq!(
            *sent.lock().unwrap(),
            vec![
                (42, " один".to_string()),
                (42, " два".to_string()),
                (42, " три".to_string()),
            ]
        );
        assert!(!typist.is_focus_lost());

        sent.lock().unwrap().clear();
        typist.enqueue_pieces(42, &[" отмена".to_string()], 0.25);
        typist.cancel();
        typist.drain();
        assert!(sent.lock().unwrap().is_empty());

        let mut focus_typist = ScheduledTypist::with_sender(Box::new(|_, _| {
            LiveInjectResult::FocusLost
        }));
        focus_typist.enqueue_pieces(
            77,
            &[" потеря".to_string(), " фокуса".to_string()],
            0.02,
        );
        focus_typist.drain();
        assert!(focus_typist.take_focus_lost());
        assert!(!focus_typist.is_focus_lost());
        focus_typist.shutdown();
        typist.shutdown();
    }

    #[test]
    fn strip_trailing_period_holds_back_final_dot_during_monotonic_streaming() {
        let mut monotonic = MonotonicLiveTyping::new(None);
        let first = maybe_strip_live_trailing_period("Первое предложение.", true);
        assert_eq!(first, "Первое предложение");
        assert_eq!(
            monotonic.chunk(&first),
            Some("Первое предложение".to_string())
        );

        let second = maybe_strip_live_trailing_period(
            "Первое предложение. Второе предложение.",
            true,
        );
        assert_eq!(second, "Первое предложение. Второе предложение");
        assert_eq!(
            monotonic.chunk(&second),
            Some(". Второе предложение".to_string())
        );

        assert_eq!(
            monotonic.remainder("Первое предложение. Второе предложение"),
            ""
        );
        assert_eq!(
            monotonic.typed(),
            "Первое предложение. Второе предложение"
        );
    }
}
