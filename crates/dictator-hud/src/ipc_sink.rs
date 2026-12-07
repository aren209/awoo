use std::ffi::OsStr;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dictator_protocol::{HudEvent, HudSink};

/// HUD sink that spawns an external process and streams [`HudEvent`] JSON lines to its stdin.
pub struct ExternalProcessHudSink {
    tx: Mutex<Option<mpsc::Sender<HudEvent>>>,
    writer_thread: Mutex<Option<JoinHandle<()>>>,
    exited: Arc<AtomicBool>,
}

impl ExternalProcessHudSink {
    /// Spawns `cmd` with `args` and piped stdin, streaming JSON-lines events on a writer thread.
    pub fn spawn<S, I, A>(cmd: S, args: I) -> std::io::Result<Self>
    where
        S: AsRef<OsStr>,
        I: IntoIterator<Item = A>,
        A: AsRef<OsStr>,
    {
        let mut child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::piped())
            .spawn()?;

        let stdin = child.stdin.take().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Child process stdin was not captured",
            )
        })?;

        let (tx, rx) = mpsc::channel::<HudEvent>();
        let exited = Arc::new(AtomicBool::new(false));
        let exited_thread = Arc::clone(&exited);

        let handle = thread::Builder::new()
            .name("dictator-hud-ipc".to_string())
            .spawn(move || {
                writer_loop(child, stdin, rx, exited_thread);
            })?;

        Ok(Self {
            tx: Mutex::new(Some(tx)),
            writer_thread: Mutex::new(Some(handle)),
            exited,
        })
    }

    /// Returns `true` if the writer thread has not observed process exit / broken pipe yet.
    pub fn is_alive(&self) -> bool {
        !self.exited.load(Ordering::Acquire)
    }

    /// Closes stdin to the child process and joins the writer thread.
    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.writer_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for ExternalProcessHudSink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl HudSink for ExternalProcessHudSink {
    fn send(&self, event: HudEvent) {
        if self.exited.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.tx.lock() {
            if let Some(sender) = guard.as_ref() {
                if sender.send(event).is_err() {
                    self.exited.store(true, Ordering::Release);
                }
            }
        }
    }
}

fn writer_loop(
    mut child: Child,
    mut stdin: std::process::ChildStdin,
    rx: mpsc::Receiver<HudEvent>,
    exited: Arc<AtomicBool>,
) {
    while let Ok(event) = rx.recv() {
        let Ok(mut line) = serde_json::to_string(&event) else {
            log::warn!("Failed to serialize HudEvent for ExternalProcessHudSink");
            continue;
        };
        line.push('\n');

        if let Err(err) = stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()) {
            log::debug!("External HUD process stdin closed: {err}");
            break;
        }
    }

    // Close stdin so child sees EOF cleanly.
    drop(stdin);
    exited.store(true, Ordering::Release);

    // Give the child a brief window to exit cleanly without blocking shutdown indefinitely.
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictator_protocol::CaptureMode;

    #[test]
    fn spawn_missing_command_returns_error() {
        let res = ExternalProcessHudSink::spawn("nonexistent-dictator-hud-binary-xyz", ["arg"]);
        assert!(res.is_err());
    }

    #[test]
    fn early_child_exit_does_not_panic_on_send() {
        let sink = ExternalProcessHudSink::spawn("cmd", ["/C", "exit", "0"])
            .expect("spawn cmd /C exit 0");

        sink.send(HudEvent::Listening {
            mode: CaptureMode::Hold,
            level: 0.5,
            db: -28.0,
            bands: [0.0; 9],
            partial: "привет".to_string(),
            committed: String::new(),
            volatile: "привет".to_string(),
            sent_words: 0,
        });
        thread::sleep(Duration::from_millis(100));
        sink.send(HudEvent::Done {
            text: "Готово".to_string(),
        });
        sink.send(HudEvent::Hidden);
        sink.shutdown();
        sink.shutdown();
    }
}

