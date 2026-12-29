use std::mem::size_of;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::hotkey::{release_lctrl_if_held, INJECTED_MAGIC};

const COALESCE_INTERVAL: Duration = Duration::from_millis(85);
const BACKSPACE_CHUNK_MAX: usize = 12;
const UNICODE_CHUNK_MAX_UNITS: usize = 20;
const ROLLBACK_SAFETY_FUSE_CHARS: usize = 512;
const VK_BACK_SCAN: u16 = 0x0E;

/// Replaces `\r`, `\n`, `\t`, and ASCII control characters `< 0x20` with `' '`,
/// collapses repeated spaces, and trims leading/trailing spaces.
pub fn sanitize_live_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        let c = if ch == '\r' || ch == '\n' || ch == '\t' || (ch as u32) < 0x20 {
            ' '
        } else {
            ch
        };
        if c == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Replaces control characters with `' '`, collapses repeated spaces, and trims trailing spaces
/// while preserving a leading space when appending monotonic word chunks.
pub fn sanitize_append_chunk(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        let c = if ch == '\r' || ch == '\n' || ch == '\t' || (ch as u32) < 0x20 {
            ' '
        } else {
            ch
        };
        if c == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Pure character-based longest-common-prefix diff returning `(backspaces_count, suffix_to_type)`.
///
/// Invariant: `backspaces_count <= current.chars().count()`.
pub fn compute_lcp_diff(current: &str, target: &str) -> (usize, String) {
    let mut cur_iter = current.chars();
    let mut tgt_iter = target.chars();
    let mut lcp_chars = 0usize;
    let mut lcp_bytes = 0usize;

    loop {
        match (cur_iter.next(), tgt_iter.next()) {
            (Some(a), Some(b)) if a == b => {
                lcp_chars += 1;
                lcp_bytes += b.len_utf8();
            }
            _ => break,
        }
    }

    let cur_char_count = current.chars().count();
    let backspaces = cur_char_count.saturating_sub(lcp_chars);
    let suffix = target[lcp_bytes..].to_string();
    (backspaces, suffix)
}

struct WordSpan<'a> {
    start_char: usize,
    end_char: usize,
    start_byte: usize,
    end_byte: usize,
    raw: &'a str,
    norm: String,
}

fn normalize_anchor_word(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric());
    trimmed.to_lowercase()
}

fn tokenize_word_spans(s: &str) -> Vec<WordSpan<'_>> {
    let mut spans = Vec::new();
    let mut in_word = false;
    let mut start_char = 0usize;
    let mut start_byte = 0usize;
    let mut char_idx = 0usize;

    for (byte_idx, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if in_word {
                let raw = &s[start_byte..byte_idx];
                spans.push(WordSpan {
                    start_char,
                    end_char: char_idx,
                    start_byte,
                    end_byte: byte_idx,
                    raw,
                    norm: normalize_anchor_word(raw),
                });
                in_word = false;
            }
        } else if !in_word {
            in_word = true;
            start_char = char_idx;
            start_byte = byte_idx;
        }
        char_idx += 1;
    }

    if in_word {
        let raw = &s[start_byte..];
        spans.push(WordSpan {
            start_char,
            end_char: char_idx,
            start_byte,
            end_byte: s.len(),
            raw,
            norm: normalize_anchor_word(raw),
        });
    }

    spans
}

fn str_lcp(a: &str, b: &str) -> (usize, usize) {
    let mut chars = 0usize;
    let mut bytes = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca == cb {
            chars += 1;
            bytes += cb.len_utf8();
        } else {
            break;
        }
    }
    (chars, bytes)
}

/// Computes an incremental diff capped at `max_backspaces` characters.
///
/// When the pure LCP diff would erase more than `max_backspaces` (for example due to an
/// earlier comma or capitalization change), keeps the frozen prefix in `current` and
/// realigns its tail onto `target` using word-anchor matching.
pub fn compute_bounded_diff(current: &str, target: &str, max_backspaces: usize) -> (usize, String) {
    let (raw_bs, raw_suffix) = compute_lcp_diff(current, target);
    if raw_bs <= max_backspaces {
        return (raw_bs, raw_suffix);
    }

    let cur_char_len = current.chars().count();
    let cur_words = tokenize_word_spans(current);
    let tgt_words = tokenize_word_spans(target);
    if cur_words.is_empty() || tgt_words.is_empty() {
        return (0, String::new());
    }

    for ci in (0..cur_words.len()).rev() {
        let tail_chars = cur_char_len.saturating_sub(cur_words[ci].end_char);
        if tail_chars > max_backspaces {
            break;
        }
        let c_norm = &cur_words[ci].norm;
        if c_norm.is_empty() {
            continue;
        }

        let lo = ci.saturating_sub(5);
        let hi = (ci + 5).min(tgt_words.len() - 1);
        let mut best_ti: Option<(bool, usize, usize)> = None;

        for ti in lo..=hi {
            if tgt_words[ti].norm != *c_norm {
                continue;
            }
            let bigram = ci >= 1
                && ti >= 1
                && !cur_words[ci - 1].norm.is_empty()
                && cur_words[ci - 1].norm == tgt_words[ti - 1].norm;
            let dist = ti.abs_diff(ci);
            let better = match best_ti {
                None => true,
                Some((best_bg, best_dist, _)) => {
                    (bigram && !best_bg) || (bigram == best_bg && dist < best_dist)
                }
            };
            if better {
                best_ti = Some((bigram, dist, ti));
            }
        }

        if let Some((_, _, ti)) = best_ti {
            let (wlcp_c, wlcp_b) = str_lcp(cur_words[ci].raw, tgt_words[ti].raw);
            let total_bs = cur_char_len.saturating_sub(cur_words[ci].start_char + wlcp_c);
            if total_bs <= max_backspaces {
                let suffix = target[tgt_words[ti].start_byte + wlcp_b..].to_string();
                if total_bs == 0 && suffix.is_empty() {
                    return (0, String::new());
                }
                return (total_bs, suffix);
            }

            let bs = tail_chars;
            let suffix = target[tgt_words[ti].end_byte..].to_string();
            if bs == 0 && suffix.is_empty() {
                return (0, String::new());
            }
            return (bs, suffix);
        }
    }

    (0, String::new())
}

/// Splits `text` into UTF-16 code-unit chunks of at most `max_units` (keeping surrogate pairs intact).
fn chunk_utf16_preserving_surrogates(text: &str, max_units: usize) -> Vec<Vec<u16>> {
    let max_units = max_units.max(2);
    let mut chunks = Vec::new();
    let mut cur = Vec::with_capacity(max_units);
    let mut buf = [0u16; 2];

    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if !cur.is_empty() && cur.len() + encoded.len() > max_units {
            chunks.push(std::mem::take(&mut cur));
        }
        cur.extend_from_slice(encoded);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

fn is_foreground_hwnd(target_hwnd: isize) -> bool {
    if target_hwnd == 0 {
        return false;
    }
    let fg = unsafe { GetForegroundWindow() };
    fg.0 as isize == target_hwnd
}

enum SendErr {
    FocusLost,
    Failed(String),
}

fn send_keyboard_inputs(inputs: &[INPUT]) -> Result<(), SendErr> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        Err(SendErr::Failed(format!(
            "SendInput sent {sent}/{} events",
            inputs.len()
        )))
    } else {
        Ok(())
    }
}

fn make_vk_back_pair() -> [INPUT; 2] {
    let down = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_BACK,
                wScan: VK_BACK_SCAN,
                dwFlags: KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: INJECTED_MAGIC,
            },
        },
    };
    let up = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_BACK,
                wScan: VK_BACK_SCAN,
                dwFlags: KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: INJECTED_MAGIC,
            },
        },
    };
    [down, up]
}

fn make_unicode_pair(unit: u16) -> [INPUT; 2] {
    let down = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE,
                time: 0,
                dwExtraInfo: INJECTED_MAGIC,
            },
        },
    };
    let up = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: INJECTED_MAGIC,
            },
        },
    };
    [down, up]
}

fn send_backspaces_checked(target_hwnd: isize, mut remaining: usize) -> Result<(), SendErr> {
    while remaining > 0 {
        if !is_foreground_hwnd(target_hwnd) {
            return Err(SendErr::FocusLost);
        }
        let chunk = remaining.min(BACKSPACE_CHUNK_MAX);
        let mut inputs = Vec::with_capacity(chunk * 2);
        for _ in 0..chunk {
            inputs.extend_from_slice(&make_vk_back_pair());
        }
        send_keyboard_inputs(&inputs)?;
        remaining -= chunk;
        if remaining > 0 {
            thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

fn send_unicode_checked(target_hwnd: isize, suffix: &str) -> Result<(), SendErr> {
    let chunks = chunk_utf16_preserving_surrogates(suffix, UNICODE_CHUNK_MAX_UNITS);
    let total = chunks.len();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if !is_foreground_hwnd(target_hwnd) {
            return Err(SendErr::FocusLost);
        }
        // With Ctrl down the target app drops spaces and punctuation and runs shortcuts.
        if release_lctrl_if_held() {
            log::warn!("Left Ctrl was held during live typing; released it");
        }
        let mut inputs = Vec::with_capacity(chunk.len() * 2);
        for unit in chunk {
            inputs.extend_from_slice(&make_unicode_pair(unit));
        }
        send_keyboard_inputs(&inputs)?;
        if idx + 1 < total {
            thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(())
}

/// Outcome of an incremental [`LiveInjector::apply_diff`] update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveInjectResult {
    NoOp,
    Applied { typed_suffix: String },
    Elevated,
    FocusLost,
    Error(String),
}

/// Sends a single pre-sanitized monotonic text piece to `target_hwnd` if still focused.
pub(crate) fn send_unicode_to_hwnd(target_hwnd: isize, text: &str) -> LiveInjectResult {
    let clean = sanitize_append_chunk(text);
    if clean.is_empty() {
        return LiveInjectResult::NoOp;
    }
    match send_unicode_checked(target_hwnd, &clean) {
        Ok(()) => LiveInjectResult::Applied {
            typed_suffix: clean,
        },
        Err(SendErr::FocusLost) => LiveInjectResult::FocusLost,
        Err(SendErr::Failed(e)) => LiveInjectResult::Error(e),
    }
}

/// Stateful incremental Unicode injector targeting a single foreground HWND.
pub struct LiveInjector {
    target_hwnd: isize,
    is_elevated: bool,
    confirmed: bool,
    aborted: bool,
    injected_text: String,
    last_emit: Option<Instant>,
}

impl LiveInjector {
    pub fn new(target_hwnd: isize, is_elevated: bool) -> Self {
        Self {
            target_hwnd,
            is_elevated,
            confirmed: false,
            aborted: false,
            injected_text: String::new(),
            last_emit: None,
        }
    }

    /// Unlocks live typing once the hold threshold (`ConfirmHold`) or lock (`PromoteToLocked`) is reached.
    pub fn confirm(&mut self) {
        self.confirmed = true;
    }

    pub fn is_confirmed(&self) -> bool {
        self.confirmed
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted
    }

    pub fn is_elevated(&self) -> bool {
        self.is_elevated
    }

    pub fn target_hwnd(&self) -> isize {
        self.target_hwnd
    }

    pub fn injected_text(&self) -> &str {
        &self.injected_text
    }

    /// Strictly monotonic zero-backspace append of a word/phrase chunk.
    /// Never emits Backspaces and never skips chunks via time-coalescing.
    pub fn append_text(&mut self, text: &str, force: bool) -> LiveInjectResult {
        if !self.confirmed && !force {
            return LiveInjectResult::NoOp;
        }
        if self.is_elevated {
            return LiveInjectResult::Elevated;
        }
        if self.aborted {
            return LiveInjectResult::FocusLost;
        }

        let clean = sanitize_append_chunk(text);
        if clean.is_empty() {
            return LiveInjectResult::NoOp;
        }

        match send_unicode_checked(self.target_hwnd, &clean) {
            Ok(()) => {
                self.injected_text.push_str(&clean);
                self.last_emit = Some(Instant::now());
                LiveInjectResult::Applied {
                    typed_suffix: clean,
                }
            }
            Err(SendErr::FocusLost) => {
                self.aborted = true;
                LiveInjectResult::FocusLost
            }
            Err(SendErr::Failed(e)) => LiveInjectResult::Error(e),
        }
    }

    /// Applies an incremental LCP diff from `self.injected_text` to `target_text`.
    ///
    /// When `force` is `false`, streaming updates are coalesced to ~85 ms intervals.
    pub fn apply_diff(&mut self, target_text: &str, force: bool) -> LiveInjectResult {
        self.apply_diff_bounded(target_text, usize::MAX, force)
    }

    /// Applies an incremental diff from `self.injected_text` to `target_text`, never
    /// issuing more than `max_backspaces` backspaces.
    pub fn apply_diff_bounded(
        &mut self,
        target_text: &str,
        max_backspaces: usize,
        force: bool,
    ) -> LiveInjectResult {
        if !self.confirmed && !force {
            return LiveInjectResult::NoOp;
        }
        if self.is_elevated {
            return LiveInjectResult::Elevated;
        }
        if self.aborted {
            return LiveInjectResult::FocusLost;
        }

        let sanitized = sanitize_live_text(target_text);
        if sanitized == self.injected_text {
            return LiveInjectResult::NoOp;
        }

        if !force {
            if let Some(last) = self.last_emit {
                if last.elapsed() < COALESCE_INTERVAL {
                    return LiveInjectResult::NoOp;
                }
            }
        }

        let (backspaces, suffix) =
            compute_bounded_diff(&self.injected_text, &sanitized, max_backspaces);
        if backspaces == 0 && suffix.is_empty() {
            return LiveInjectResult::NoOp;
        }

        if backspaces > 0 {
            match send_backspaces_checked(self.target_hwnd, backspaces) {
                Ok(()) => {
                    if !suffix.is_empty() {
                        thread::sleep(Duration::from_millis(4));
                    }
                }
                Err(SendErr::FocusLost) => {
                    self.aborted = true;
                    return LiveInjectResult::FocusLost;
                }
                Err(SendErr::Failed(e)) => return LiveInjectResult::Error(e),
            }
        }

        if !suffix.is_empty() {
            match send_unicode_checked(self.target_hwnd, &suffix) {
                Ok(()) => {}
                Err(SendErr::FocusLost) => {
                    self.aborted = true;
                    return LiveInjectResult::FocusLost;
                }
                Err(SendErr::Failed(e)) => return LiveInjectResult::Error(e),
            }
        }

        if backspaces > 0 {
            let keep_chars = self
                .injected_text
                .chars()
                .count()
                .saturating_sub(backspaces);
            let cut_byte = self
                .injected_text
                .char_indices()
                .nth(keep_chars)
                .map(|(idx, _)| idx)
                .unwrap_or(self.injected_text.len());
            self.injected_text.truncate(cut_byte);
        }
        self.injected_text.push_str(&suffix);
        self.last_emit = Some(Instant::now());
        LiveInjectResult::Applied {
            typed_suffix: suffix,
        }
    }

    /// Rolls back previously typed live text on non-silent cancellation, bounded by safety fuse `512`.
    pub fn rollback_on_cancel(&mut self) {
        if self.aborted || self.is_elevated || self.injected_text.is_empty() {
            return;
        }
        if !is_foreground_hwnd(self.target_hwnd) {
            self.aborted = true;
            return;
        }

        let count = self
            .injected_text
            .chars()
            .count()
            .min(ROLLBACK_SAFETY_FUSE_CHARS);
        match send_backspaces_checked(self.target_hwnd, count) {
            Ok(()) => {
                self.injected_text.clear();
            }
            Err(SendErr::FocusLost) => {
                self.aborted = true;
            }
            Err(SendErr::Failed(e)) => {
                log::warn!("LiveInjector rollback failed: {e}");
                self.injected_text.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_live_text_strips_controls_and_collapses_spaces() {
        assert_eq!(sanitize_live_text(""), "");
        assert_eq!(sanitize_live_text("   \r\n\t  "), "");
        assert_eq!(
            sanitize_live_text("Привет,\r\n  мир!\t\tКак\x07 дела?"),
            "Привет, мир! Как дела?"
        );
        assert_eq!(sanitize_live_text("  leading   trailing  "), "leading trailing");
        assert_eq!(
            sanitize_live_text("line1\nline2\rline3\x1fend"),
            "line1 line2 line3 end"
        );
    }

    #[test]
    fn compute_lcp_diff_covers_append_edit_cyrillic_punctuation_and_invariant() {
        // Pure append from empty
        assert_eq!(compute_lcp_diff("", "Привет"), (0, "Привет".to_string()));

        // Word append
        assert_eq!(
            compute_lcp_diff("Привет", "Привет мир"),
            (0, " мир".to_string())
        );

        // Suffix edit (Cyrillic)
        assert_eq!(
            compute_lcp_diff("Привет мир", "Привет всем"),
            (3, "всем".to_string())
        );

        // Mixed Cyrillic + Latin
        assert_eq!(
            compute_lcp_diff("Hello мир", "Hello world"),
            (3, "world".to_string())
        );

        // Punctuation revision
        assert_eq!(
            compute_lcp_diff("Готово", "Готово!"),
            (0, "!".to_string())
        );
        assert_eq!(
            compute_lcp_diff("Готово,", "Готово."),
            (1, ".".to_string())
        );

        // Clear to empty
        assert_eq!(compute_lcp_diff("Привет", ""), (6, String::new()));

        // Identical
        assert_eq!(compute_lcp_diff("Same", "Same"), (0, String::new()));

        // Invariant: backspaces <= current.chars().count()
        let samples = [
            ("", "abc"),
            ("abc", ""),
            ("Привет 🚀 мир", "Привет 🎉 все"),
            ("a", "ab"),
            ("ab", "a"),
            ("тест, один два", "тест! один"),
        ];
        for (cur, tgt) in samples {
            let (bs, suffix) = compute_lcp_diff(cur, tgt);
            assert!(
                bs <= cur.chars().count(),
                "invariant violated for ({cur:?}, {tgt:?}): bs={bs}"
            );
            let cur_chars: Vec<char> = cur.chars().collect();
            let mut reconstructed: String = cur_chars[..cur_chars.len() - bs].iter().collect();
            reconstructed.push_str(&suffix);
            assert_eq!(reconstructed, tgt);
        }
    }

    #[test]
    fn utf16_chunking_keeps_surrogate_pairs_intact() {
        // Each emoji is 2 UTF-16 code units; with max_units = 3, an emoji must never split across chunks.
        let s = "a🚀b🎉c";
        let chunks = chunk_utf16_preserving_surrogates(s, 3);
        let mut flat = Vec::new();
        for c in &chunks {
            assert!(c.len() <= 3);
            let decoded = String::from_utf16(c).expect("chunk must be valid UTF-16");
            assert!(!decoded.is_empty());
            flat.extend_from_slice(c);
        }
        assert_eq!(String::from_utf16(&flat).unwrap(), s);
    }

    #[test]
    fn unconfirmed_injector_is_noop_until_confirmed() {
        let mut inj = LiveInjector::new(0, false);
        assert!(!inj.is_confirmed());
        assert_eq!(inj.apply_diff("Привет", false), LiveInjectResult::NoOp);
        assert_eq!(inj.injected_text(), "");
        inj.confirm();
        assert!(inj.is_confirmed());
        // With target_hwnd=0, focus check safely aborts without calling SendInput.
        assert_eq!(inj.apply_diff("Привет", false), LiveInjectResult::FocusLost);
        assert!(inj.is_aborted());
    }

    fn apply_sim(buf: &mut String, bs: usize, suffix: &str) {
        let keep = buf.chars().count().saturating_sub(bs);
        let cut = buf
            .char_indices()
            .nth(keep)
            .map(|(i, _)| i)
            .unwrap_or(buf.len());
        buf.truncate(cut);
        buf.push_str(suffix);
    }

    #[test]
    fn bounded_diff_prevents_large_rollback_and_aligns_via_anchors() {
        let current = "Когда алгоритм думает что я сказал он стирает много слов";
        // Earlier comma added after "алгоритм" AND "что" changed to "чтобы" — >40 chars back!
        let target = "Когда алгоритм, думает чтобы я сказал он стирает много слов и пишет дальше";

        // Zero-backspace mode: 0 backspaces, appends only the new tail.
        let (bs0, suf0) = compute_bounded_diff(current, target, 0);
        assert_eq!(bs0, 0);
        assert_eq!(suf0, " и пишет дальше");
        let mut sim0 = current.to_string();
        apply_sim(&mut sim0, bs0, &suf0);
        assert_eq!(
            sim0,
            "Когда алгоритм думает что я сказал он стирает много слов и пишет дальше"
        );

        // Bounded mode (<= 16 backspaces): polishes last word if punctuation changed + appends.
        let target_punct = "Когда алгоритм, думает чтобы я сказал он стирает много слов, и пишет дальше";
        let (bs16, suf16) = compute_bounded_diff(current, target_punct, 16);
        assert!(bs16 <= 16);
        let mut sim16 = current.to_string();
        apply_sim(&mut sim16, bs16, &suf16);
        assert!(sim16.ends_with("много слов, и пишет дальше"));
        assert!(sim16.starts_with("Когда алгоритм думает"));
    }

    #[test]
    fn bounded_diff_disambiguates_repeated_words_with_bigram_and_tracks_sequential_updates() {
        // Repeated word "раз" appears twice; bigram "два раз" should match the second occurrence.
        let mut buf = "раз длинная строка один два раз".to_string();
        let target1 = "Раз длинная строка один два раз, три четыре";
        let (bs1, suf1) = compute_bounded_diff(&buf, target1, 16);
        assert!(bs1 <= 16);
        apply_sim(&mut buf, bs1, &suf1);
        assert_eq!(buf, "раз длинная строка один два раз, три четыре");

        // Subsequent update revises an earlier word and appends "пять".
        let target2 = "Раз, длинная строка, один, два раз, три четыре пять";
        let (bs2, suf2) = compute_bounded_diff(&buf, target2, 16);
        assert!(bs2 <= 16);
        apply_sim(&mut buf, bs2, &suf2);
        assert_eq!(buf, "раз длинная строка один два раз, три четыре пять");

        // Third update completely unmatchable prefix -> safe NoOp, preserves existing text.
        let (bs3, suf3) = compute_bounded_diff(&buf, "совсем другой текст", 16);
        assert_eq!((bs3, suf3), (0, String::new()));
    }

    #[test]
    fn sanitize_append_chunk_preserves_leading_space_and_collapses_controls() {
        assert_eq!(sanitize_append_chunk("  привет  мир\n  "), " привет мир");
        assert_eq!(sanitize_append_chunk("\t\r\n   "), "");
        assert_eq!(sanitize_append_chunk(" слово\x07 "), " слово");
        assert_eq!(sanitize_append_chunk("слово,"), "слово,");
    }

    #[test]
    fn append_text_respects_confirm_and_aborts_cleanly_without_backspaces() {
        let mut inj = LiveInjector::new(0, false);
        assert_eq!(inj.append_text(" Привет", false), LiveInjectResult::NoOp);
        inj.confirm();
        assert_eq!(inj.append_text("   ", false), LiveInjectResult::NoOp);
        assert_eq!(
            inj.append_text(" Привет", false),
            LiveInjectResult::FocusLost
        );
        assert!(inj.is_aborted());
    }
}
