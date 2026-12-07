use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

const TEMPLATE_CONTENT: &str = "\
# Личный словарь автозамен awoo
# Формат: \"что заменить\" = \"на что заменить\"
# Поиск регистронезависимый, по целым словам и фразам.
# Изменения подхватываются автоматически при следующем запуске диктовки.

[replacements]
# \"тайни аср\" = \"tinyasr\"
# \"апи\" = \"API\"
# \"гитхаб\" = \"GitHub\"
";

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

/// Creates a Russian-commented template `replacements.toml` if the file does not exist yet.
/// Never overwrites an existing user file.
pub fn ensure_template_exists(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create replacements directory {}: {e}",
                    parent.display()
                )
            })?;
        }
    }
    fs::write(path, TEMPLATE_CONTENT)
        .map_err(|e| format!("failed to write replacements template {}: {e}", path.display()))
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

/// Hot-reloading, Unicode-aware, case-insensitive whole-word/phrase personal replacement engine.
#[derive(Debug, Clone, Default)]
pub struct ReplacementEngine {
    path: PathBuf,
    last_stamp: Option<(Option<SystemTime>, u64)>,
    rules_by_first: HashMap<char, Vec<CompiledRule>>,
}

impl ReplacementEngine {
    /// Creates an engine backed by `path` and loads existing rules if available.
    pub fn new(path: PathBuf) -> Self {
        let mut engine = Self {
            path,
            last_stamp: None,
            rules_by_first: HashMap::new(),
        };
        engine.reload_if_needed();
        engine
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
            path: PathBuf::new(),
            last_stamp: None,
            rules_by_first: compile_rules(&map),
        }
    }

    /// Returns the backing `replacements.toml` path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Checks file `(modified_time, file_len)` and reloads rules if changed.
    /// Keeps the last valid rule set if the file contains a TOML syntax error.
    pub fn reload_if_needed(&mut self) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        let meta = match fs::metadata(&self.path) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                self.rules_by_first.clear();
                self.last_stamp = None;
                return;
            }
            Err(err) => {
                log::warn!(
                    "Failed to stat replacements file {}: {err}",
                    self.path.display()
                );
                return;
            }
        };

        let stamp = (meta.modified().ok(), meta.len());
        if self.last_stamp == Some(stamp) {
            return;
        }

        let content = match fs::read_to_string(&self.path) {
            Ok(c) => c,
            Err(err) => {
                log::warn!(
                    "Failed to read replacements file {}: {err}",
                    self.path.display()
                );
                return;
            }
        };

        match toml::from_str::<ReplacementsFile>(&content) {
            Ok(parsed) => {
                self.rules_by_first = compile_rules(&parsed.replacements);
                self.last_stamp = Some(stamp);
            }
            Err(err) => {
                log::warn!(
                    "Invalid TOML in {}: {err}; keeping previous valid replacement rules",
                    self.path.display()
                );
                // Record stamp so we do not spam logs on unchanged broken file; next edit triggers reload.
                self.last_stamp = Some(stamp);
            }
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
                    // Ensure match begins and ends on original UTF-8 character boundaries.
                    if i > 0 && orig_byte_bounds[i].0 == orig_byte_bounds[i - 1].0 {
                        continue;
                    }
                    if i + klen < total
                        && orig_byte_bounds[i + klen - 1].1 == orig_byte_bounds[i + klen].1
                    {
                        continue;
                    }
                    // Enforce word boundaries only on sides where the rule starts/ends with a word char.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::thread;
    use std::time::{Duration, UNIX_EPOCH};

    fn unique_temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        env::temp_dir()
            .join(format!(
                "dictator-replacements-test-{}-{nanos}",
                std::process::id()
            ))
            .join(name)
    }

    #[test]
    fn template_creation_does_not_overwrite_existing_file() {
        let path = unique_temp_path("replacements.toml");
        ensure_template_exists(&path).expect("create template");
        let content = fs::read_to_string(&path).expect("read template");
        assert!(content.contains("[replacements]"));
        assert!(content.contains("Личный словарь автозамен"));

        let custom = "[replacements]\n\"привет\" = \"Hi\"\n";
        fs::write(&path, custom).expect("write custom");
        ensure_template_exists(&path).expect("should keep custom");
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);

        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn cyrillic_latin_case_insensitive_longest_phrase_and_word_boundaries() {
        let engine = ReplacementEngine::from_pairs([
            ("тайни", "TINY"),
            ("тайни аср", "tinyasr"),
            ("апи", "API"),
            ("c++", "C++"),
            ("гитхаб", "GitHub"),
            ("ёжик", "Ёжик"),
        ]);

        // Longest phrase wins over prefix rule, and exact replacement casing is preserved.
        assert_eq!(
            engine.apply("Привет Тайни Аср и ТАЙНИ и Апи!"),
            "Привет tinyasr и TINY и API!"
        );

        // Word boundary prevents partial stem match on "тайни асров", "апишка", and "суперапи".
        let phrase_only = ReplacementEngine::from_pairs([("тайни аср", "tinyasr")]);
        assert_eq!(phrase_only.apply("тайни асров"), "тайни асров");
        assert_eq!(
            engine.apply("тайни-асров и апишка и суперапи"),
            "TINY-асров и апишка и суперапи"
        );

        // Punctuation adjacent to word boundaries matches cleanly.
        assert_eq!(
            engine.apply("Используй (АПИ), Гитхаб! И c++ тоже."),
            "Используй (API), GitHub! И C++ тоже."
        );

        // Symbol-ending keys work next to words/punctuation.
        assert_eq!(engine.apply("Язык C++!"), "Язык C++!");

        // Cyrillic Ё/ё case insensitivity.
        assert_eq!(engine.apply("Маленький ЁЖИК бежит"), "Маленький Ёжик бежит");
    }

    #[test]
    fn single_pass_non_overlapping_and_multi_char_lowercase() {
        let engine = ReplacementEngine::from_pairs([("foo", "bar"), ("bar", "baz")]);
        // Must not chain foo -> bar -> baz in a single pass.
        assert_eq!(engine.apply("foo"), "bar");

        // Turkish capital dotted I ('İ') lowercases to 'i' + '\u{307}' (2 chars).
        // Must not corrupt UTF-8 boundaries or falsely split 'İ'.
        let turkish = ReplacementEngine::from_pairs([("i", "X")]);
        assert_eq!(turkish.apply("İ i"), "İ X");
    }

    #[test]
    fn hot_reload_and_malformed_toml_resilience() {
        let path = unique_temp_path("replacements.toml");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, "[replacements]\n\"тест\" = \"TEST_V1\"\n").unwrap();

        let mut engine = ReplacementEngine::new(path.clone());
        assert_eq!(engine.apply("тест"), "TEST_V1");

        // Ensure filesystem mtime/len changes cleanly.
        thread::sleep(Duration::from_millis(25));
        fs::write(&path, "broken = [toml syntax").unwrap();
        engine.reload_if_needed();
        // Keeps last valid rules on syntax error.
        assert_eq!(engine.apply("тест"), "TEST_V1");

        thread::sleep(Duration::from_millis(25));
        fs::write(
            &path,
            "[replacements]\n\"тест\" = \"TEST_V2\"\n\"раст\" = \"Rust\"\n",
        )
        .unwrap();
        engine.reload_if_needed();
        assert_eq!(engine.apply("тест на раст"), "TEST_V2 на Rust");

        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}
