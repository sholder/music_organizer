use std::collections::BTreeMap;
use std::fmt;

use unicode_normalization::UnicodeNormalization;

use crate::domain::ids::RelativePath;

/// Maximum UTF-8 byte length for any single sanitized path segment or filename.
pub const MAX_SEGMENT_BYTES: usize = 200;

/// Sanitizes a single directory or filename segment for cross-platform safety
/// across macOS, Linux, Windows, and exFAT filesystems.
pub fn sanitize_segment(raw: &str) -> String {
    sanitize_segment_with_budget(raw, MAX_SEGMENT_BYTES)
}

/// Sanitizes a filename from its stem and extension, ensuring the combined
/// UTF-8 byte length (including `.ext`) never exceeds [`MAX_SEGMENT_BYTES`].
pub fn sanitize_filename(stem: &str, ext: &str) -> String {
    sanitize_filename_with_suffix(stem, "", ext)
}

/// Sanitizes a filename from its stem, an optional disambiguation `suffix`
/// (such as `" (2)"`), and an extension, reserving UTF-8 byte budget for both
/// `suffix` and `.ext` before truncating `stem` so disambiguation suffixes are
/// never stripped off long filenames.
pub fn sanitize_filename_with_suffix(stem: &str, suffix: &str, ext: &str) -> String {
    let cleaned_ext = sanitize_extension(ext);
    let cleaned_suffix = sanitize_inline_suffix(suffix);

    let ext_bytes = if cleaned_ext.is_empty() {
        0
    } else {
        1 + cleaned_ext.len()
    };
    let reserved = cleaned_suffix.len().saturating_add(ext_bytes);
    let stem_budget = MAX_SEGMENT_BYTES.saturating_sub(reserved).max(1);

    let base_stem = if cleaned_suffix.is_empty() {
        sanitize_segment_with_budget(stem, stem_budget)
    } else {
        let mut s = sanitize_segment_with_budget(stem, stem_budget);
        while s.ends_with([' ', '.']) {
            s.pop();
        }
        if s.is_empty() { "_".to_string() } else { s }
    };

    let combined_stem = if cleaned_suffix.is_empty() {
        base_stem
    } else {
        let candidate = format!("{base_stem}{cleaned_suffix}");
        if is_windows_reserved_segment(&candidate) {
            let prefixed = format!("_{candidate}");
            if prefixed.len() + ext_bytes <= MAX_SEGMENT_BYTES {
                prefixed
            } else {
                let smaller_budget = stem_budget.saturating_sub(1).max(1);
                let shorter = sanitize_segment_with_budget(stem, smaller_budget);
                format!("_{shorter}{cleaned_suffix}")
            }
        } else {
            candidate
        }
    };

    if cleaned_ext.is_empty() {
        combined_stem
    } else {
        format!("{combined_stem}.{cleaned_ext}")
    }
}

fn sanitize_inline_suffix(suffix: &str) -> String {
    let mut out = String::with_capacity(suffix.len());
    for ch in suffix.nfc() {
        if is_illegal_char(ch) {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_end_matches([' ', '.']);
    truncate_utf8(trimmed, 32).to_string()
}

fn sanitize_extension(ext: &str) -> String {
    let trimmed = ext.trim();
    let without_dot = trimmed.strip_prefix('.').unwrap_or(trimmed);
    let nfc: String = without_dot.nfc().collect();
    let mut out = String::with_capacity(nfc.len());
    for ch in nfc.chars() {
        if is_illegal_char(ch) || ch.is_whitespace() || ch == '.' {
            continue;
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    truncate_utf8(&out, 32).to_string()
}

fn sanitize_segment_with_budget(raw: &str, max_bytes: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_space = false;

    for ch in raw.nfc() {
        if ch == '\t' || (ch.is_whitespace() && !ch.is_control()) {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else if is_illegal_char(ch) {
            cleaned.push('_');
            prev_space = false;
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }

    let trimmed = cleaned.trim_start_matches(' ').trim_end_matches([' ', '.']);

    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "_".to_string();
    }

    let mut result = if is_windows_reserved_segment(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    };

    if result.len() > max_bytes {
        let truncated = truncate_utf8(&result, max_bytes)
            .trim_end_matches([' ', '.'])
            .to_string();
        result = if truncated.is_empty() || truncated == "." || truncated == ".." {
            "_".to_string()
        } else if is_windows_reserved_segment(&truncated) {
            let prefixed = format!("_{truncated}");
            truncate_utf8(&prefixed, max_bytes)
                .trim_end_matches([' ', '.'])
                .to_string()
        } else {
            truncated
        };
    }

    if result.is_empty() {
        "_".to_string()
    } else {
        result
    }
}

fn is_illegal_char(ch: char) -> bool {
    matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control()
}

fn is_windows_reserved_segment(segment: &str) -> bool {
    let head = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    let upper = head.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Case-folded (Unicode NFC + lowercase) key for case-insensitive path matching.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaseFoldedPath(String);

impl CaseFoldedPath {
    /// Builds a case-folded (Unicode NFC + lowercase) key from a [`RelativePath`].
    pub fn from_relative_path(path: &RelativePath) -> Self {
        let folded = path
            .components()
            .map(fold_segment)
            .collect::<Vec<_>>()
            .join("/");
        Self(folded)
    }

    /// Builds a case-folded key from a single path segment string.
    pub fn from_str_segment(segment: &str) -> Self {
        Self(fold_segment(segment))
    }

    /// Returns the case-folded string representation.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn fold_segment(segment: &str) -> String {
    let nfc: String = segment.nfc().collect();
    nfc.to_lowercase()
}

impl fmt::Display for CaseFoldedPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Resolves canonical directory segment casing across case-insensitive
/// filesystems (exFAT, APFS, NTFS).
///
/// Precedence per directory prefix:
/// 1. Existing unified target casing (seeded via [`Self::seed_existing_target`])
/// 2. Most-frequent observed casing (via [`Self::observe`])
/// 3. Lexicographical order as deterministic tie-breaker
#[derive(Debug, Clone, Default)]
pub struct DirectoryCasingIndex {
    existing_target: BTreeMap<CaseFoldedPath, String>,
    observed_counts: BTreeMap<CaseFoldedPath, BTreeMap<String, usize>>,
}

impl DirectoryCasingIndex {
    /// Creates an empty directory casing index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds canonical directory casing from an existing unified target directory
    /// (highest precedence; ties break lexicographically).
    pub fn seed_existing_target(&mut self, dir_path: &RelativePath) {
        let mut prefix_folded = String::new();
        for segment in dir_path.components() {
            let nfc: String = segment.nfc().collect();
            let folded = nfc.to_lowercase();
            if !prefix_folded.is_empty() {
                prefix_folded.push('/');
            }
            prefix_folded.push_str(&folded);

            let key = CaseFoldedPath(prefix_folded.clone());
            self.existing_target
                .entry(key)
                .and_modify(|existing| {
                    if nfc < *existing {
                        *existing = nfc.clone();
                    }
                })
                .or_insert(nfc);
        }
    }

    /// Records an observed directory path from a source track to track segment
    /// casing frequencies.
    pub fn observe(&mut self, dir_path: &RelativePath) {
        let mut prefix_folded = String::new();
        for segment in dir_path.components() {
            let nfc: String = segment.nfc().collect();
            let folded = nfc.to_lowercase();
            if !prefix_folded.is_empty() {
                prefix_folded.push('/');
            }
            prefix_folded.push_str(&folded);

            let key = CaseFoldedPath(prefix_folded.clone());
            *self
                .observed_counts
                .entry(key)
                .or_default()
                .entry(nfc)
                .or_insert(0) += 1;
        }
    }

    /// Resolves every segment in `dir_path` to its canonical casing according to
    /// existing-target, frequency, and lexicographical tie-breaking rules.
    pub fn resolve_dir(&self, dir_path: &RelativePath) -> RelativePath {
        let mut prefix_folded = String::new();
        let mut resolved_segments = Vec::new();

        for segment in dir_path.components() {
            let nfc: String = segment.nfc().collect();
            let folded = nfc.to_lowercase();
            if !prefix_folded.is_empty() {
                prefix_folded.push('/');
            }
            prefix_folded.push_str(&folded);

            let key = CaseFoldedPath(prefix_folded.clone());
            let canonical = if let Some(target_seg) = self.existing_target.get(&key) {
                target_seg.clone()
            } else if let Some(counts) = self.observed_counts.get(&key) {
                // BTreeMap iterates keys in lexicographical order, so strict `>`
                // automatically selects the highest count and breaks ties by
                // lexicographically smallest casing.
                let mut best: Option<(&String, usize)> = None;
                for (candidate, &count) in counts {
                    if best.is_none_or(|(_, best_count)| count > best_count) {
                        best = Some((candidate, count));
                    }
                }
                best.map(|(s, _)| s.clone()).unwrap_or(nfc)
            } else {
                nfc
            };

            resolved_segments.push(canonical);
        }

        RelativePath::from_validated_segments(resolved_segments)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_segment_replaces_illegal_and_control_characters() {
        let cases = [
            ("AC/DC", "AC_DC"),
            ("What? Who: \"Why\"*", "What_ Who_ _Why__"),
            ("A<b>C|D\\E", "A_b_C_D_E"),
            ("line1\nline2\tline3\x00end", "line1_line2 line3_end"),
            ("  multiple   spaces \t here  ", "multiple spaces here"),
            ("trailing dots...", "trailing dots"),
            ("trailing dot and space . . ", "trailing dot and space"),
            ("", "_"),
            ("   ", "_"),
            (".", "_"),
            ("..", "_"),
            ("...", "_"),
        ];

        let mut failures = Vec::new();
        for (input, expected) in cases {
            let actual = sanitize_segment(input);
            if actual != expected {
                failures.push(format!("{input:?}: got {actual:?}, expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn sanitize_segment_normalizes_nfd_unicode_to_nfc() {
        // "Cafe\u{0301}" (NFD) should normalize to "Caf\u{00e9}" (NFC)
        let nfd = "Cafe\u{0301}";
        let nfc = "Caf\u{00e9}";
        assert_ne!(nfd, nfc);
        assert_eq!(sanitize_segment(nfd), nfc);
    }

    #[test]
    fn sanitize_segment_guards_windows_reserved_device_names() {
        let reserved = [
            "CON", "con", "PRN", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9", "CON.txt",
            "nul.mp3", "AUX...", "Prn   ",
        ];

        let mut failures = Vec::new();
        for input in reserved {
            let actual = sanitize_segment(input);
            if !actual.starts_with('_') {
                failures.push(format!(
                    "{input:?}: expected '_' prefix for reserved name, got {actual:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));

        // Non-reserved similar names should not be prefixed.
        assert_eq!(sanitize_segment("COM0"), "COM0");
        assert_eq!(sanitize_segment("COM10"), "COM10");
        assert_eq!(sanitize_segment("CONSOLE"), "CONSOLE");
    }

    #[test]
    fn sanitize_segment_truncates_utf8_safely_within_byte_limit() {
        // 3-byte UTF-8 characters (Japanese 'あ' = 3 bytes)
        let long_utf8 = "あ".repeat(100);
        let sanitized = sanitize_segment(&long_utf8);
        assert!(sanitized.len() <= MAX_SEGMENT_BYTES);
        assert!(sanitized.len() >= MAX_SEGMENT_BYTES - 3);
        assert!(sanitized.chars().all(|c| c == 'あ'));

        // Truncation landing on trailing dots/spaces must trim them.
        let padded = format!("{}...   ", "a".repeat(198));
        let sanitized_padded = sanitize_segment(&padded);
        assert!(sanitized_padded.len() <= MAX_SEGMENT_BYTES);
        assert!(!sanitized_padded.ends_with('.'));
        assert!(!sanitized_padded.ends_with(' '));
    }

    #[test]
    fn sanitize_filename_preserves_extension_and_byte_budget() {
        let long_stem = "é".repeat(150); // 2 bytes per char = 300 bytes
        let filename = sanitize_filename(&long_stem, "FLAC");
        assert!(filename.len() <= MAX_SEGMENT_BYTES);
        assert!(filename.ends_with(".flac"));

        assert_eq!(sanitize_filename("CON", "mp3"), "_CON.mp3");
        assert_eq!(
            sanitize_filename("01 - Song: Live?", ".MP3"),
            "01 - Song_ Live_.mp3"
        );
        assert_eq!(sanitize_filename("...", "wav"), "_.wav");
    }

    #[test]
    fn sanitize_filename_with_suffix_preserves_suffix_on_overlong_stems() {
        let long_ascii = "a".repeat(220);
        let f2 = sanitize_filename_with_suffix(&long_ascii, " (2)", "mp3");
        let f3 = sanitize_filename_with_suffix(&long_ascii, " (3)", "mp3");
        assert!(f2.len() <= MAX_SEGMENT_BYTES);
        assert!(f3.len() <= MAX_SEGMENT_BYTES);
        assert!(f2.ends_with(" (2).mp3"));
        assert!(f3.ends_with(" (3).mp3"));
        assert_ne!(f2, f3);

        let long_utf8 = "あ".repeat(100);
        let u2 = sanitize_filename_with_suffix(&long_utf8, " (2)", "m3u8");
        assert!(u2.len() <= MAX_SEGMENT_BYTES);
        assert!(u2.ends_with(" (2).m3u8"));
    }

    #[test]
    fn case_folded_path_normalizes_nfc_and_case() {
        let p1 = RelativePath::new("Cafe\u{0301}/Back In Black/01 - Song.mp3").unwrap();
        let p2 = RelativePath::new("caf\u{00e9}/back in black/01 - song.mp3").unwrap();
        assert_eq!(
            CaseFoldedPath::from_relative_path(&p1),
            CaseFoldedPath::from_relative_path(&p2)
        );
    }

    #[test]
    fn directory_casing_index_prefers_existing_target_then_frequency_then_lex() {
        let mut index = DirectoryCasingIndex::new();
        let existing = RelativePath::new("AC_DC/Back In Black").unwrap();
        index.seed_existing_target(&existing);

        // Observe competing casings more frequently for existing target path
        let other1 = RelativePath::new("ac_dc/back in black").unwrap();
        for _ in 0..5 {
            index.observe(&other1);
        }

        // Existing target always wins
        assert_eq!(index.resolve_dir(&other1).as_str(), "AC_DC/Back In Black");

        // Without existing target: most frequent wins
        let freq_a = RelativePath::new("Pink Floyd/Wish you were here").unwrap();
        let freq_b = RelativePath::new("Pink Floyd/Wish You Were Here").unwrap();
        index.observe(&freq_a);
        index.observe(&freq_b);
        index.observe(&freq_b);
        assert_eq!(
            index.resolve_dir(&freq_a).as_str(),
            "Pink Floyd/Wish You Were Here"
        );

        // Equal frequency tie: lexicographical order wins ("Album" < "album")
        let tie_lower = RelativePath::new("Artist/album").unwrap();
        let tie_upper = RelativePath::new("Artist/Album").unwrap();
        index.observe(&tie_lower);
        index.observe(&tie_upper);
        assert_eq!(index.resolve_dir(&tie_lower).as_str(), "Artist/Album");
    }
}
