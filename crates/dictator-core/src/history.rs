use std::collections::VecDeque;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use dictator_protocol::HistoryEntry;

/// Optional on-disk copy of the dictation history (`%LOCALAPPDATA%\Dictator\history.json`).
///
/// Every write takes the lock first and then snapshots the in-memory ring, so a slow writer can
/// never bring back entries that were cleared in the meantime.
pub(crate) struct HistoryFile {
    path: PathBuf,
    enabled: Mutex<bool>,
}

impl HistoryFile {
    pub(crate) fn new(path: PathBuf, enabled: bool) -> Self {
        Self {
            path,
            enabled: Mutex::new(enabled),
        }
    }

    /// Loads up to `max_items` saved entries, newest first, renumbered as `len..=1`.
    /// Returns an empty list when persistence is off or the file is missing or invalid.
    pub(crate) fn load(&self, max_items: usize) -> VecDeque<HistoryEntry> {
        let enabled = self.lock();
        if !*enabled {
            return VecDeque::new();
        }
        let contents = match fs::read_to_string(&self.path) {
            Ok(contents) => contents,
            Err(err) => {
                if err.kind() != ErrorKind::NotFound {
                    log::warn!("Failed to read history {}: {err}", self.path.display());
                }
                return VecDeque::new();
            }
        };
        let mut entries: VecDeque<HistoryEntry> = match serde_json::from_str(&contents) {
            Ok(entries) => entries,
            Err(err) => {
                log::warn!("Invalid history at {}: {err}", self.path.display());
                return VecDeque::new();
            }
        };
        entries.retain(|e| !e.text.trim().is_empty());
        entries.truncate(max_items);
        let len = entries.len() as u64;
        for (entry, id) in entries.iter_mut().zip((1..=len).rev()) {
            entry.id = id;
        }
        entries
    }

    /// Turns persistence on (saving the current history) or off (deleting the file).
    /// The previous mode is kept if the file operation fails.
    pub(crate) fn set_enabled(
        &self,
        enabled: bool,
        history: &Mutex<VecDeque<HistoryEntry>>,
    ) -> Result<(), String> {
        let mut guard = self.lock();
        if enabled {
            write_entries(&self.path, history)?;
        } else {
            remove_if_exists(&self.path)?;
        }
        *guard = enabled;
        Ok(())
    }

    /// Saves the current history if persistence is on.
    pub(crate) fn sync(&self, history: &Mutex<VecDeque<HistoryEntry>>) -> Result<(), String> {
        let enabled = self.lock();
        if *enabled {
            write_entries(&self.path, history)?;
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, bool> {
        self.enabled.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn write_entries(path: &Path, history: &Mutex<VecDeque<HistoryEntry>>) -> Result<(), String> {
    let entries = history.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if entries.is_empty() {
        return remove_if_exists(path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create history directory {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(&entries)
        .map_err(|e| format!("failed to serialize history: {e}"))?;
    // Replace the file in one step so that a crash cannot leave it half-written.
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, body)
        .and_then(|()| fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to write history {}: {e}", path.display())
        })
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(format!("failed to delete history {}: {err}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_history_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "dictator-history-test-{label}-{}-{nanos}",
                std::process::id()
            ))
            .join("history.json")
    }

    fn ring(texts: &[&str]) -> Mutex<VecDeque<HistoryEntry>> {
        Mutex::new(
            texts
                .iter()
                .enumerate()
                .map(|(i, text)| HistoryEntry {
                    id: 100 + i as u64,
                    text: text.to_string(),
                    timestamp_secs: 1_700_000_000 + i as u64,
                })
                .collect(),
        )
    }

    fn texts(entries: &VecDeque<HistoryEntry>) -> Vec<&str> {
        entries.iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn disabled_history_never_touches_disk() {
        let path = temp_history_path("off");
        let file = HistoryFile::new(path.clone(), false);
        file.sync(&ring(&["секрет"])).expect("sync");
        assert!(!path.exists());
        assert!(file.load(18).is_empty());
    }

    #[test]
    fn enabled_history_survives_restart_and_is_renumbered() {
        let path = temp_history_path("on");
        HistoryFile::new(path.clone(), true)
            .sync(&ring(&["новая\nстрока", "  ", "средняя", "старая"]))
            .expect("sync");

        let restarted = HistoryFile::new(path.clone(), true);
        let loaded = restarted.load(18);
        assert_eq!(texts(&loaded), ["новая\nстрока", "средняя", "старая"]);
        assert_eq!(loaded.iter().map(|e| e.id).collect::<Vec<_>>(), [3, 2, 1]);
        assert_eq!(loaded[0].timestamp_secs, 1_700_000_000);
        assert_eq!(texts(&restarted.load(2)), ["новая\nстрока", "средняя"]);
        assert!(!path.with_extension("json.tmp").exists());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn toggling_saves_existing_entries_and_deletes_the_file() {
        let path = temp_history_path("toggle");
        let history = ring(&["уже в памяти"]);
        let file = HistoryFile::new(path.clone(), false);

        file.set_enabled(true, &history).expect("enable");
        assert_eq!(texts(&file.load(18)), ["уже в памяти"]);

        file.set_enabled(false, &history).expect("disable");
        assert!(!path.exists());
        file.sync(&history).expect("sync after disable");
        assert!(!path.exists());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn clearing_removes_the_file_and_invalid_json_is_ignored() {
        let path = temp_history_path("clear");
        let history = ring(&["запись"]);
        let file = HistoryFile::new(path.clone(), true);
        file.sync(&history).expect("sync");
        assert!(path.exists());

        history.lock().unwrap().clear();
        file.sync(&history).expect("sync cleared");
        assert!(!path.exists());

        fs::write(&path, "{ not json").expect("write garbage");
        assert!(file.load(18).is_empty());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
