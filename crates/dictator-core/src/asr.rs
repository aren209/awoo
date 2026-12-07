use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use tinyasr::{Event, Files, Models, Options, Session, Word};

use crate::config::load_model_bytes;
use crate::replacements::ReplacementEngine;

const LEAD_IN_SAMPLES: usize = 3_200;

/// Structured streaming ASR snapshot emitted to the coordinator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AsrSnapshot {
    pub committed: String,
    pub volatile: String,
    pub decided: bool,
    pub language: Option<String>,
    pub full_text: String,
    pub live_stable: String,
}

/// Commands accepted by the dedicated ASR worker thread.
pub enum AsrCommand {
    Start {
        langs: &'static [&'static str],
        start_lang: String,
        beam: usize,
        strip_trailing_ellipsis: bool,
        strip_trailing_period: bool,
        replacements: ReplacementEngine,
    },
    PushAudio(Vec<f32>),
    Finish {
        strip_trailing_ellipsis: bool,
        strip_trailing_period: bool,
        reply: Sender<Result<(String, Option<String>), String>>,
    },
    Cancel,
    Shutdown,
}

/// Joins `tinyasr::Word` tokens according to `Word.join` semantics.
pub fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

/// Trims whitespace and optionally removes trailing `"..."` or `'…'` markers added on low-EOU cuts.
pub fn postprocess_text(raw: &str, strip_trailing_ellipsis: bool) -> String {
    let mut s = raw.trim().to_string();
    if strip_trailing_ellipsis {
        loop {
            let trimmed = s.trim_end();
            if let Some(rest) = trimmed.strip_suffix("...") {
                s = rest.trim_end().to_string();
            } else if let Some(rest) = trimmed.strip_suffix('…') {
                s = rest.trim_end().to_string();
            } else {
                if trimmed.len() != s.len() {
                    s = trimmed.to_string();
                }
                break;
            }
        }
    }
    s
}

/// Strips a single trailing `.` when `!trimmed.ends_with("..")` and result is non-empty,
/// while preserving `?`, `!`, `...`/`…`, internal periods, and dotted abbreviations
/// (`т.д.`, `т.п.`, `e.g.`, `i.e.`, `U.S.`, `a.m.`).
pub fn strip_trailing_period(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.ends_with("..") {
        return trimmed.to_string();
    }
    let Some(without_dot) = trimmed.strip_suffix('.') else {
        return trimmed.to_string();
    };
    let without_dot_trimmed = without_dot.trim_end();
    if without_dot_trimmed.is_empty() {
        return trimmed.to_string();
    }

    let last_token = without_dot_trimmed
        .split_whitespace()
        .next_back()
        .unwrap_or("");
    if let Some((_prefix, last_seg)) = last_token.rsplit_once('.') {
        let len = last_seg.chars().count();
        if (1..=2).contains(&len) && last_seg.chars().all(|c| c.is_alphabetic()) {
            return trimmed.to_string();
        }
    }

    without_dot_trimmed.to_string()
}

/// Unified dictation text transformation pipeline:
/// `strip_ellipsis -> strip_period -> replacements.apply`.
pub fn transform_dictation_text(
    raw: &str,
    strip_ellipsis: bool,
    strip_period: bool,
    replacements: &ReplacementEngine,
) -> String {
    let mut text = postprocess_text(raw, strip_ellipsis);
    if strip_period {
        text = strip_trailing_period(&text);
    }
    replacements.apply(&text)
}

fn strip_ellipsis_suffix(s: &str) -> &str {
    let mut cur = s.trim_end();
    loop {
        if let Some(rest) = cur.strip_suffix("...") {
            cur = rest.trim_end();
        } else if let Some(rest) = cur.strip_suffix('…') {
            cur = rest.trim_end();
        } else {
            return cur;
        }
    }
}

fn join_words_for_stream(words: &[Word], strip_ellipsis: bool) -> String {
    if !strip_ellipsis {
        return join_words(words);
    }
    let mut out = String::new();
    for w in words {
        let cleaned = strip_ellipsis_suffix(&w.text);
        if cleaned.is_empty() {
            continue;
        }
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(cleaned);
    }
    out
}

/// Builds a flicker-resistant [`AsrSnapshot`] from streaming `committed`, `open`, and `tail` tokens.
///
/// NOTE: Never strips trailing periods during streaming, because mid-stream period removal on a
/// committed sentence would break prefix consistency once the next sentence starts.
#[allow(clippy::too_many_arguments)]
pub fn build_snapshot(
    committed: &[Word],
    open: &[Word],
    tail: &[Word],
    has_redecoded: bool,
    single_lang: bool,
    detected_lang: Option<&str>,
    strip_ellipsis: bool,
    replacements: &ReplacementEngine,
) -> AsrSnapshot {
    let committed_raw = join_words_for_stream(committed, strip_ellipsis);
    let committed_clean = postprocess_text(&committed_raw, strip_ellipsis);
    let committed_text = replacements.apply(&committed_clean);

    let mut volatile_words = Vec::with_capacity(open.len() + tail.len());
    volatile_words.extend_from_slice(open);
    volatile_words.extend_from_slice(tail);
    let volatile_raw = join_words_for_stream(&volatile_words, strip_ellipsis);
    let volatile_clean = postprocess_text(&volatile_raw, strip_ellipsis);
    let volatile_text = replacements.apply(&volatile_clean);

    let mut all_words = Vec::with_capacity(committed.len() + volatile_words.len());
    all_words.extend_from_slice(committed);
    all_words.extend_from_slice(&volatile_words);
    let full_raw = join_words_for_stream(&all_words, strip_ellipsis);
    let full_clean = postprocess_text(&full_raw, strip_ellipsis);
    let full_text = replacements.apply(&full_clean);

    let decided = single_lang || has_redecoded || detected_lang.is_some();
    let stable_tail = if decided || single_lang {
        &tail[..tail.len().saturating_sub(1)]
    } else {
        &[]
    };
    let mut live_words = Vec::with_capacity(committed.len() + open.len() + stable_tail.len());
    live_words.extend_from_slice(committed);
    live_words.extend_from_slice(open);
    live_words.extend_from_slice(stable_tail);
    let live_raw = join_words_for_stream(&live_words, strip_ellipsis);
    let live_stable = replacements.apply(&postprocess_text(&live_raw, strip_ellipsis));

    AsrSnapshot {
        committed: committed_text,
        volatile: volatile_text,
        decided,
        language: detected_lang.map(str::to_string),
        full_text,
        live_stable,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_events(
    events: Vec<Event>,
    committed: &mut Vec<Word>,
    open: &mut Vec<Word>,
    tail: &mut Vec<Word>,
    has_redecoded: &mut bool,
    single_lang: bool,
    detected_lang: &mut Option<String>,
    strip_ellipsis: bool,
    replacements: &ReplacementEngine,
    last_snapshot: &mut AsrSnapshot,
    snapshot_tx: &Sender<AsrSnapshot>,
    emit_partials: bool,
) {
    let mut changed = false;
    for ev in events {
        match ev {
            Event::Commit(words) => {
                committed.extend(words);
                open.clear();
                tail.clear();
                *has_redecoded = true;
                changed = true;
            }
            Event::Replace(words) => {
                *committed = words;
                changed = true;
            }
            Event::Partial { open: o, tail: t } => {
                if !o.is_empty() {
                    *has_redecoded = true;
                }
                *open = o;
                *tail = t;
                changed = true;
            }
            Event::Language(lang) => {
                *detected_lang = Some(lang);
                changed = true;
            }
            Event::Eou { .. } => {}
        }
    }

    if emit_partials && changed {
        let snap = build_snapshot(
            committed,
            open,
            tail,
            *has_redecoded,
            single_lang,
            detected_lang.as_deref(),
            strip_ellipsis,
            replacements,
        );
        if snap != *last_snapshot {
            *last_snapshot = snap.clone();
            let _ = snapshot_tx.send(snap);
        }
    }
}

/// Dedicated ASR worker owning `tinyasr::Models` and running streaming + final beam decoding.
pub struct AsrEngine {
    cmd_tx: Sender<AsrCommand>,
    worker: Option<JoinHandle<()>>,
}

impl AsrEngine {
    /// Loads `en-ru-uk.tzf` and `silero_vad.onnx` in a dedicated ASR worker thread.
    pub fn new(
        models_dir: &Path,
        threads: usize,
        snapshot_tx: Sender<AsrSnapshot>,
    ) -> Result<Self, String> {
        let models_dir = models_dir.to_path_buf();
        let threads = threads.max(1);
        let (cmd_tx, cmd_rx) = mpsc::channel::<AsrCommand>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let worker = thread::Builder::new()
            .name("dictator-asr".to_string())
            .spawn(move || {
                let load_res = (|| -> Result<Models, String> {
                    let (asr_bytes, vad_bytes) = load_model_bytes(&models_dir)?;
                    let mut models = Models::load(Files {
                        asr: &asr_bytes,
                        vad: &vad_bytes,
                    })
                    .map_err(|e| format!("tinyasr Models::load failed: {e}"))?;
                    models.set_threads(threads);
                    log::info!(
                        "Loaded tinyasr models from {} (en-ru-uk.tzf, silero_vad.onnx, threads={}, chunk_ms={})",
                        models_dir.display(),
                        threads,
                        models.chunk_ms()
                    );
                    Ok(models)
                })();

                let models = match load_res {
                    Ok(m) => {
                        let _ = init_tx.send(Ok(()));
                        m
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };

                let mut session: Option<Session<'_>> = None;
                let mut committed: Vec<Word> = Vec::new();
                let mut open: Vec<Word> = Vec::new();
                let mut tail: Vec<Word> = Vec::new();
                let mut has_redecoded = false;
                let mut single_lang = false;
                let mut detected_lang: Option<String> = None;
                let mut session_strip_ellipsis = true;
                let mut session_replacements = ReplacementEngine::default();
                let mut last_snapshot = AsrSnapshot::default();

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        AsrCommand::Start {
                            langs,
                            start_lang,
                            beam,
                            strip_trailing_ellipsis,
                            strip_trailing_period: _,
                            replacements,
                        } => {
                            committed.clear();
                            open.clear();
                            tail.clear();
                            has_redecoded = false;
                            single_lang = langs.len() <= 1;
                            detected_lang = if single_lang {
                                langs.first().map(|s| (*s).to_string())
                            } else {
                                None
                            };
                            session_strip_ellipsis = strip_trailing_ellipsis;
                            session_replacements = replacements;
                            last_snapshot = AsrSnapshot::default();
                            let opt = Options {
                                start_lang,
                                beam: beam.max(1),
                                ..Default::default()
                            };
                            let mut sess = Session::new(&models, langs, opt);
                            let _ = sess.push(&[0.0f32; LEAD_IN_SAMPLES]);
                            session = Some(sess);
                        }
                        AsrCommand::PushAudio(samples) => {
                            if let Some(sess) = session.as_mut() {
                                if !samples.is_empty() {
                                    let events = sess.push(&samples);
                                    apply_events(
                                        events,
                                        &mut committed,
                                        &mut open,
                                        &mut tail,
                                        &mut has_redecoded,
                                        single_lang,
                                        &mut detected_lang,
                                        session_strip_ellipsis,
                                        &session_replacements,
                                        &mut last_snapshot,
                                        &snapshot_tx,
                                        true,
                                    );
                                }
                            }
                        }
                        AsrCommand::Finish {
                            strip_trailing_ellipsis,
                            strip_trailing_period,
                            reply,
                        } => {
                            if let Some(mut sess) = session.take() {
                                let events = sess.finish();
                                apply_events(
                                    events,
                                    &mut committed,
                                    &mut open,
                                    &mut tail,
                                    &mut has_redecoded,
                                    single_lang,
                                    &mut detected_lang,
                                    strip_trailing_ellipsis,
                                    &session_replacements,
                                    &mut last_snapshot,
                                    &snapshot_tx,
                                    false,
                                );
                                let raw = join_words(&committed);
                                let final_text = transform_dictation_text(
                                    &raw,
                                    strip_trailing_ellipsis,
                                    strip_trailing_period,
                                    &session_replacements,
                                );
                                let final_lang = if final_text.trim().is_empty() {
                                    None
                                } else {
                                    detected_lang
                                        .take()
                                        .or_else(|| Some(sess.lang().to_string()))
                                };
                                committed.clear();
                                open.clear();
                                tail.clear();
                                has_redecoded = false;
                                detected_lang = None;
                                last_snapshot = AsrSnapshot::default();
                                let _ = reply.send(Ok((final_text, final_lang)));
                            } else {
                                let _ = reply.send(Ok((String::new(), None)));
                            }
                        }
                        AsrCommand::Cancel => {
                            session = None;
                            committed.clear();
                            open.clear();
                            tail.clear();
                            has_redecoded = false;
                            detected_lang = None;
                            last_snapshot = AsrSnapshot::default();
                        }
                        AsrCommand::Shutdown => {
                            drop(session.take());
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn ASR worker thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                cmd_tx,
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

    pub fn send(&self, cmd: AsrCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn command_sender(&self) -> Sender<AsrCommand> {
        self.cmd_tx.clone()
    }

    pub fn start(
        &self,
        langs: &'static [&'static str],
        start_lang: String,
        beam: usize,
        strip_trailing_ellipsis: bool,
        strip_trailing_period: bool,
        replacements: ReplacementEngine,
    ) {
        self.send(AsrCommand::Start {
            langs,
            start_lang,
            beam,
            strip_trailing_ellipsis,
            strip_trailing_period,
            replacements,
        });
    }

    pub fn push_audio(&self, samples: Vec<f32>) {
        self.send(AsrCommand::PushAudio(samples));
    }

    pub fn finish(
        &self,
        strip_trailing_ellipsis: bool,
        strip_trailing_period: bool,
    ) -> Result<String, String> {
        self.finish_with_lang(strip_trailing_ellipsis, strip_trailing_period)
            .map(|(text, _lang)| text)
    }

    pub fn finish_with_lang(
        &self,
        strip_trailing_ellipsis: bool,
        strip_trailing_period: bool,
    ) -> Result<(String, Option<String>), String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(AsrCommand::Finish {
                strip_trailing_ellipsis,
                strip_trailing_period,
                reply: reply_tx,
            })
            .map_err(|_| "ASR worker thread is no longer running".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "ASR worker dropped finish reply".to_string())?
    }

    pub fn cancel(&self) {
        self.send(AsrCommand::Cancel);
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(AsrCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AsrEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, join: bool) -> Word {
        Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.1,
            join,
        }
    }

    #[test]
    fn join_words_handles_spaces_join_flags_cyrillic_and_latin() {
        let words = vec![
            word("Привет,", false),
            word("local", false),
            word("voice", false),
            word("дик", false),
            word("товка!", true),
        ];
        assert_eq!(join_words(&words), "Привет, local voice диктовка!");

        let cjk_like = vec![word("你", false), word("好", true), word("world.", false)];
        assert_eq!(join_words(&cjk_like), "你好 world.");

        assert_eq!(join_words(&[]), "");
    }

    #[test]
    fn postprocess_text_strips_ellipsis_and_preserves_punctuation() {
        assert_eq!(postprocess_text("  Привет...  ", true), "Привет");
        assert_eq!(postprocess_text("Hello world…", true), "Hello world");
        assert_eq!(postprocess_text("Nested... … ", true), "Nested");
        assert_eq!(postprocess_text("Keep ellipsis...", false), "Keep ellipsis...");

        assert_eq!(postprocess_text("Done.", true), "Done.");
        assert_eq!(postprocess_text("Ready?", true), "Ready?");
        assert_eq!(postprocess_text("Great!", true), "Great!");
        assert_eq!(postprocess_text("Wait!...", true), "Wait!");

        assert_eq!(postprocess_text("", true), "");
        assert_eq!(postprocess_text("   \t\n ", true), "");
        assert_eq!(postprocess_text("   ... ", true), "");
    }

    #[test]
    fn strip_trailing_period_preserves_abbreviations_and_internal_dots() {
        assert_eq!(strip_trailing_period("Привет мир."), "Привет мир");
        assert_eq!(strip_trailing_period("Привет. Мир."), "Привет. Мир");
        assert_eq!(strip_trailing_period("1.0."), "1.0");
        assert_eq!(strip_trailing_period("github.com."), "github.com");
        assert_eq!(strip_trailing_period("Готово?"), "Готово?");
        assert_eq!(strip_trailing_period("Ура!"), "Ура!");
        assert_eq!(strip_trailing_period("Жди..."), "Жди...");
        assert_eq!(strip_trailing_period("Жди.."), "Жди..");
        assert_eq!(strip_trailing_period("Жди…"), "Жди…");
        assert_eq!(strip_trailing_period("."), ".");

        // Preserved dotted abbreviations
        assert_eq!(strip_trailing_period("и т.д."), "и т.д.");
        assert_eq!(strip_trailing_period("и т.п."), "и т.п.");
        assert_eq!(strip_trailing_period("for example e.g."), "for example e.g.");
        assert_eq!(strip_trailing_period("that is i.e."), "that is i.e.");
        assert_eq!(strip_trailing_period("in the U.S."), "in the U.S.");
        assert_eq!(strip_trailing_period("at 9 a.m."), "at 9 a.m.");
    }

    #[test]
    fn unified_transform_pipeline_runs_ellipsis_period_then_replacements() {
        let replacements = ReplacementEngine::from_pairs([
            ("тайни аср", "tinyasr"),
            ("т.д.", "так далее"),
        ]);

        assert_eq!(
            transform_dictation_text("  Привет тайни аср.... ", true, true, &replacements),
            "Привет tinyasr"
        );
        // If period removal runs first on "Привет мир...", ellipsis removal strips "..." first -> "Привет мир".
        assert_eq!(
            transform_dictation_text("Привет Тайни Аср. ...", true, true, &replacements),
            "Привет tinyasr"
        );
        // Multi-sentence keeps internal dot, strips trailing dot, applies replacement.
        assert_eq!(
            transform_dictation_text("Тайни аср работает. Отлично.", true, true, &replacements),
            "tinyasr работает. Отлично"
        );
        // Abbreviation preserved and replaceable if rule exists.
        assert_eq!(
            transform_dictation_text("Яблоки, груши и т.д.", true, true, &replacements),
            "Яблоки, груши и так далее"
        );
        // When strip_period is false, trailing period stays.
        assert_eq!(
            transform_dictation_text("Привет тайни аср.", true, false, &replacements),
            "Привет tinyasr."
        );
    }

    #[test]
    fn snapshot_tracks_committed_volatile_decided_and_language() {
        let mut committed = Vec::new();
        let mut open = Vec::new();
        let mut tail = Vec::new();
        let mut has_redecoded = false;
        let mut detected_lang: Option<String> = None;
        let mut last = AsrSnapshot::default();
        let (tx, rx) = mpsc::channel();
        let replacements = ReplacementEngine::from_pairs([("привет", "Привет!"), ("мир", "World")]);

        // RuEn before redecode: decided == false, yet volatile shows words for HUD preview
        apply_events(
            vec![Event::Partial {
                open: vec![],
                tail: vec![word("Привет", false), word("мир...", false)],
            }],
            &mut committed,
            &mut open,
            &mut tail,
            &mut has_redecoded,
            false,
            &mut detected_lang,
            true,
            &replacements,
            &mut last,
            &tx,
            true,
        );
        let s0 = rx.recv().expect("volatile preview before decided");
        assert!(!s0.decided);
        assert_eq!(s0.committed, "");
        assert_eq!(s0.volatile, "Привет! World");
        assert_eq!(s0.full_text, "Привет! World");
        assert_eq!(s0.live_stable, "");

        // Single-lang is decided immediately
        let single_snap = build_snapshot(
            &[],
            &[],
            &[
                word("Hello", false),
                word("world...", false),
                word("now", false),
            ],
            false,
            true,
            Some("en"),
            true,
            &ReplacementEngine::default(),
        );
        assert!(single_snap.decided);
        assert_eq!(single_snap.language.as_deref(), Some("en"));
        assert_eq!(single_snap.committed, "");
        assert_eq!(single_snap.volatile, "Hello world now");
        assert_eq!(single_snap.live_stable, "Hello world");

        // Mid-stream period on committed sentence is preserved (never stripped mid-stream)
        let live_period = build_snapshot(
            &[word("Готово.", false)],
            &[],
            &[],
            true,
            false,
            Some("ru"),
            true,
            &ReplacementEngine::default(),
        );
        assert!(live_period.decided);
        assert_eq!(live_period.committed, "Готово.");
        assert_eq!(live_period.volatile, "");
        assert_eq!(live_period.full_text, "Готово.");

        // Event::Partial with open or Event::Language marks decided = true
        apply_events(
            vec![
                Event::Language("ru".to_string()),
                Event::Partial {
                    open: vec![word("Привет...", false)],
                    tail: vec![word("как…", false), word("де", false)],
                },
            ],
            &mut committed,
            &mut open,
            &mut tail,
            &mut has_redecoded,
            false,
            &mut detected_lang,
            true,
            &ReplacementEngine::default(),
            &mut last,
            &tx,
            true,
        );
        let snap1 = rx.recv().expect("snapshot after open partial");
        assert!(snap1.decided);
        assert_eq!(snap1.language.as_deref(), Some("ru"));
        assert_eq!(snap1.committed, "");
        assert_eq!(snap1.volatile, "Привет как де");
        assert_eq!(snap1.full_text, "Привет как де");

        // Event::Commit moves words from volatile into committed
        apply_events(
            vec![Event::Commit(vec![word("Сегодня", false), word("погода.", false)])],
            &mut committed,
            &mut open,
            &mut tail,
            &mut has_redecoded,
            false,
            &mut detected_lang,
            true,
            &ReplacementEngine::default(),
            &mut last,
            &tx,
            true,
        );
        let snap2 = rx.recv().expect("snapshot after commit");
        assert!(snap2.decided);
        assert_eq!(snap2.committed, "Сегодня погода.");
        assert_eq!(snap2.volatile, "");
        assert_eq!(snap2.full_text, "Сегодня погода.");

        // Next open phrase populates volatile while keeping committed intact
        apply_events(
            vec![Event::Partial {
                open: vec![word("отличная", false)],
                tail: vec![word("сейчас", false)],
            }],
            &mut committed,
            &mut open,
            &mut tail,
            &mut has_redecoded,
            false,
            &mut detected_lang,
            true,
            &ReplacementEngine::default(),
            &mut last,
            &tx,
            true,
        );
        let snap3 = rx.recv().expect("snapshot with committed + volatile");
        assert_eq!(snap3.committed, "Сегодня погода.");
        assert_eq!(snap3.volatile, "отличная сейчас");
        assert_eq!(snap3.full_text, "Сегодня погода. отличная сейчас");
    }
}
