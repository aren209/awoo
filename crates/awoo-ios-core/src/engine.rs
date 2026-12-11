use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

use flate2::read::GzDecoder;
use tinyasr::{Event, Files, Models, Options, Session, Vad, VadState, Word};

use crate::text::{
    join_words, join_words_for_stream, postprocess_text, transform_dictation_text,
    ReplacementEngine,
};

pub const ASR_MODEL_FILE: &str = "en-ru-uk.tzf";
pub const ASR_MODEL_GZ_FILE: &str = "en-ru-uk.tzf.gz";
pub const VAD_MODEL_FILE: &str = "silero_vad.onnx";
pub const VAD_MODEL_GZ_FILE: &str = "silero_vad.onnx.gz";

const LEAD_IN_SAMPLES: usize = 3_200;
const VAD_CHUNK_SAMPLES: usize = 512;
const VAD_CHUNK_MS: f32 = 32.0;

#[derive(Debug, Clone, PartialEq)]
pub struct PushOutput {
    pub partial_text: String,
    pub speech_prob: f32,
    pub silence_ms: f32,
    pub heard_speech: bool,
    pub eou_triggered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishOutput {
    pub text: String,
    pub detected_lang: Option<String>,
}

enum EngineCommand {
    Start {
        langs: &'static [&'static str],
        start_lang: String,
        beam: usize,
        strip_ellipsis: bool,
        strip_period: bool,
        replacements: ReplacementEngine,
        reply: SyncSender<()>,
    },
    PushAudio {
        samples: Vec<f32>,
        reply: SyncSender<PushOutput>,
    },
    Finish {
        reply: SyncSender<FinishOutput>,
    },
    Cancel {
        reply: SyncSender<()>,
    },
    Shutdown,
}

fn read_plain_or_gz(dir: &Path, plain_name: &str, gz_name: &str) -> Result<Vec<u8>, String> {
    let plain_path = dir.join(plain_name);
    if plain_path.is_file() {
        return fs::read(&plain_path)
            .map_err(|e| format!("failed to read {}: {e}", plain_path.display()));
    }

    let gz_path = dir.join(gz_name);
    if gz_path.is_file() {
        let file =
            File::open(&gz_path).map_err(|e| format!("failed to open {}: {e}", gz_path.display()))?;
        let mut decoder = GzDecoder::new(file);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| format!("failed to decompress {}: {e}", gz_path.display()))?;
        return Ok(out);
    }

    Err(format!(
        "missing model file {} (or {}) in {}",
        plain_name,
        gz_name,
        dir.display()
    ))
}

/// Loads `(asr_bytes, vad_bytes)` from `models_dir`, decompressing `.gz` variants if needed.
pub fn load_model_bytes(models_dir: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let asr = read_plain_or_gz(models_dir, ASR_MODEL_FILE, ASR_MODEL_GZ_FILE)?;
    let vad = read_plain_or_gz(models_dir, VAD_MODEL_FILE, VAD_MODEL_GZ_FILE)?;
    Ok((asr, vad))
}

struct TempCleanup(PathBuf);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Decompresses a `.gz` archive at `src_gz` into `dst` atomically via a temporary file.
pub fn gunzip_file(src_gz: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!("failed to create directory {}: {e}", parent.display())
            })?;
        }
    }

    let src_file = File::open(src_gz)
        .map_err(|e| format!("failed to open {}: {e}", src_gz.display()))?;
    let mut decoder = GzDecoder::new(BufReader::new(src_file));

    let tmp_name = format!(
        "{}.tmp",
        dst.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("model")
    );
    let tmp_path = dst.with_file_name(tmp_name);
    let _cleanup = TempCleanup(tmp_path.clone());

    {
        let out_file = File::create(&tmp_path)
            .map_err(|e| format!("failed to create {}: {e}", tmp_path.display()))?;
        let mut writer = BufWriter::new(out_file);
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = decoder
                .read(&mut buf)
                .map_err(|e| format!("failed to decompress {}: {e}", src_gz.display()))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
        }
        writer
            .flush()
            .map_err(|e| format!("failed to flush {}: {e}", tmp_path.display()))?;
    }

    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(&tmp_path, dst)
        .map_err(|e| format!("failed to move {} to {}: {e}", tmp_path.display(), dst.display()))
}

fn apply_session_events(
    events: Vec<Event>,
    committed: &mut Vec<Word>,
    open: &mut Vec<Word>,
    tail: &mut Vec<Word>,
    detected_lang: &mut Option<String>,
    heard_speech: bool,
    eou_triggered: &mut bool,
) {
    for ev in events {
        match ev {
            Event::Commit(words) => {
                committed.extend(words);
                open.clear();
                tail.clear();
            }
            Event::Replace(words) => {
                *committed = words;
            }
            Event::Partial { open: o, tail: t } => {
                *open = o;
                *tail = t;
            }
            Event::Language(lang) => {
                *detected_lang = Some(lang);
            }
            Event::Eou { p, .. } => {
                if p >= 0.65 && heard_speech {
                    *eou_triggered = true;
                }
            }
        }
    }
}

fn build_partial_text(
    committed: &[Word],
    open: &[Word],
    tail: &[Word],
    strip_ellipsis: bool,
    replacements: &ReplacementEngine,
) -> String {
    let mut all_words = Vec::with_capacity(committed.len() + open.len() + tail.len());
    all_words.extend_from_slice(committed);
    all_words.extend_from_slice(open);
    all_words.extend_from_slice(tail);
    let raw = join_words_for_stream(&all_words, strip_ellipsis);
    let clean = postprocess_text(&raw, strip_ellipsis);
    replacements.apply(&clean)
}

/// Thread-safe on-device ASR + Silero VAD engine for iOS.
pub struct IosAsrEngine {
    cmd_tx: Mutex<Sender<EngineCommand>>,
    worker: Option<JoinHandle<()>>,
}

impl IosAsrEngine {
    /// Loads `en-ru-uk.tzf` and `silero_vad.onnx` in a dedicated worker thread.
    pub fn new(models_dir: &Path, threads: usize) -> Result<Self, String> {
        let models_dir = models_dir.to_path_buf();
        let threads = threads.max(1);
        let (cmd_tx, cmd_rx) = mpsc::channel::<EngineCommand>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let worker = thread::Builder::new()
            .name("awoo-ios-asr".to_string())
            .spawn(move || {
                let init_res = (|| -> Result<(Models, Vad), String> {
                    let (asr_bytes, vad_bytes) = load_model_bytes(&models_dir)?;
                    let mut models = Models::load(Files {
                        asr: &asr_bytes,
                        vad: &vad_bytes,
                    })
                    .map_err(|e| format!("tinyasr Models::load failed: {e}"))?;
                    models.set_threads(threads);
                    let vad = Vad::from_onnx(&vad_bytes)
                        .map_err(|e| format!("tinyasr Vad::from_onnx failed: {e}"))?;
                    Ok((models, vad))
                })();

                let (models, vad) = match init_res {
                    Ok(pair) => {
                        let _ = init_tx.send(Ok(()));
                        pair
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };

                let mut session: Option<Session<'_>> = None;
                let mut vad_state = VadState::new();
                let mut vad_buf: Vec<f32> = Vec::new();
                let mut speech_ms: f32 = 0.0;
                let mut silence_ms: f32 = 0.0;
                let mut heard_speech = false;
                let mut eou_triggered = false;

                let mut committed: Vec<Word> = Vec::new();
                let mut open: Vec<Word> = Vec::new();
                let mut tail: Vec<Word> = Vec::new();
                let mut detected_lang: Option<String> = None;
                let mut session_strip_ellipsis = true;
                let mut session_strip_period = true;
                let mut session_replacements = ReplacementEngine::default();

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        EngineCommand::Start {
                            langs,
                            start_lang,
                            beam,
                            strip_ellipsis,
                            strip_period,
                            replacements,
                            reply,
                        } => {
                            committed.clear();
                            open.clear();
                            tail.clear();
                            let single_lang = langs.len() <= 1;
                            detected_lang = if single_lang {
                                langs.first().map(|s| (*s).to_string())
                            } else {
                                None
                            };
                            session_strip_ellipsis = strip_ellipsis;
                            session_strip_period = strip_period;
                            session_replacements = replacements;

                            vad_buf.clear();
                            vad_state = VadState::new();
                            speech_ms = 0.0;
                            silence_ms = 0.0;
                            heard_speech = false;
                            eou_triggered = false;

                            let opt = Options {
                                start_lang,
                                beam: beam.max(1),
                                ..Default::default()
                            };
                            let mut sess = Session::new(&models, langs, opt);
                            let _ = sess.push(&[0.0f32; LEAD_IN_SAMPLES]);
                            session = Some(sess);
                            let _ = reply.send(());
                        }
                        EngineCommand::PushAudio { samples, reply } => {
                            let Some(sess) = session.as_mut() else {
                                let _ = reply.send(PushOutput {
                                    partial_text: String::new(),
                                    speech_prob: 0.0,
                                    silence_ms: 0.0,
                                    heard_speech: false,
                                    eou_triggered: false,
                                });
                                continue;
                            };

                            let mut max_prob = 0.0f32;
                            if !samples.is_empty() {
                                vad_buf.extend_from_slice(&samples);
                                while vad_buf.len() >= VAD_CHUNK_SAMPLES {
                                    let prob = vad.chunk(&mut vad_state, &vad_buf[..VAD_CHUNK_SAMPLES]);
                                    vad_buf.drain(..VAD_CHUNK_SAMPLES);
                                    max_prob = max_prob.max(prob);

                                    if prob >= 0.45 {
                                        speech_ms += VAD_CHUNK_MS;
                                        silence_ms = 0.0;
                                        if speech_ms >= 64.0 {
                                            heard_speech = true;
                                        }
                                    } else if prob >= 0.35 {
                                        // Ambiguous speech-tail zone: pause silence counter without resetting.
                                    } else if heard_speech {
                                        silence_ms += VAD_CHUNK_MS;
                                    }
                                }

                                let events = sess.push(&samples);
                                apply_session_events(
                                    events,
                                    &mut committed,
                                    &mut open,
                                    &mut tail,
                                    &mut detected_lang,
                                    heard_speech,
                                    &mut eou_triggered,
                                );
                            }

                            let partial_text = build_partial_text(
                                &committed,
                                &open,
                                &tail,
                                session_strip_ellipsis,
                                &session_replacements,
                            );
                            if !partial_text.is_empty() {
                                heard_speech = true;
                            }

                            let _ = reply.send(PushOutput {
                                partial_text,
                                speech_prob: max_prob,
                                silence_ms,
                                heard_speech,
                                eou_triggered,
                            });
                        }
                        EngineCommand::Finish { reply } => {
                            if let Some(mut sess) = session.take() {
                                let events = sess.finish();
                                apply_session_events(
                                    events,
                                    &mut committed,
                                    &mut open,
                                    &mut tail,
                                    &mut detected_lang,
                                    heard_speech,
                                    &mut eou_triggered,
                                );
                                let raw = join_words(&committed);
                                let text = transform_dictation_text(
                                    &raw,
                                    session_strip_ellipsis,
                                    session_strip_period,
                                    &session_replacements,
                                );
                                let lang = if text.trim().is_empty() {
                                    None
                                } else {
                                    detected_lang
                                        .take()
                                        .or_else(|| Some(sess.lang().to_string()))
                                };
                                committed.clear();
                                open.clear();
                                tail.clear();
                                vad_buf.clear();
                                vad_state = VadState::new();
                                speech_ms = 0.0;
                                silence_ms = 0.0;
                                heard_speech = false;
                                eou_triggered = false;

                                let _ = reply.send(FinishOutput {
                                    text,
                                    detected_lang: lang,
                                });
                            } else {
                                let _ = reply.send(FinishOutput {
                                    text: String::new(),
                                    detected_lang: None,
                                });
                            }
                        }
                        EngineCommand::Cancel { reply } => {
                            session = None;
                            committed.clear();
                            open.clear();
                            tail.clear();
                            vad_buf.clear();
                            vad_state = VadState::new();
                            speech_ms = 0.0;
                            silence_ms = 0.0;
                            heard_speech = false;
                            eou_triggered = false;
                            detected_lang = None;
                            let _ = reply.send(());
                        }
                        EngineCommand::Shutdown => {
                            drop(session.take());
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn ASR worker thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                cmd_tx: Mutex::new(cmd_tx),
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err("ASR worker thread terminated unexpectedly during initialization".to_string())
            }
        }
    }

    pub fn start(
        &self,
        langs: &'static [&'static str],
        start_lang: String,
        beam: usize,
        strip_ellipsis: bool,
        strip_period: bool,
        replacements: ReplacementEngine,
    ) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let guard = self
            .cmd_tx
            .lock()
            .map_err(|_| "ASR command mutex poisoned".to_string())?;
        guard
            .send(EngineCommand::Start {
                langs,
                start_lang,
                beam,
                strip_ellipsis,
                strip_period,
                replacements,
                reply: reply_tx,
            })
            .map_err(|_| "ASR worker thread is no longer running".to_string())?;
        drop(guard);
        reply_rx
            .recv()
            .map_err(|_| "ASR worker dropped start reply".to_string())
    }

    pub fn push_audio(&self, samples: Vec<f32>) -> Result<PushOutput, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let guard = self
            .cmd_tx
            .lock()
            .map_err(|_| "ASR command mutex poisoned".to_string())?;
        guard
            .send(EngineCommand::PushAudio {
                samples,
                reply: reply_tx,
            })
            .map_err(|_| "ASR worker thread is no longer running".to_string())?;
        drop(guard);
        reply_rx
            .recv()
            .map_err(|_| "ASR worker dropped push reply".to_string())
    }

    pub fn finish(&self) -> Result<FinishOutput, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let guard = self
            .cmd_tx
            .lock()
            .map_err(|_| "ASR command mutex poisoned".to_string())?;
        guard
            .send(EngineCommand::Finish { reply: reply_tx })
            .map_err(|_| "ASR worker thread is no longer running".to_string())?;
        drop(guard);
        reply_rx
            .recv()
            .map_err(|_| "ASR worker dropped finish reply".to_string())
    }

    pub fn cancel(&self) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if let Ok(guard) = self.cmd_tx.lock() {
            if guard.send(EngineCommand::Cancel { reply: reply_tx }).is_ok() {
                drop(guard);
                let _ = reply_rx.recv();
            }
        }
    }
}

impl Drop for IosAsrEngine {
    fn drop(&mut self) {
        if let Ok(guard) = self.cmd_tx.lock() {
            let _ = guard.send(EngineCommand::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::env;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "awoo-ios-core-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn gunzip_file_decompresses_atomically() {
        let dir = unique_temp_dir("gunzip");
        let gz_path = dir.join("payload.gz");
        let dst_path = dir.join("nested").join("payload.bin");

        let original = b"hello tinyasr ios world! repeated payload ".repeat(128);
        {
            let f = File::create(&gz_path).unwrap();
            let mut enc = GzEncoder::new(f, Compression::fast());
            enc.write_all(&original).unwrap();
            enc.finish().unwrap();
        }

        gunzip_file(&gz_path, &dst_path).expect("gunzip_file succeeds");
        assert_eq!(fs::read(&dst_path).unwrap(), original);
        assert!(!dst_path.with_file_name("payload.bin.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_new_fails_gracefully_when_models_missing() {
        let dir = unique_temp_dir("missing-models");
        let res = IosAsrEngine::new(&dir, 2);
        assert!(res.is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
