use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::ids::RelativePath;
use super::source::{AlbumArtRecord, AudioFileRecord};
use super::time::Timestamp;

pub const TARGET_CACHE_SCHEMA_VERSION: u32 = 1;

/// Cached Stage 1 metadata for a single target-library audio file, keyed by
/// `(record.rel_path, record.size_bytes, mtime)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTargetAudio {
    pub mtime: Timestamp,
    pub record: AudioFileRecord,
}

/// Cached Stage 1 metadata for a single target-library album art file, keyed by
/// `(record.rel_path, record.size_bytes, mtime)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTargetArt {
    pub mtime: Timestamp,
    pub record: AlbumArtRecord,
}

/// Versioned Stage 1 target-library cache persisted outside the music libraries
/// so incremental `analyze` runs skip re-hashing unchanged files in
/// `--target-library`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetLibraryCache {
    pub schema_version: u32,
    pub created_at: Timestamp,
    pub target_root: PathBuf,
    pub audio_files: Vec<CachedTargetAudio>,
    pub album_art: Vec<CachedTargetArt>,
}

impl TargetLibraryCache {
    /// Creates a new empty target-library cache with the current schema version.
    pub fn new(created_at: Timestamp, target_root: PathBuf) -> Self {
        Self {
            schema_version: TARGET_CACHE_SCHEMA_VERSION,
            created_at,
            target_root,
            audio_files: Vec::new(),
            album_art: Vec::new(),
        }
    }

    /// Parses and validates a target-cache JSON string, rejecting mismatched
    /// schema versions and duplicate `rel_path` entries.
    pub fn from_json_str(raw: &str) -> Result<Self, DomainError> {
        super::check_json_schema_version(raw, "target_cache.json", TARGET_CACHE_SCHEMA_VERSION)?;
        let cache: Self =
            serde_json::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
                artifact: "target_cache.json",
                message: err.to_string(),
            })?;
        ensure_unique_paths(
            "audio_files",
            cache.audio_files.iter().map(|e| &e.record.rel_path),
        )?;
        ensure_unique_paths(
            "album_art",
            cache.album_art.iter().map(|e| &e.record.rel_path),
        )?;
        Ok(cache)
    }

    /// Serializes this cache to pretty-printed JSON after verifying `schema_version`.
    pub fn to_json_pretty(&self) -> Result<String, DomainError> {
        if self.schema_version != TARGET_CACHE_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion {
                artifact: "target_cache.json",
                expected: TARGET_CACHE_SCHEMA_VERSION,
                found: self.schema_version,
            });
        }
        serde_json::to_string_pretty(self).map_err(|err| DomainError::InvalidArtifact {
            artifact: "target_cache.json",
            message: err.to_string(),
        })
    }
}

fn ensure_unique_paths<'a>(
    section: &str,
    paths: impl Iterator<Item = &'a RelativePath>,
) -> Result<(), DomainError> {
    let mut seen = BTreeSet::new();
    for path in paths {
        if !seen.insert(path) {
            return Err(DomainError::InvalidArtifact {
                artifact: "target_cache.json",
                message: format!("duplicate '{section}' entry for path '{path}'"),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::audio::{AudioFormat, AudioProperties, AudioTags};
    use crate::domain::ids::{ContentHash, SourceRootId};

    #[test]
    fn target_library_cache_round_trips_json_preserving_nanosecond_mtime() {
        let created_at = Timestamp::parse_rfc3339("2026-12-19T12:00:00Z").unwrap();
        let mtime = Timestamp::parse_rfc3339("2026-12-19T11:59:59.123456789Z").unwrap();
        let rel = RelativePath::new("Artist/Album/01 - Song.flac").unwrap();
        let hash = ContentHash::from_blake3(blake3::hash(b"target-audio"));

        let mut cache = TargetLibraryCache::new(created_at, PathBuf::from("/tmp/Unified"));
        cache.audio_files.push(CachedTargetAudio {
            mtime,
            record: AudioFileRecord {
                root_id: SourceRootId::new("target").unwrap(),
                rel_path: rel,
                size_bytes: 2048,
                content_hash: hash,
                properties: AudioProperties {
                    format: AudioFormat::Flac,
                    bitrate_kbps: Some(900),
                    sample_rate_hz: Some(44_100),
                    bit_depth: Some(16),
                    duration: None,
                },
                tags: AudioTags::default(),
                parent_folder_name: Some("Album".to_string()),
                original_filename: "01 - Song.flac".to_string(),
            },
        });
        cache.album_art.push(CachedTargetArt {
            mtime,
            record: AlbumArtRecord {
                root_id: SourceRootId::new("target").unwrap(),
                rel_path: RelativePath::new("Artist/Album/cover.jpg").unwrap(),
                album_folder_rel: Some(RelativePath::new("Artist/Album").unwrap()),
                size_bytes: 512,
                content_hash: ContentHash::from_blake3(blake3::hash(b"cover")),
                extension: "jpg".to_string(),
            },
        });

        let json = cache.to_json_pretty().expect("serialize cache");
        let parsed = TargetLibraryCache::from_json_str(&json).expect("deserialize cache");
        assert_eq!(parsed, cache);
    }

    #[test]
    fn target_library_cache_rejects_mismatched_schema_version() {
        let raw = r#"{"schema_version": 42}"#;
        let err = TargetLibraryCache::from_json_str(raw).expect_err("must reject version 42");
        assert_eq!(
            err,
            DomainError::UnsupportedSchemaVersion {
                artifact: "target_cache.json",
                expected: TARGET_CACHE_SCHEMA_VERSION,
                found: 42,
            }
        );

        let mut cache = TargetLibraryCache::new(
            Timestamp::parse_rfc3339("2026-12-19T12:00:00Z").unwrap(),
            PathBuf::from("/tmp/Unified"),
        );
        cache.schema_version = 2;
        assert_eq!(
            cache.to_json_pretty().unwrap_err(),
            DomainError::UnsupportedSchemaVersion {
                artifact: "target_cache.json",
                expected: TARGET_CACHE_SCHEMA_VERSION,
                found: 2,
            }
        );
    }

    #[test]
    fn target_library_cache_rejects_duplicate_rel_paths() {
        let created_at = Timestamp::parse_rfc3339("2026-12-19T12:00:00Z").unwrap();
        let mtime = Timestamp::parse_rfc3339("2026-12-19T11:59:59Z").unwrap();
        let art = CachedTargetArt {
            mtime,
            record: AlbumArtRecord {
                root_id: SourceRootId::new("target").unwrap(),
                rel_path: RelativePath::new("Artist/Album/cover.jpg").unwrap(),
                album_folder_rel: Some(RelativePath::new("Artist/Album").unwrap()),
                size_bytes: 512,
                content_hash: ContentHash::from_blake3(blake3::hash(b"cover")),
                extension: "jpg".to_string(),
            },
        };
        let mut cache = TargetLibraryCache::new(created_at, PathBuf::from("/tmp/Unified"));
        cache.album_art.push(art.clone());
        cache.album_art.push(art);

        let json = cache.to_json_pretty().expect("serialize duplicate cache");
        let err = TargetLibraryCache::from_json_str(&json)
            .expect_err("must reject duplicate album_art rel_path");
        assert!(matches!(err, DomainError::InvalidArtifact { .. }));
    }
}
