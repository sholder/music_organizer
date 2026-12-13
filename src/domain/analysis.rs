use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::ids::{RelativePath, SourceRootId};
use super::playlist::{PlaylistRecord, TakeoutMetadataEntry};
use super::source::{AlbumArtRecord, AudioFileRecord, SourceRoot};
use super::time::Timestamp;

pub const ANALYSIS_SCHEMA_VERSION: u32 = 1;

/// Count and byte total for an ignored file extension/category.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoredExtensionSummary {
    pub file_count: u64,
    pub total_bytes: u64,
}

/// Summary of ignored/boilerplate files discovered during Stage 1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoredSummary {
    pub total_files: u64,
    pub total_bytes: u64,
    pub by_extension: BTreeMap<String, IgnoredExtensionSummary>,
}

/// Category of non-fatal error recorded during Stage 1 analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisErrorKind {
    Io,
    AudioProbe,
    CsvParse,
    SymlinkSkipped,
}

/// Non-fatal error captured during Stage 1 scanning or probing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisError {
    pub root_id: SourceRootId,
    pub rel_path: RelativePath,
    pub kind: AnalysisErrorKind,
    pub message: String,
}

/// Versioned Stage 1 output catalog (`analysis.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisCatalog {
    pub schema_version: u32,
    pub created_at: Timestamp,
    pub roots: Vec<SourceRoot>,
    pub audio_files: Vec<AudioFileRecord>,
    pub album_art: Vec<AlbumArtRecord>,
    pub playlists: Vec<PlaylistRecord>,
    pub takeout_metadata: Vec<TakeoutMetadataEntry>,
    pub ignored_summary: IgnoredSummary,
    pub errors: Vec<AnalysisError>,
}

impl AnalysisCatalog {
    /// Creates a new empty Stage 1 analysis catalog with the current schema version.
    pub fn new(created_at: Timestamp) -> Self {
        Self {
            schema_version: ANALYSIS_SCHEMA_VERSION,
            created_at,
            roots: Vec::new(),
            audio_files: Vec::new(),
            album_art: Vec::new(),
            playlists: Vec::new(),
            takeout_metadata: Vec::new(),
            ignored_summary: IgnoredSummary::default(),
            errors: Vec::new(),
        }
    }

    /// Parses and validates an `analysis.json` string, rejecting mismatched schema versions.
    pub fn from_json_str(raw: &str) -> Result<Self, DomainError> {
        super::check_json_schema_version(raw, "analysis.json", ANALYSIS_SCHEMA_VERSION)?;
        serde_json::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
            artifact: "analysis.json",
            message: err.to_string(),
        })
    }

    /// Serializes this catalog to pretty-printed JSON after verifying `schema_version`.
    pub fn to_json_pretty(&self) -> Result<String, DomainError> {
        if self.schema_version != ANALYSIS_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion {
                artifact: "analysis.json",
                expected: ANALYSIS_SCHEMA_VERSION,
                found: self.schema_version,
            });
        }
        serde_json::to_string_pretty(self).map_err(|err| DomainError::InvalidArtifact {
            artifact: "analysis.json",
            message: err.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::domain::audio::{AudioFormat, AudioProperties, AudioTags, TrackNumber};
    use crate::domain::ids::{ContentHash, VideoId};
    use crate::domain::playlist::PlaylistEntry;
    use crate::domain::source::SourceRole;
    use crate::domain::time::TrackDuration;

    #[test]
    fn analysis_catalog_round_trips_json() {
        let created_at = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let mut catalog = AnalysisCatalog::new(created_at);
        catalog.roots.push(SourceRoot {
            id: SourceRootId::new("takeout-1").unwrap(),
            role: SourceRole::TakeoutExport,
            root_path: PathBuf::from("takeout"),
        });
        catalog.audio_files.push(AudioFileRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("uploads/song.flac").unwrap(),
            size_bytes: 12345,
            content_hash: ContentHash::from_blake3(blake3::hash(b"song-bytes")),
            properties: AudioProperties {
                format: AudioFormat::Flac,
                bitrate_kbps: Some(950),
                sample_rate_hz: Some(44100),
                bit_depth: Some(16),
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            tags: AudioTags {
                artist: Some("Artist".to_string()),
                album: Some("Album".to_string()),
                title: Some("Song".to_string()),
                track_number: Some(TrackNumber::new(1).unwrap()),
                ..AudioTags::default()
            },
            parent_folder_name: Some("uploads".to_string()),
            original_filename: "song.flac".to_string(),
        });
        catalog.playlists.push(PlaylistRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("playlists/Favorites.csv").unwrap(),
            playlist_name: "Favorites".to_string(),
            entries: vec![PlaylistEntry {
                video_id: VideoId::new("zPUA2RB6EOg").unwrap(),
                added_at: Some(Timestamp::parse_rfc3339("2020-07-22T01:32:49+00:00").unwrap()),
            }],
        });

        let json = catalog.to_json_pretty().expect("serialize catalog");
        let parsed = AnalysisCatalog::from_json_str(&json).expect("deserialize catalog");
        assert_eq!(parsed, catalog);
    }

    #[test]
    fn analysis_catalog_rejects_mismatched_schema_version() {
        let raw = r#"{"schema_version": 99, "future_field": true}"#;
        let err = AnalysisCatalog::from_json_str(raw).expect_err("must reject version 99");
        assert_eq!(
            err,
            DomainError::UnsupportedSchemaVersion {
                artifact: "analysis.json",
                expected: ANALYSIS_SCHEMA_VERSION,
                found: 99,
            }
        );

        let mut catalog =
            AnalysisCatalog::new(Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap());
        catalog.schema_version = 2;
        assert_eq!(
            catalog.to_json_pretty().unwrap_err(),
            DomainError::UnsupportedSchemaVersion {
                artifact: "analysis.json",
                expected: ANALYSIS_SCHEMA_VERSION,
                found: 2,
            }
        );
    }
}
