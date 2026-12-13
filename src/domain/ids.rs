use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::DomainError;

/// Fixed-size 256-bit BLAKE3 content digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Constructs a [`ContentHash`] directly from 32 raw digest bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Converts a [`blake3::Hash`] into a [`ContentHash`].
    pub fn from_blake3(hash: blake3::Hash) -> Self {
        Self(*hash.as_bytes())
    }

    /// Returns the underlying 32-byte digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Parses a strictly 64-character lowercase hexadecimal BLAKE3 digest.
    pub fn from_hex(hex: &str) -> Result<Self, DomainError> {
        if hex.len() != 64 {
            return Err(DomainError::InvalidContentHash {
                value: hex.to_string(),
                reason: format!("expected 64 lowercase hex characters, got {}", hex.len()),
            });
        }

        let mut bytes = [0u8; 32];
        let raw = hex.as_bytes();
        for (i, slot) in bytes.iter_mut().enumerate() {
            let hi = decode_lower_hex_nibble(raw[i * 2]).ok_or_else(|| {
                DomainError::InvalidContentHash {
                    value: hex.to_string(),
                    reason: "must contain only lowercase hexadecimal characters (0-9, a-f)"
                        .to_string(),
                }
            })?;
            let lo = decode_lower_hex_nibble(raw[i * 2 + 1]).ok_or_else(|| {
                DomainError::InvalidContentHash {
                    value: hex.to_string(),
                    reason: "must contain only lowercase hexadecimal characters (0-9, a-f)"
                        .to_string(),
                }
            })?;
            *slot = (hi << 4) | lo;
        }

        Ok(Self(bytes))
    }

    /// Encodes this digest as a 64-character lowercase hexadecimal string.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    /// Returns the first 16 lowercase hex characters (64 bits) for compact IDs and temp filenames.
    pub fn short_hex(&self) -> String {
        self.to_hex()[..16].to_string()
    }
}

fn decode_lower_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for ContentHash {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl Serialize for ContentHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_hex(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated non-empty YouTube video identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VideoId(String);

impl VideoId {
    /// Validates and trims a non-empty YouTube video identifier.
    ///
    /// Rejects empty strings and identifiers containing internal whitespace or
    /// control characters.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidVideoId {
                value: raw.as_ref().to_string(),
                reason: "video ID must not be empty".to_string(),
            });
        }
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(DomainError::InvalidVideoId {
                value: raw.as_ref().to_string(),
                reason: "video ID must not contain whitespace or control characters".to_string(),
            });
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VideoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for VideoId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for VideoId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for VideoId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated non-empty identifier for a configured source root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceRootId(String);

impl SourceRootId {
    /// Validates and trims a non-empty source root identifier.
    ///
    /// Rejects empty strings and identifiers containing control characters.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidSourceRootId {
                value: raw.as_ref().to_string(),
                reason: "source root ID must not be empty".to_string(),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(DomainError::InvalidSourceRootId {
                value: raw.as_ref().to_string(),
                reason: "source root ID must not contain control characters".to_string(),
            });
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Constructs a [`SourceRootId`] from a statically validated non-empty,
    /// control-character-free identifier string.
    pub(crate) fn from_validated(id: String) -> Self {
        debug_assert!(!id.trim().is_empty() && !id.chars().any(char::is_control));
        Self(id)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceRootId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SourceRootId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for SourceRootId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SourceRootId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Deterministic identifier for a non-identical file collision.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CollisionId(String);

impl CollisionId {
    /// Validates and trims a non-empty collision identifier.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidCollisionId {
                value: raw.as_ref().to_string(),
                reason: "collision ID must not be empty".to_string(),
            });
        }
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(DomainError::InvalidCollisionId {
                value: raw.as_ref().to_string(),
                reason: "collision ID must not contain whitespace or control characters"
                    .to_string(),
            });
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Computes a deterministic, order-independent collision ID (`col-<12 hex>`)
    /// from at least two distinct candidate content hashes.
    pub fn from_hashes(hashes: &[ContentHash]) -> Result<Self, DomainError> {
        let unique: BTreeSet<ContentHash> = hashes.iter().copied().collect();
        if unique.len() < 2 {
            return Err(DomainError::InvalidCollisionId {
                value: String::new(),
                reason: "collision requires at least two distinct content hashes".to_string(),
            });
        }
        let mut hasher = blake3::Hasher::new();
        for hash in unique {
            hasher.update(hash.as_bytes());
        }
        let digest = ContentHash::from_blake3(hasher.finalize());
        Ok(Self(format!("col-{}", &digest.to_hex()[..12])))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CollisionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for CollisionId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for CollisionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CollisionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated relative path normalized to forward slashes (`/`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelativePath(String);

impl RelativePath {
    /// Validates and normalizes a relative path to forward slashes (`/`).
    ///
    /// Rejects empty strings, NUL bytes, leading or trailing separators, empty
    /// segments, `.` / `..` components, and bare or rooted Windows drive prefixes
    /// (e.g. `C:` or `C:/...`).
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let raw_str = raw.as_ref();
        if raw_str.is_empty() {
            return Err(DomainError::InvalidRelativePath {
                value: raw_str.to_string(),
                reason: "relative path must not be empty".to_string(),
            });
        }
        if raw_str.contains('\0') {
            return Err(DomainError::InvalidRelativePath {
                value: raw_str.to_string(),
                reason: "relative path must not contain NUL bytes".to_string(),
            });
        }
        if raw_str.starts_with('/') || raw_str.starts_with('\\') {
            return Err(DomainError::InvalidRelativePath {
                value: raw_str.to_string(),
                reason: "relative path must not start with a path separator".to_string(),
            });
        }

        let normalized = raw_str.replace('\\', "/");
        let bytes = normalized.as_bytes();
        if bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'/')
        {
            return Err(DomainError::InvalidRelativePath {
                value: raw_str.to_string(),
                reason: "relative path must not contain a drive prefix".to_string(),
            });
        }

        for segment in normalized.split('/') {
            if segment.is_empty() {
                return Err(DomainError::InvalidRelativePath {
                    value: raw_str.to_string(),
                    reason: "relative path must not contain empty segments or trailing separators"
                        .to_string(),
                });
            }
            if segment == "." || segment == ".." {
                return Err(DomainError::InvalidRelativePath {
                    value: raw_str.to_string(),
                    reason: format!("relative path must not contain '{segment}' component"),
                });
            }
        }

        Ok(Self(normalized))
    }

    /// Constructs a [`RelativePath`] from segments that already originate from
    /// validated [`RelativePath`] instances (non-empty, separator-free, no `.` or `..`).
    pub(crate) fn from_validated_segments(segments: Vec<String>) -> Self {
        debug_assert!(!segments.is_empty());
        Self(segments.join("/"))
    }

    /// Converts a UTF-8 filesystem [`Path`] into a validated [`RelativePath`].
    pub fn from_path(path: &Path) -> Result<Self, DomainError> {
        let s = path
            .to_str()
            .ok_or_else(|| DomainError::InvalidRelativePath {
                value: path.display().to_string(),
                reason: "path is not valid UTF-8".to_string(),
            })?;
        Self::new(s)
    }

    /// Returns the normalized forward-slash string representation.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Appends another validated relative path (one or more segments) to this path.
    pub fn join(&self, rel: &str) -> Result<Self, DomainError> {
        let suffix = Self::new(rel)?;
        Ok(Self(format!("{}/{}", self.0, suffix.0)))
    }

    /// Returns the parent directory path, or `None` if this path has only one segment.
    pub fn parent(&self) -> Option<Self> {
        let (parent, _) = self.0.rsplit_once('/')?;
        Some(Self(parent.to_string()))
    }

    /// Returns the final path segment (filename or leaf directory name).
    pub fn file_name(&self) -> Option<&str> {
        self.0.rsplit('/').next()
    }

    /// Returns the substring after the last `.` in the final segment, excluding
    /// leading-dot filenames (`.gitignore`) and trailing dots (`foo.`).
    pub fn extension(&self) -> Option<&str> {
        let name = self.file_name()?;
        let dot_idx = name.rfind('.')?;
        if dot_idx == 0 || dot_idx + 1 >= name.len() {
            return None;
        }
        Some(&name[dot_idx + 1..])
    }

    /// Iterates over each `/`-delimited path segment in order.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// Converts this relative path into an OS-native [`PathBuf`].
    pub fn to_path_buf(&self) -> PathBuf {
        let mut buf = PathBuf::new();
        for segment in self.components() {
            buf.push(segment);
        }
        buf
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for RelativePath {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for RelativePath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RelativePath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_hash_round_trips_valid_lowercase_hex() {
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let hash = ContentHash::from_hex(hex).expect("valid lowercase hex");
        assert_eq!(hash.to_hex(), hex);
        assert_eq!(hash.to_string(), hex);
        assert_eq!(hash.short_hex(), "0123456789abcdef");

        let json = serde_json::to_string(&hash).expect("serialize");
        assert_eq!(json, format!("\"{hex}\""));
        let decoded: ContentHash = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, hash);
    }

    #[test]
    fn content_hash_from_blake3_matches_hex() {
        let b3 = blake3::hash(b"hello music");
        let hash = ContentHash::from_blake3(b3);
        assert_eq!(hash.to_hex(), b3.to_hex().as_str());
        assert_eq!(hash.as_bytes(), b3.as_bytes());
    }

    #[test]
    fn content_hash_rejects_invalid_inputs() {
        let cases = [
            ("", "empty"),
            ("0123", "too short"),
            (
                "0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
                "uppercase hex",
            ),
            (
                "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
                "non-hex chars",
            ),
            (
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef00",
                "too long",
            ),
        ];

        let mut failures = Vec::new();
        for (input, label) in cases {
            if ContentHash::from_hex(input).is_ok() {
                failures.push(format!("expected Err for {label} ({input:?})"));
            }
            let json = serde_json::to_string(input).unwrap();
            if serde_json::from_str::<ContentHash>(&json).is_ok() {
                failures.push(format!("expected serde Err for {label} ({input:?})"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn video_id_trims_and_validates() {
        let id = VideoId::new("  zPUA2RB6EOg  ").expect("valid video id");
        assert_eq!(id.as_str(), "zPUA2RB6EOg");

        let json = serde_json::to_string(&id).unwrap();
        let parsed: VideoId = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, id);
    }

    #[test]
    fn video_id_rejects_invalid_values() {
        let cases = ["", "   ", "abc def", "abc\ndef", "abc\0def"];
        let mut failures = Vec::new();
        for input in cases {
            if VideoId::new(input).is_ok() {
                failures.push(format!("expected Err for VideoId({input:?})"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn source_root_id_validates_non_empty_and_no_control_chars() {
        let id = SourceRootId::new("takeout-1").expect("valid root id");
        assert_eq!(id.as_str(), "takeout-1");

        let invalid = ["", "   ", "root\n1", "root\0id"];
        let mut failures = Vec::new();
        for input in invalid {
            if SourceRootId::new(input).is_ok() {
                failures.push(format!("expected Err for SourceRootId({input:?})"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn collision_id_from_hashes_is_order_independent_and_deterministic() {
        let h1 = ContentHash::from_blake3(blake3::hash(b"track-a"));
        let h2 = ContentHash::from_blake3(blake3::hash(b"track-b"));
        let id_ab = CollisionId::from_hashes(&[h1, h2]).expect("valid collision id");
        let id_ba = CollisionId::from_hashes(&[h2, h1]).expect("valid collision id");
        assert_eq!(id_ab, id_ba);
        assert!(id_ab.as_str().starts_with("col-"));
    }

    #[test]
    fn collision_id_from_hashes_rejects_fewer_than_two_distinct_hashes() {
        let h1 = ContentHash::from_blake3(blake3::hash(b"track-a"));
        assert!(CollisionId::from_hashes(&[]).is_err());
        assert!(CollisionId::from_hashes(&[h1]).is_err());
        assert!(CollisionId::from_hashes(&[h1, h1]).is_err());
    }

    #[test]
    fn relative_path_normalizes_separators_and_supports_operations() {
        let rel = RelativePath::new(r"Pink Floyd\Wish You Were Here\01 - Shine On.flac")
            .expect("valid relative path");
        assert_eq!(
            rel.as_str(),
            "Pink Floyd/Wish You Were Here/01 - Shine On.flac"
        );
        assert_eq!(rel.file_name(), Some("01 - Shine On.flac"));
        assert_eq!(rel.extension(), Some("flac"));
        assert_eq!(
            rel.parent().as_ref().map(RelativePath::as_str),
            Some("Pink Floyd/Wish You Were Here")
        );
        assert_eq!(
            rel.components().collect::<Vec<_>>(),
            vec!["Pink Floyd", "Wish You Were Here", "01 - Shine On.flac"]
        );

        let root_file = RelativePath::new("cover.jpg").expect("single segment");
        assert_eq!(root_file.parent(), None);
        assert_eq!(root_file.file_name(), Some("cover.jpg"));

        let joined = RelativePath::new("Artist")
            .unwrap()
            .join("Album/01.mp3")
            .unwrap();
        assert_eq!(joined.as_str(), "Artist/Album/01.mp3");
        assert_eq!(
            joined.to_path_buf(),
            PathBuf::from("Artist").join("Album").join("01.mp3")
        );
    }

    #[test]
    fn relative_path_allows_unix_album_names_starting_with_letter_colon() {
        let album_a = RelativePath::new("I: The Mask/01 - Voices.mp3")
            .expect("Unix album folder starting with 'I:' should be accepted");
        assert_eq!(album_a.as_str(), "I: The Mask/01 - Voices.mp3");

        let album_b = RelativePath::new("Q: Are We Not Men/01.mp3")
            .expect("Unix album folder starting with 'Q:' should be accepted");
        assert_eq!(album_b.as_str(), "Q: Are We Not Men/01.mp3");
    }

    #[test]
    fn relative_path_extension_handles_edge_cases() {
        let cases = [
            (".gitignore", None),
            ("dir/.hidden", None),
            ("foo.", None),
            ("README", None),
            ("archive.tar.gz", Some("gz")),
            ("01 - Song.FLAC", Some("FLAC")),
        ];
        let mut failures = Vec::new();
        for (input, expected) in cases {
            let rel = RelativePath::new(input).expect("valid relative path");
            if rel.extension() != expected {
                failures.push(format!(
                    "{input:?}: got {:?}, expected {expected:?}",
                    rel.extension()
                ));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn relative_path_rejects_unsafe_or_malformed_paths() {
        let cases = [
            ("", "empty"),
            ("/abs/path.mp3", "leading slash"),
            (r"\abs\path.mp3", "leading backslash"),
            ("a/../b.mp3", "parent traversal"),
            ("..", "bare parent traversal"),
            ("./a.mp3", "current dir component"),
            ("a/./b.mp3", "interior current dir"),
            ("a//b.mp3", "empty segment"),
            ("a/b/", "trailing slash"),
            ("a/b\0c.mp3", "NUL byte"),
            ("C:/Music/song.mp3", "Windows drive prefix with slash"),
            (r"C:\Music\song.mp3", "Windows drive prefix with backslash"),
            ("C:", "bare Windows drive prefix"),
        ];

        let mut failures = Vec::new();
        for (input, label) in cases {
            if RelativePath::new(input).is_ok() {
                failures.push(format!("expected Err for {label} ({input:?})"));
            }
            let json = serde_json::to_string(input).unwrap();
            if serde_json::from_str::<RelativePath>(&json).is_ok() {
                failures.push(format!("expected serde Err for {label} ({input:?})"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }
}
