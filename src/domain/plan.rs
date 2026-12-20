use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::audio::{AudioProperties, AudioTags, CoreTagField, DiscNumber, TrackNumber};
use super::ids::{CollisionId, ContentHash, RelativePath, SourceRootId, VideoId};
use super::source::{SourceRole, SourceRoot};
use super::time::{Timestamp, TrackDuration};

pub const PLAN_SCHEMA_VERSION: u32 = 1;

/// Type of file copied during Stage 3 execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyKind {
    Audio,
    AlbumArt,
}

/// Planned bit-for-bit file copy operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyOperation {
    pub kind: CopyKind,
    pub source_path: PathBuf,
    pub source_size_bytes: u64,
    pub source_hash: ContentHash,
    pub target_rel_path: RelativePath,
}

/// Existing file in `--target-root` that will be archived (never permanently
/// deleted) when superseded by a verified quality upgrade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplacedFile {
    pub target_rel_path: RelativePath,
    pub expected_hash: ContentHash,
    pub expected_size_bytes: u64,
}

/// Planned safe, reversible quality-upgrade replacement operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceOperation {
    pub kind: CopyKind,
    pub source_path: PathBuf,
    pub source_size_bytes: u64,
    pub source_hash: ContentHash,
    pub target_rel_path: RelativePath,
    pub replaced_files: Vec<ReplacedFile>,
}

/// Exact byte-identical duplicates collapsed onto a single canonical target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedDuplicate {
    pub canonical_target_rel: RelativePath,
    pub content_hash: ContentHash,
    pub skipped_sources: Vec<PathBuf>,
}

/// Files already verified in an existing unified target root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlreadyPresentRecord {
    pub target_rel_path: RelativePath,
    pub content_hash: ContentHash,
    pub matching_sources: Vec<PathBuf>,
}

/// Reason why multiple distinct files collided in Stage 2 planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionReason {
    SamePath,
    CrossFormatTrack,
}

/// Candidate audio file participating in a non-identical collision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollisionCandidate {
    pub root_id: SourceRootId,
    pub role: SourceRole,
    pub source_path: PathBuf,
    pub content_hash: ContentHash,
    pub properties: AudioProperties,
    pub tags: AudioTags,
    pub original_target_rel: RelativePath,
}

/// Recorded non-identical collision with winner/loser ranking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollisionRecord {
    pub collision_id: CollisionId,
    pub reason: CollisionReason,
    pub target_rel_path: RelativePath,
    pub winner: CollisionCandidate,
    pub losers: Vec<CollisionCandidate>,
    pub overridden: bool,
    #[serde(default)]
    pub keep_both: bool,
}

/// Provenance of an inferred metadata suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceSource {
    CompanionCsv,
    ParentFolder,
    FilenamePattern,
}

/// Suggested tag field value paired with its inference source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferredField<T> {
    pub value: T,
    pub source: InferenceSource,
}

/// Context-based tag suggestions for a file with missing embedded tags.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferredSuggestions {
    pub album_artist: Option<InferredField<String>>,
    pub artist: Option<InferredField<String>>,
    pub album: Option<InferredField<String>>,
    pub title: Option<InferredField<String>>,
    pub track_number: Option<InferredField<TrackNumber>>,
    pub disc_number: Option<InferredField<DiscNumber>>,
}

/// Record of an audio file with incomplete embedded metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingTagRecord {
    pub source_path: PathBuf,
    pub content_hash: ContentHash,
    pub missing_fields: Vec<CoreTagField>,
    pub existing_tags: AudioTags,
    pub inferred_suggestions: InferredSuggestions,
    pub planned_target_rel: RelativePath,
    pub routed_to_unsorted: bool,
    #[serde(default)]
    pub override_applied: bool,
    /// True when at least one missing field in `effective_tags` was filled from a
    /// `CompanionCsv` match via `--use-takeout-csv` (including tracks that still
    /// routed to unsorted or later lost a collision).
    #[serde(default)]
    pub csv_assisted: bool,
}

/// Advisory emitted when an existing `<Album>/` folder splits across multiple artists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitCompilationAdvisory {
    pub source_album_folder: String,
    pub resolved_artists: Vec<String>,
    pub track_count: usize,
}

/// Strategy that resolved a playlist entry to a local planned track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistMatchKind {
    Override,
    Strict,
    RelaxedAlbum,
}

/// Playlist entry matched to a planned local track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchedPlaylistEntry {
    pub video_id: VideoId,
    pub target_rel_path: RelativePath,
    pub display_artist: Option<String>,
    pub display_title: Option<String>,
    #[serde(
        default,
        rename = "duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub duration: Option<TrackDuration>,
    pub match_kind: PlaylistMatchKind,
}

/// Playlist entry resolved from Takeout CSV metadata but missing locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmatchedPlaylistEntry {
    pub video_id: VideoId,
    pub title: Option<String>,
    pub album: Option<String>,
    pub artists: Vec<String>,
}

/// Playlist entry matching multiple local tracks ambiguously.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbiguousPlaylistEntry {
    pub video_id: VideoId,
    pub title: Option<String>,
    pub album: Option<String>,
    pub artists: Vec<String>,
    pub candidate_targets: Vec<RelativePath>,
}

/// Planned `.m3u8` playlist output and match diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedPlaylist {
    pub playlist_name: String,
    pub target_rel_path: RelativePath,
    pub matched_entries: Vec<MatchedPlaylistEntry>,
    pub unmatched_entries: Vec<UnmatchedPlaylistEntry>,
    pub unresolved_video_ids: Vec<VideoId>,
    pub ambiguous_entries: Vec<AmbiguousPlaylistEntry>,
}

/// High-level summary metrics for a migration plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSummary {
    pub total_files_to_copy: u64,
    pub total_bytes_to_copy: u64,
    pub exact_duplicate_files_skipped: u64,
    pub already_in_target_count: u64,
    pub collision_count: u64,
    pub missing_tag_count: u64,
    pub unsorted_count: u64,
    /// Count of surviving non-unsorted audio placements (including `overridden + csv`
    /// hybrids, excluding collision losers and unsorted files) where `--use-takeout-csv`
    /// supplied at least one surviving tag field.
    #[serde(default)]
    pub csv_assisted_count: u64,
    #[serde(default)]
    pub quality_upgrades_count: u64,
    pub playlists_planned: u64,
    pub playlist_entries_matched: u64,
    pub playlist_entries_unmatched: u64,
    pub playlist_entries_unresolved: u64,
    pub playlist_entries_ambiguous: u64,
}

/// Versioned Stage 2 output plan (`plan.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationPlan {
    pub schema_version: u32,
    pub created_at: Timestamp,
    pub analysis_created_at: Timestamp,
    pub target_root: PathBuf,
    #[serde(default)]
    pub source_roots: Vec<SourceRoot>,
    pub copy_operations: Vec<CopyOperation>,
    #[serde(default)]
    pub replace_operations: Vec<ReplaceOperation>,
    pub skipped_exact_duplicates: Vec<SkippedDuplicate>,
    pub already_in_target: Vec<AlreadyPresentRecord>,
    pub collisions: Vec<CollisionRecord>,
    pub missing_tag_records: Vec<MissingTagRecord>,
    #[serde(default)]
    pub split_compilation_advisories: Vec<SplitCompilationAdvisory>,
    pub playlists: Vec<PlannedPlaylist>,
    pub summary: PlanSummary,
}

impl MigrationPlan {
    /// Creates a new empty Stage 2 migration plan with the current schema version.
    pub fn new(
        created_at: Timestamp,
        analysis_created_at: Timestamp,
        target_root: PathBuf,
    ) -> Self {
        Self {
            schema_version: PLAN_SCHEMA_VERSION,
            created_at,
            analysis_created_at,
            target_root,
            source_roots: Vec::new(),
            copy_operations: Vec::new(),
            replace_operations: Vec::new(),
            skipped_exact_duplicates: Vec::new(),
            already_in_target: Vec::new(),
            collisions: Vec::new(),
            missing_tag_records: Vec::new(),
            split_compilation_advisories: Vec::new(),
            playlists: Vec::new(),
            summary: PlanSummary::default(),
        }
    }

    /// Parses and validates a `plan.json` string, rejecting mismatched schema versions.
    pub fn from_json_str(raw: &str) -> Result<Self, DomainError> {
        super::check_json_schema_version(raw, "plan.json", PLAN_SCHEMA_VERSION)?;
        serde_json::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
            artifact: "plan.json",
            message: err.to_string(),
        })
    }

    /// Serializes this plan to pretty-printed JSON after verifying `schema_version`.
    pub fn to_json_pretty(&self) -> Result<String, DomainError> {
        if self.schema_version != PLAN_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion {
                artifact: "plan.json",
                expected: PLAN_SCHEMA_VERSION,
                found: self.schema_version,
            });
        }
        serde_json::to_string_pretty(self).map_err(|err| DomainError::InvalidArtifact {
            artifact: "plan.json",
            message: err.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_plan_round_trips_json() {
        let created_at = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let analysis_at = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let mut plan = MigrationPlan::new(created_at, analysis_at, PathBuf::from("unified"));
        plan.copy_operations.push(CopyOperation {
            kind: CopyKind::Audio,
            source_path: PathBuf::from("takeout/song.mp3"),
            source_size_bytes: 4096,
            source_hash: ContentHash::from_blake3(blake3::hash(b"mp3-bytes")),
            target_rel_path: RelativePath::new("Artist/Album/01 - Song.mp3").unwrap(),
        });
        plan.summary.total_files_to_copy = 1;
        plan.summary.total_bytes_to_copy = 4096;

        let json = plan.to_json_pretty().expect("serialize plan");
        let parsed = MigrationPlan::from_json_str(&json).expect("deserialize plan");
        assert_eq!(parsed, plan);
    }

    #[test]
    fn migration_plan_deserializes_legacy_v1_json_without_csv_assisted_fields() {
        let created_at = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let mut plan = MigrationPlan::new(created_at, created_at, PathBuf::from("unified"));
        plan.missing_tag_records.push(MissingTagRecord {
            source_path: PathBuf::from("takeout/untagged.mp3"),
            content_hash: ContentHash::from_blake3(blake3::hash(b"legacy")),
            missing_fields: vec![CoreTagField::Artist],
            existing_tags: AudioTags::default(),
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("_Unsorted/untagged.mp3").unwrap(),
            routed_to_unsorted: true,
            override_applied: false,
            csv_assisted: false,
        });

        // Strip FR-01 optional fields to simulate a pre-FR-01 schema v1 plan.json
        let mut value = serde_json::to_value(&plan).expect("to value");
        value["summary"]
            .as_object_mut()
            .unwrap()
            .remove("csv_assisted_count");
        value["missing_tag_records"][0]
            .as_object_mut()
            .unwrap()
            .remove("csv_assisted");
        let legacy_json = serde_json::to_string_pretty(&value).expect("serialize legacy");

        let parsed = MigrationPlan::from_json_str(&legacy_json).expect("parse legacy v1 plan");
        assert_eq!(parsed.summary.csv_assisted_count, 0);
        assert!(!parsed.missing_tag_records[0].csv_assisted);
    }

    #[test]
    fn migration_plan_rejects_mismatched_schema_version() {
        let raw = r#"{"schema_version": 42}"#;
        let err = MigrationPlan::from_json_str(raw).expect_err("must reject version 42");
        assert_eq!(
            err,
            DomainError::UnsupportedSchemaVersion {
                artifact: "plan.json",
                expected: PLAN_SCHEMA_VERSION,
                found: 42,
            }
        );

        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let mut plan = MigrationPlan::new(ts, ts, PathBuf::from("unified"));
        plan.schema_version = 7;
        assert_eq!(
            plan.to_json_pretty().unwrap_err(),
            DomainError::UnsupportedSchemaVersion {
                artifact: "plan.json",
                expected: PLAN_SCHEMA_VERSION,
                found: 7,
            }
        );
    }
}
