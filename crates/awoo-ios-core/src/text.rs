use std::collections::HashMap;

use serde::Deserialize;
use tinyasr::Word;

#[derive(Deserialize, Default)]
struct ReplacementsFile {
    #[serde(default)]
    replacements: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    lower_chars: Vec<char>,
    replacement: String,
    starts_with_word: bool,
    ends_with_word: bool,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn compile_rules(map: &HashMap<String, String>) -> HashMap<char, Vec<CompiledRule>> {
    let mut by_first: HashMap<char, Vec<CompiledRule>> = HashMap::new();
    for (key, replacement) in map {
        if key.trim().is_empty() {
            continue;
        }
        let lower_chars: Vec<char> = key.chars().flat_map(|c| c.to_lowercase()).collect();
        let Some(&first) = lower_chars.first() else {
            continue;
        };
        let Some(&last) = lower_chars.last() else {
            continue;
        };
        by_first.entry(first).or_default().push(CompiledRule {
            starts_with_word: is_word_char(first),
            ends_with_word: is_word_char(last),
            lower_chars,
            replacement: replacement.clone(),
        });
    }

    for rules in by_first.values_mut() {
        rules.sort_by(|a, b| {
            b.lower_chars
                .len()
                .cmp(&a.lower_chars.len())
                .then_with(|| a.lower_chars.cmp(&b.lower_chars))
        });
    }
    by_first
}

/// Unicode-aware, case-insensitive whole-word/phrase personal replacement engine.
#[derive(Debug, Clone, Default)]
pub struct ReplacementEngine {
    rules_by_first: HashMap<char, Vec<CompiledRule>>,
}

impl ReplacementEngine {
    /// Parses a `replacements.toml` document; returns an empty engine on empty or invalid TOML.
    pub fn from_toml(toml_str: &str) -> Self {
        if toml_str.trim().is_empty() {
            return Self::default();
        }
        match toml::from_str::<ReplacementsFile>(toml_str) {
            Ok(parsed) => Self {
                rules_by_first: compile_rules(&parsed.replacements),
            },
            Err(_) => Self::default(),
        }
    }

    /// Builds an in-memory engine directly from `(pattern, replacement)` pairs.
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let map: HashMap<String, String> = pairs
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self {
            rules_by_first: compile_rules(&map),
        }
    }

    /// Applies single-pass, non-overlapping, longest-key-first replacements to `text`.
    pub fn apply(&self, text: &str) -> String {
        if self.rules_by_first.is_empty() || text.is_empty() {
            return text.to_string();
        }

        let mut lower_chars = Vec::with_capacity(text.len());
        let mut orig_byte_bounds = Vec::with_capacity(text.len());
        for (byte_idx, ch) in text.char_indices() {
            let end_idx = byte_idx + ch.len_utf8();
            for lc in ch.to_lowercase() {
                lower_chars.push(lc);
                orig_byte_bounds.push((byte_idx, end_idx));
            }
        }

        let total = lower_chars.len();
        let mut out = String::with_capacity(text.len());
        let mut last_copied_byte = 0usize;
        let mut i = 0usize;

        while i < total {
            let ch = lower_chars[i];
            let mut matched_len = None;

            if let Some(rules) = self.rules_by_first.get(&ch) {
                for rule in rules {
                    let klen = rule.lower_chars.len();
                    if i + klen > total {
                        continue;
                    }
                    if lower_chars[i..i + klen] != rule.lower_chars[..] {
                        continue;
                    }
                    if i > 0 && orig_byte_bounds[i].0 == orig_byte_bounds[i - 1].0 {
                        continue;
                    }
                    if i + klen < total
                        && orig_byte_bounds[i + klen - 1].1 == orig_byte_bounds[i + klen].1
                    {
                        continue;
                    }
                    if rule.starts_with_word && i > 0 && is_word_char(lower_chars[i - 1]) {
                        continue;
                    }
                    if rule.ends_with_word && i + klen < total && is_word_char(lower_chars[i + klen])
                    {
                        continue;
                    }

                    let start_byte = orig_byte_bounds[i].0;
                    let end_byte = orig_byte_bounds[i + klen - 1].1;
                    out.push_str(&text[last_copied_byte..start_byte]);
                    out.push_str(&rule.replacement);
                    last_copied_byte = end_byte;
                    matched_len = Some(klen);
                    break;
                }
            }

            if let Some(klen) = matched_len {
                i += klen;
            } else {
                i += 1;
            }
        }

        if last_copied_byte == 0 {
            return text.to_string();
        }
        out.push_str(&text[last_copied_byte..]);
        out
    }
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

/// Joins streaming words while optionally stripping trailing ellipsis markers.
pub fn join_words_for_stream(words: &[Word], strip_ellipsis: bool) -> String {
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
    fn join_words_respects_join_flags() {
        let words = vec![
            word("Привет,", false),
            word("мир", false),
            word("!", true),
        ];
        assert_eq!(join_words(&words), "Привет, мир!");
        assert_eq!(
            join_words_for_stream(&[word("Жди...", false), word("окей", false)], true),
            "Жди окей"
        );
    }

    #[test]
    fn postprocess_and_period_stripping() {
        assert_eq!(postprocess_text("  Привет...  ", true), "Привет");
        assert_eq!(postprocess_text("Hello…", true), "Hello");
        assert_eq!(postprocess_text("Keep...", false), "Keep...");

        assert_eq!(strip_trailing_period("Привет мир."), "Привет мир");
        assert_eq!(strip_trailing_period("Привет. Мир."), "Привет. Мир");
        assert_eq!(strip_trailing_period("Готово?"), "Готово?");
        assert_eq!(strip_trailing_period("Ура!"), "Ура!");
        assert_eq!(strip_trailing_period("и т.д."), "и т.д.");
        assert_eq!(strip_trailing_period("for example e.g."), "for example e.g.");
        assert_eq!(strip_trailing_period("in the U.S."), "in the U.S.");
        assert_eq!(strip_trailing_period("."), ".");
    }

    #[test]
    fn replacements_toml_and_invalid_fallback() {
        let engine = ReplacementEngine::from_toml(
            r#"
            [replacements]
            "тайни аср" = "tinyasr"
            "т.д." = "так далее"
            "апи" = "API"
            "#,
        );
        assert_eq!(
            transform_dictation_text("  Привет Тайни Аср, АПИ и т.д.... ", true, true, &engine),
            "Привет tinyasr, API и так далее"
        );
        // Word boundaries prevent partial replacement inside another word
        assert_eq!(engine.apply("тапир"), "тапир");

        // Invalid TOML gracefully falls back to empty replacement engine
        let broken = ReplacementEngine::from_toml("not = [valid toml");
        assert_eq!(broken.apply("Привет мир"), "Привет мир");

        // Empty TOML gracefully returns empty engine
        let empty = ReplacementEngine::from_toml("   ");
        assert_eq!(empty.apply("Привет"), "Привет");
    }
}
