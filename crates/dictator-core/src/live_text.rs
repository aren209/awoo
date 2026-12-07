//! Authentic macOS `TelegramMessenger/Dictator` monotonic live dictation algorithms:
//! - [`join_fragments`] (`DictationLanguageText.join`)
//! - [`join_continuation`] (`DictationText.join`)
//! - [`remainder`] (`DictationLanguageText.remainder` + 3->2->1-word suffix anchors)
//! - [`StableWords`] (`DictationStableWords`, 2-step confirmation prefix excluding trailing word)
//! - [`MonotonicLiveTyping`] (`DictationLiveTyping`, strictly monotonic zero-backspace typing)

const OPENING_FRAGMENT: &[char] = &['(', '[', '{', '«', '“', '‘', '"', '\'', '@', '#', '/'];
const CLOSING_FRAGMENT: &[char] = &[
    '.', ',', '!', '?', ';', ':', ')', ']', '}', '»', '”', '’', '…',
];

const CONT_OPENING: &[char] = &['(', '[', '{'];
const CONT_CLOSING: &[char] = &[',', '.', '?', '!', ';', ':', ')', ']', '}'];
const TRAILING_CLOSERS: &[char] = &['\'', '"', ')', ']', '}'];

const LOWERCASE_OPENERS: &[&str] = &[
    "a", "an", "and", "as", "because", "but", "for", "if", "nor", "or", "so", "the", "then",
    "though", "to", "when", "while", "yet",
];

/// Trims leading and trailing whitespace/newlines.
pub fn clean(text: &str) -> String {
    text.trim().to_string()
}

/// Joins two recognized transcript fragments with natural spacing around punctuation.
pub fn join_fragments(head: &str, tail: &str) -> String {
    let (Some(last), Some(first)) = (head.chars().last(), tail.chars().next()) else {
        return format!("{head}{tail}");
    };
    if last.is_whitespace()
        || first.is_whitespace()
        || CLOSING_FRAGMENT.contains(&first)
        || OPENING_FRAGMENT.contains(&last)
    {
        format!("{head}{tail}")
    } else {
        format!("{head} {tail}")
    }
}

/// Returns `true` if `text` ends with sentence-terminating punctuation (`.`, `?`, or `!`).
pub fn ends_sentence(text: &str) -> bool {
    let mut trimmed = text.trim_end();
    loop {
        let next = trimmed.trim_end_matches(|c| TRAILING_CLOSERS.contains(&c));
        if next.len() == trimmed.len() {
            break;
        }
        trimmed = next;
    }
    matches!(trimmed.chars().last(), Some('.' | '?' | '!'))
}

fn starts_with_opener(text: &str) -> bool {
    let word: String = text
        .chars()
        .take_while(|c| c.is_alphabetic() || *c == '\'')
        .collect();
    if word.is_empty() {
        return false;
    }
    let lower = word.to_lowercase();
    LOWERCASE_OPENERS.contains(&lower.as_str())
}

fn set_initial_case(text: &str, uppercase: bool) -> String {
    let Some((byte_idx, ch)) = text.char_indices().find(|(_, c)| c.is_alphabetic()) else {
        return text.to_string();
    };
    let ch_len = ch.len_utf8();
    if uppercase && ch.is_lowercase() {
        let up: String = ch.to_uppercase().collect();
        let mut out = String::with_capacity(text.len() + up.len());
        out.push_str(&text[..byte_idx]);
        out.push_str(&up);
        out.push_str(&text[byte_idx + ch_len..]);
        out
    } else if !uppercase && ch.is_uppercase() && starts_with_opener(&text[byte_idx..]) {
        let low: String = ch.to_lowercase().collect();
        let mut out = String::with_capacity(text.len() + low.len());
        out.push_str(&text[..byte_idx]);
        out.push_str(&low);
        out.push_str(&text[byte_idx + ch_len..]);
        out
    } else {
        text.to_string()
    }
}

/// Joins a new dictation chunk onto `previous` text, adjusting spacing and initial casing.
pub fn join_continuation(previous: &str, next: &str) -> String {
    let mut joined = set_initial_case(next, ends_sentence(previous));
    let needs_space = previous
        .chars()
        .last()
        .is_some_and(|c| !c.is_whitespace() && !CONT_OPENING.contains(&c))
        && joined
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace() && !CONT_CLOSING.contains(&c));
    if needs_space {
        joined.insert(0, ' ');
    }
    joined
}

fn comparable(word: &str) -> String {
    word.to_lowercase()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

fn words_equivalent(a: &str, b: &str) -> bool {
    let bn = comparable(b);
    if bn.is_empty() {
        a == b
    } else {
        comparable(a) == bn
    }
}

fn best_anchor_match(
    keys: &[String],
    anchor: &[String],
    target_end: usize,
    max_end_drift: Option<usize>,
) -> Option<usize> {
    let len = anchor.len();
    if len == 0 || keys.len() < len {
        return None;
    }
    (0..=keys.len() - len)
        .filter(|&index| {
            let end = index + len;
            keys[index..end] == anchor[..]
                && max_end_drift.is_none_or(|lim| end.abs_diff(target_end) <= lim)
        })
        .min_by_key(|&index| {
            let end = index + len;
            (end.abs_diff(target_end), std::cmp::Reverse(index))
        })
}

fn anchored_remainder_with_bounds(
    transcript: &str,
    consumed: &str,
    min_len: usize,
    max_len: usize,
    max_end_drift: Option<usize>,
) -> Option<String> {
    let prev: Vec<&str> = consumed.split_whitespace().collect();
    let current: Vec<&str> = transcript.split_whitespace().collect();
    if prev.is_empty() || current.is_empty() {
        return None;
    }
    let keys: Vec<String> = current.iter().map(|w| comparable(w)).collect();
    let hi = max_len.min(prev.len());
    if hi < min_len {
        return None;
    }

    for len in (min_len..=hi).rev() {
        let anchor: Vec<String> = prev[prev.len() - len..]
            .iter()
            .map(|w| comparable(w))
            .collect();
        if !anchor.iter().all(|a| !a.is_empty()) || (len < 2 && anchor[0].chars().count() < 4) {
            continue;
        }
        if let Some(index) = best_anchor_match(&keys, &anchor, prev.len(), max_end_drift) {
            let end = index + len;
            if end >= current.len() {
                return Some(String::new());
            }
            return Some(format!(" {}", current[end..].join(" ")));
        }
    }
    None
}

fn anchored_remainder(transcript: &str, consumed: &str) -> Option<String> {
    anchored_remainder_with_bounds(transcript, consumed, 1, 3, None)
}

fn chunk_anchored_remainder(transcript: &str, consumed: &str) -> Option<String> {
    anchored_remainder_with_bounds(transcript, consumed, 2, 3, Some(6))
        .or_else(|| lookback_anchored_remainder(transcript, consumed))
        .or_else(|| anchored_remainder_with_bounds(transcript, consumed, 1, 1, Some(2)))
}

fn lookback_anchored_remainder(transcript: &str, consumed: &str) -> Option<String> {
    let prev: Vec<&str> = consumed.split_whitespace().collect();
    let current: Vec<&str> = transcript.split_whitespace().collect();
    if prev.is_empty() || current.is_empty() {
        return None;
    }
    let keys: Vec<String> = current.iter().map(|w| comparable(w)).collect();

    for skip in 1..=2usize {
        if prev.len() <= skip {
            continue;
        }
        let prefix_end = prev.len() - skip;
        for len in (2..=3.min(prefix_end)).rev() {
            let anchor: Vec<String> = prev[prefix_end - len..prefix_end]
                .iter()
                .map(|w| comparable(w))
                .collect();
            if !anchor.iter().all(|a| !a.is_empty()) {
                continue;
            }
            if let Some(index) = best_anchor_match(&keys, &anchor, prefix_end, Some(6)) {
                let end_after_skip = index + len + skip;
                if end_after_skip >= current.len() {
                    return Some(String::new());
                }
                return Some(format!(" {}", current[end_after_skip..].join(" ")));
            }
        }
    }
    None
}

fn word_byte_spans(s: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if let Some(st) = start.take() {
                spans.push((st, idx, &s[st..idx]));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(st) = start {
        spans.push((st, s.len(), &s[st..]));
    }
    spans
}

fn normalized_prefix_remainder(transcript: &str, consumed: &str) -> Option<String> {
    let prev: Vec<&str> = consumed.split_whitespace().collect();
    let current = word_byte_spans(transcript);
    if prev.is_empty() || current.len() < prev.len() {
        return None;
    }
    let prev_keys: Vec<String> = prev.iter().map(|w| comparable(w)).collect();
    let cur_keys: Vec<String> = current[..prev.len()]
        .iter()
        .map(|(_, _, w)| comparable(w))
        .collect();
    if prev_keys.iter().any(|k| k.is_empty()) || cur_keys != prev_keys {
        return None;
    }
    let boundary = current[prev.len() - 1].1;
    Some(transcript[boundary..].to_string())
}

/// Computes only the untyped suffix of `transcript` after `after_consumed`,
/// falling back to 3->2->1-word suffix anchors if the finalized prefix diverged.
pub fn remainder(transcript: &str, after_consumed: &str) -> String {
    if let Some(rest) = transcript.strip_prefix(after_consumed) {
        return rest.to_string();
    }
    if let Some(anchored) = anchored_remainder(transcript, after_consumed) {
        return anchored;
    }
    let previous: Vec<&str> = after_consumed.split_whitespace().collect();
    if previous.is_empty() {
        return transcript.to_string();
    }
    let current = word_byte_spans(transcript);
    if current.len() < previous.len() {
        return String::new();
    }
    let (last_start, last_end, last_word) = current[previous.len() - 1];
    let prev_last = previous[previous.len() - 1];
    let boundary = if last_word.starts_with(prev_last) {
        last_start + prev_last.len()
    } else {
        last_end
    };
    transcript[boundary..].to_string()
}

/// Tracks contiguous word-prefix stability over streaming `volatile` updates.
///
/// Mirrors `DictationStableWords` from macOS: requires `CONFIRMATIONS = 2` unchanged
/// observations per word in a contiguous prefix and always excludes the trailing word.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StableWords {
    last_committed: String,
    previous: Vec<String>,
    counts: Vec<usize>,
}

impl StableWords {
    pub const CONFIRMATIONS: usize = 2;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.last_committed.clear();
        self.previous.clear();
        self.counts.clear();
    }

    /// Returns `committed` joined with the stable contiguous prefix of `volatile`.
    pub fn typeable(&mut self, committed: &str, volatile: &str) -> String {
        let head = clean(committed);
        let words: Vec<String> = volatile.split_whitespace().map(str::to_string).collect();

        // When `Event::Commit` advances a finished sentence from `volatile` into `committed`,
        // shift `previous`/`counts` left by the committed slice so the next sentence keeps its counts.
        if head != self.last_committed {
            if words.is_empty() {
                self.previous.clear();
                self.counts.clear();
            } else {
                let added_words = head
                    .split_whitespace()
                    .count()
                    .saturating_sub(self.last_committed.split_whitespace().count());
                if added_words > 0 && self.previous.len() > 1 {
                    let best_shift = (1..self.previous.len())
                        .filter(|&shift| {
                            let check_len = words.len().min(self.previous.len() - shift).min(2);
                            check_len > 0
                                && (0..check_len).all(|i| {
                                    words_equivalent(&self.previous[shift + i], &words[i])
                                })
                        })
                        .min_by_key(|&shift| shift.abs_diff(added_words));
                    if let Some(shift) = best_shift {
                        self.previous.drain(..shift);
                        self.counts.drain(..shift);
                    }
                }
            }
            self.last_committed = head.clone();
        }

        let mut next = Vec::with_capacity(words.len());
        for (index, word) in words.iter().enumerate() {
            let prev_unchanged = index == 0 || next[index - 1] > 0;
            let unchanged = prev_unchanged
                && self
                    .previous
                    .get(index)
                    .is_some_and(|prev| words_equivalent(prev, word));
            let count = if unchanged {
                self.counts.get(index).copied().unwrap_or(0) + 1
            } else {
                0
            };
            next.push(count);
        }
        self.previous = words;
        self.counts = next;

        let mut stable: Vec<&str> = Vec::new();
        for index in 0..self.previous.len().saturating_sub(1) {
            if self.counts[index] >= Self::CONFIRMATIONS && stable.len() == index {
                stable.push(&self.previous[index]);
            } else {
                break;
            }
        }

        if stable.is_empty() {
            head
        } else {
            clean(&join_fragments(&head, &stable.join(" ")))
        }
    }
}

/// Strictly monotonic append-only live typer matching macOS `DictationLiveTyping`.
///
/// Never issues backspaces: if a transcript revision contradicts already-typed text,
/// `halted` becomes `true` until finalization reconciles the remaining tail.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MonotonicLiveTyping {
    source: String,
    typed: String,
    halted: bool,
    previous: Option<String>,
    sent_words: usize,
}

impl MonotonicLiveTyping {
    /// Character threshold above which remaining text is pasted via clipboard instead of keystrokes.
    pub const PASTE_THRESHOLD: usize = 240;

    pub fn new(previous: Option<String>) -> Self {
        Self {
            previous,
            ..Self::default()
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn typed(&self) -> &str {
        &self.typed
    }

    pub fn sent_words(&self) -> usize {
        self.sent_words
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    pub fn halt(&mut self) {
        self.halted = true;
    }

    /// Computes the next delta chunk to append, or `None` if nothing new or halted.
    pub fn chunk(&mut self, committed: &str) -> Option<String> {
        if self.halted {
            return None;
        }
        let committed = clean(committed);
        if committed.is_empty() {
            return None;
        }
        let prev_word_count = self.source.split_whitespace().count();
        let cur_word_count = committed.split_whitespace().count();
        let recovered: Option<String>;
        let addition: &str = if self.source.is_empty() {
            committed.as_str()
        } else if let Some(rest) = committed.strip_prefix(&self.source) {
            rest
        } else if let Some(rest) = normalized_prefix_remainder(&committed, &self.source)
            .or_else(|| chunk_anchored_remainder(&committed, &self.source))
        {
            recovered = Some(rest);
            recovered.as_deref().unwrap_or("")
        } else {
            let current_spans = word_byte_spans(&committed);
            if current_spans.len() <= prev_word_count + 1 {
                return None;
            }
            let last_idx = prev_word_count.saturating_sub(1);
            let boundary = current_spans
                .get(last_idx)
                .map_or(committed.len(), |sp| sp.1);
            &committed[boundary..]
        };

        if clean(addition).is_empty() {
            if cur_word_count >= prev_word_count {
                self.source = committed;
            }
            return None;
        }

        let text = if self.typed.is_empty() {
            match &self.previous {
                Some(prev) => join_continuation(prev, &clean(addition)),
                None => clean(addition),
            }
        } else {
            spaced_after(&self.typed, addition)
        };

        self.source = committed;
        self.typed.push_str(&text);
        self.sent_words = self.typed.split_whitespace().count();
        Some(text)
    }

    /// Computes the remaining final tail to append or paste after dictation stops.
    pub fn remainder(&mut self, final_text: &str) -> String {
        let final_clean = clean(final_text);
        if self.typed.is_empty() {
            let text = match &self.previous {
                Some(prev) => join_continuation(prev, &final_clean),
                None => final_clean.clone(),
            };
            self.typed.push_str(&text);
            self.source = final_clean;
            self.sent_words = self.typed.split_whitespace().count();
            return text;
        }
        let rest = remainder(&final_clean, &self.source);
        if clean(&rest).is_empty() {
            return String::new();
        }
        let text = spaced_after(&self.typed, &rest);
        self.typed.push_str(&text);
        self.source = final_clean;
        self.sent_words = self.typed.split_whitespace().count();
        text
    }

    /// Returns `true` when remaining text should be pasted rather than typed char-by-char.
    pub fn should_paste(text: &str) -> bool {
        text.chars().count() > Self::PASTE_THRESHOLD
    }
}

fn spaced_after(head: &str, tail: &str) -> String {
    let joined = join_fragments(head, tail);
    joined.get(head.len()..).unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_fragments_respects_punctuation_and_opening_quotes() {
        assert_eq!(join_fragments("Привет", "мир"), "Привет мир");
        assert_eq!(join_fragments("Привет", ","), "Привет,");
        assert_eq!(join_fragments("Привет,", "мир"), "Привет, мир");
        assert_eq!(join_fragments("(", "тест"), "(тест");
        assert_eq!(join_fragments("тест", ")"), "тест)");
        assert_eq!(join_fragments("", "слово"), "слово");
    }

    #[test]
    fn join_continuation_handles_sentence_casing_and_spacing() {
        assert_eq!(join_continuation("Первое предложение.", "второе"), " Второе");
        assert_eq!(join_continuation("Hello", "And then"), " and then");
        assert_eq!(join_continuation("Done!", "great"), " Great");
        assert_eq!(join_continuation("Wait", ","), ",");
        assert_eq!(join_continuation("(", "inside"), "inside");
    }

    #[test]
    fn stable_words_requires_two_confirmations_and_drops_trailing_word() {
        let mut sw = StableWords::new();
        // Step 0 (count 0)
        assert_eq!(sw.typeable("", "Привет как де"), "");
        // Step 1 ("Привет", "как" -> count 1; "дела", "сейчас" -> count 0)
        assert_eq!(sw.typeable("", "Привет как дела сейчас"), "");
        // Step 2 ("Привет", "как" -> count 2; "дела", "сейчас" -> count 1; "будет" -> 0)
        assert_eq!(
            sw.typeable("", "Привет как дела сейчас будет"),
            "Привет как"
        );
        // Step 3: "дела" & "сейчас" reach count 2, "точно" dropped as trailing
        assert_eq!(
            sw.typeable("Готово.", "Привет как дела сейчас точно"),
            "Готово. Привет как дела сейчас"
        );
    }

    #[test]
    fn stable_words_resets_suffix_after_mid_phrase_revision() {
        let mut sw = StableWords::new();
        assert_eq!(sw.typeable("", "Раз два три четыре"), "");
        assert_eq!(sw.typeable("", "Раз два три четыре"), "");
        assert_eq!(sw.typeable("", "Раз два три четыре"), "Раз два три");

        // Second word changes -> prefix stops at index 1 ("Раз"), later words reset count
        assert_eq!(sw.typeable("", "Раз ДВЕ три четыре пять"), "Раз");
        assert_eq!(sw.typeable("", "Раз ДВЕ три четыре пять"), "Раз");
        assert_eq!(
            sw.typeable("", "Раз ДВЕ три четыре пять шесть"),
            "Раз ДВЕ три четыре пять"
        );
    }

    #[test]
    fn stable_words_tolerates_punctuation_and_case_edits_but_resets_on_word_change() {
        let mut sw = StableWords::new();
        assert_eq!(sw.typeable("", "Привет как де"), "");
        assert_eq!(sw.typeable("", "привет, как дела сейчас"), "");
        assert_eq!(
            sw.typeable("", "Привет, Как дела сейчас будет"),
            "Привет, Как"
        );
    }

    #[test]
    fn monotonic_live_typing_never_backspaces_and_recovers_at_remainder() {
        let mut typer = MonotonicLiveTyping::new(None);
        assert_eq!(typer.chunk("Привет мир"), Some("Привет мир".to_string()));
        assert_eq!(typer.sent_words(), 2);

        // Pure append
        assert_eq!(
            typer.chunk("Привет мир как"),
            Some(" как".to_string())
        );
        assert_eq!(typer.sent_words(), 3);

        // Punctuation/casing revision on already-typed prefix does not halt typing.
        assert_eq!(
            typer.chunk("Привет, мир, как дела"),
            Some(" дела".to_string())
        );
        assert!(!typer.is_halted());
        assert_eq!(typer.typed(), "Привет мир как дела");

        // Mid-stream edit that keeps an anchored tail recovers cleanly without halting.
        assert_eq!(typer.chunk("Привет всем как дела сегодня"), Some(" сегодня".to_string()));
        assert!(!typer.is_halted());
        assert_eq!(typer.typed(), "Привет мир как дела сегодня");

        // Punctuation-only tweak on current source updates source without halting or emitting text.
        assert_eq!(typer.chunk("Привет всем как дела, сегодня!"), None);
        assert!(!typer.is_halted());

        // Short unanchored divergence waits without permanently halting live typing.
        assert_eq!(typer.chunk("Совершенно другой оборот речи вслух"), None);
        assert!(!typer.is_halted());

        // Once speech grows (+2 words beyond source), lookback/boundary recovery resumes automatically.
        assert_eq!(
            typer.chunk("Совершенно другой оборот речи вслух и дальше"),
            Some(" и дальше".to_string())
        );
        assert!(!typer.is_halted());
        assert_eq!(typer.typed(), "Привет мир как дела сегодня и дальше");

        // External halt (e.g. focus lost) permanently stops chunk(), while remainder() still reconciles tail.
        typer.halt();
        assert_eq!(
            typer.chunk("Совершенно другой оборот речи вслух и дальше идёт"),
            None
        );
        assert!(typer.is_halted());

        let rem = typer.remainder("Совершенно другой оборот речи вслух и дальше идёт вперёд");
        assert_eq!(rem, " идёт вперёд");
        assert_eq!(
            typer.typed(),
            "Привет мир как дела сегодня и дальше идёт вперёд"
        );
        assert_eq!(typer.sent_words(), 9);
    }

    #[test]
    fn stable_words_preserves_counts_across_sentence_commit_shift() {
        let mut sw = StableWords::new();
        assert_eq!(sw.typeable("", "Первое предложение готово. Второе уже"), "");
        assert_eq!(sw.typeable("", "Первое предложение готово. Второе уже идёт"), "");
        assert_eq!(
            sw.typeable("", "Первое предложение готово. Второе уже идёт дальше"),
            "Первое предложение готово. Второе уже"
        );
        // Sentence 1 commits via Event::Commit; Sentence 2 keeps its accumulated confirmations
        // so "идёт" reaches CONFIRMATIONS immediately instead of restarting from 0.
        assert_eq!(
            sw.typeable(
                "Первое предложение готово.",
                "Второе уже идёт дальше стабильно"
            ),
            "Первое предложение готово. Второе уже идёт"
        );
    }

    #[test]
    fn monotonic_live_typing_survives_shrink_repeated_phrases_and_tail_word_edits() {
        let mut typer = MonotonicLiveTyping::new(None);
        assert_eq!(
            typer.chunk("Раз два три четыре пять проверка"),
            Some("Раз два три четыре пять проверка".to_string())
        );
        // Transient shrink (e.g. shorter typeable right around commit) must not halt or shrink source.
        assert_eq!(typer.chunk("Раз два три"), None);
        assert!(!typer.is_halted());

        // Speaking a repeated phrase must still anchor sequentially near previous end, not freeze.
        assert_eq!(
            typer.chunk("Раз два три четыре пять проверка. Говорю разные слова. Раз два три четыре"),
            Some(". Говорю разные слова. Раз два три четыре".to_string())
        );

        // Revise the trailing word ("четыре" -> "4") while continuing into a new sentence -> resumes via lookback!
        assert_eq!(
            typer.chunk(
                "Раз два три четыре пять проверка. Говорю разные слова. Раз два три 4. Новое предложение начинается"
            ),
            Some(" Новое предложение начинается".to_string())
        );
        assert!(!typer.is_halted());
    }

    #[test]
    fn monotonic_live_typing_with_previous_continuation_and_paste_threshold() {
        let mut typer = MonotonicLiveTyping::new(Some("Первое предложение.".to_string()));
        assert_eq!(typer.chunk("второе слово"), Some(" Второе слово".to_string()));
        assert_eq!(typer.sent_words(), 2);

        let long_text: String = "а".repeat(MonotonicLiveTyping::PASTE_THRESHOLD + 1);
        assert!(MonotonicLiveTyping::should_paste(&long_text));
        let short_text: String = "а".repeat(MonotonicLiveTyping::PASTE_THRESHOLD);
        assert!(!MonotonicLiveTyping::should_paste(&short_text));
    }

    #[test]
    fn remainder_uses_3_2_1_word_anchors_and_word_boundary_fallback() {
        assert_eq!(remainder("Один два три четыре", "Один два"), " три четыре");
        assert_eq!(
            remainder("Раз длинная, строка, два три четыре", "Раз длинная строка"),
            " два три четыре"
        );
        assert_eq!(
            remainder("Какой-то длинный текст, слово дальше идёт", "Совсем другое слово"),
            " дальше идёт"
        );
        // Word-count boundary: partial prefix match completes word; non-prefix skips word
        assert_eq!(remainder("Ну давай так", "Но да"), "вай так");
        assert_eq!(remainder("Ну хорошо так", "Но да"), " так");
    }
}
