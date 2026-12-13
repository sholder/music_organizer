use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::audio::{DiscNumber, TrackNumber};
use super::ids::{CollisionId, ContentHash, RelativePath, VideoId};

pub const OVERRIDES_SCHEMA_VERSION: u32 = 1;

/// Placement metadata override keyed by source file content hash.
///
/// Overrides guide target folder/filename placement without modifying audio bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataOverride {
    pub content_hash: ContentHash,
    pub album_artist: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_number: Option<TrackNumber>,
    pub disc_number: Option<DiscNumber>,
    pub is_compilation: Option<bool>,
}

/// Resolution mode for a non-identical collision override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionResolution {
    SelectWinner,
    KeepBoth,
}

/// User override for a non-identical collision detected in Stage 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionOverride {
    pub collision_id: CollisionId,
    pub resolution: CollisionResolution,
    pub winner_hash: Option<ContentHash>,
}

/// Manual mapping from an unresolved or ambiguous playlist Video ID to a target track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistOverride {
    pub video_id: VideoId,
    pub target_rel_path: RelativePath,
}

/// Explicit exclusions for specific source hashes or playlists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExclusionsConfig {
    #[serde(default)]
    pub content_hashes: Vec<ContentHash>,
    #[serde(default)]
    pub playlist_names: Vec<String>,
}

/// User-editable overrides configuration (`overrides.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverridesConfig {
    pub schema_version: u32,
    #[serde(default)]
    pub metadata_overrides: Vec<MetadataOverride>,
    #[serde(default)]
    pub collision_overrides: Vec<CollisionOverride>,
    #[serde(default)]
    pub playlist_overrides: Vec<PlaylistOverride>,
    #[serde(default)]
    pub exclusions: ExclusionsConfig,
}

impl Default for OverridesConfig {
    fn default() -> Self {
        Self {
            schema_version: OVERRIDES_SCHEMA_VERSION,
            metadata_overrides: Vec::new(),
            collision_overrides: Vec::new(),
            playlist_overrides: Vec::new(),
            exclusions: ExclusionsConfig::default(),
        }
    }
}

impl OverridesConfig {
    /// Parses and validates an `overrides.toml` document.
    ///
    /// Rejects unknown keys (`deny_unknown_fields`), mismatched schema versions,
    /// duplicate keys, and invalid collision resolution combinations.
    pub fn from_toml_str(raw: &str) -> Result<Self, DomainError> {
        super::check_toml_schema_version(raw, "overrides.toml", OVERRIDES_SCHEMA_VERSION)?;
        let config: Self = toml::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
            artifact: "overrides.toml",
            message: err.to_string(),
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Validates and serializes this overrides configuration as pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, DomainError> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|err| DomainError::InvalidArtifact {
            artifact: "overrides.toml",
            message: err.to_string(),
        })
    }

    /// Validates schema version, key uniqueness, and collision resolution invariants.
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.schema_version != OVERRIDES_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion {
                artifact: "overrides.toml",
                expected: OVERRIDES_SCHEMA_VERSION,
                found: self.schema_version,
            });
        }

        let mut seen_metadata = BTreeSet::new();
        for entry in &self.metadata_overrides {
            if !seen_metadata.insert(entry.content_hash) {
                return Err(DomainError::InvalidOverrides(format!(
                    "duplicate metadata_overrides entry for content_hash {}",
                    entry.content_hash
                )));
            }
        }

        let mut seen_collisions = BTreeSet::new();
        for entry in &self.collision_overrides {
            if !seen_collisions.insert(entry.collision_id.clone()) {
                return Err(DomainError::InvalidOverrides(format!(
                    "duplicate collision_overrides entry for collision_id {}",
                    entry.collision_id
                )));
            }
            match (entry.resolution, entry.winner_hash) {
                (CollisionResolution::SelectWinner, None) => {
                    return Err(DomainError::InvalidOverrides(format!(
                        "collision_overrides entry {} with resolution 'select_winner' must specify winner_hash",
                        entry.collision_id
                    )));
                }
                (CollisionResolution::KeepBoth, Some(_)) => {
                    return Err(DomainError::InvalidOverrides(format!(
                        "collision_overrides entry {} with resolution 'keep_both' must not specify winner_hash",
                        entry.collision_id
                    )));
                }
                _ => {}
            }
        }

        let mut seen_playlists = BTreeSet::new();
        for entry in &self.playlist_overrides {
            if !seen_playlists.insert(entry.video_id.clone()) {
                return Err(DomainError::InvalidOverrides(format!(
                    "duplicate playlist_overrides entry for video_id {}",
                    entry.video_id
                )));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hash(seed: &[u8]) -> String {
        ContentHash::from_blake3(blake3::hash(seed)).to_hex()
    }

    #[test]
    fn overrides_parses_full_valid_toml_and_round_trips() {
        let h1 = sample_hash(b"missing-tag-track");
        let h2 = sample_hash(b"collision-winner");
        let h3 = sample_hash(b"excluded-track");
        let raw = format!(
            r#"
schema_version = 1

[[metadata_overrides]]
content_hash = "{h1}"
album_artist = "Pink Floyd"
artist = "Pink Floyd"
album = "Wish You Were Here"
title = "Shine On You Crazy Diamond"
track_number = 1
disc_number = 1

[[collision_overrides]]
collision_id = "col-0001"
resolution = "select_winner"
winner_hash = "{h2}"

[[playlist_overrides]]
video_id = "zPUA2RB6EOg"
target_rel_path = "Pink Floyd/Wish You Were Here/01 - Shine On You Crazy Diamond.flac"

[exclusions]
content_hashes = ["{h3}"]
playlist_names = ["Old Mix"]
"#
        );

        let parsed = OverridesConfig::from_toml_str(&raw).expect("valid overrides.toml");
        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.metadata_overrides.len(), 1);
        assert_eq!(parsed.collision_overrides.len(), 1);
        assert_eq!(parsed.playlist_overrides.len(), 1);
        assert_eq!(parsed.exclusions.content_hashes.len(), 1);
        assert_eq!(parsed.exclusions.playlist_names, vec!["Old Mix"]);

        let serialized = parsed.to_toml_string().expect("serialize toml");
        let reparsed = OverridesConfig::from_toml_str(&serialized).expect("reparse toml");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn overrides_rejects_unknown_fields() {
        let h1 = sample_hash(b"unknown-field-test");
        let cases = [
            (
                "top-level".to_string(),
                "schema_version = 1\ntypo_key = \"oops\"\n".to_string(),
            ),
            (
                "metadata_overrides".to_string(),
                format!(
                    "schema_version = 1\n[[metadata_overrides]]\ncontent_hash = \"{h1}\"\nextra = 1\n"
                ),
            ),
            (
                "collision_overrides".to_string(),
                "schema_version = 1\n[[collision_overrides]]\ncollision_id = \"col-1\"\nresolution = \"keep_both\"\nextra = 1\n"
                    .to_string(),
            ),
            (
                "playlist_overrides".to_string(),
                "schema_version = 1\n[[playlist_overrides]]\nvideo_id = \"abc\"\ntarget_rel_path = \"A/B/01.mp3\"\nextra = 1\n"
                    .to_string(),
            ),
            (
                "exclusions".to_string(),
                "schema_version = 1\n[exclusions]\nextra = []\n".to_string(),
            ),
        ];

        let mut failures = Vec::new();
        for (label, raw) in cases {
            if !matches!(
                OverridesConfig::from_toml_str(&raw),
                Err(DomainError::InvalidArtifact { .. })
            ) {
                failures.push(format!(
                    "expected InvalidArtifact for unknown field in {label}"
                ));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn overrides_rejects_mismatched_schema_version() {
        let raw = r#"
schema_version = 2
future_section = true
"#;
        let err = OverridesConfig::from_toml_str(raw).expect_err("must reject version 2");
        assert_eq!(
            err,
            DomainError::UnsupportedSchemaVersion {
                artifact: "overrides.toml",
                expected: OVERRIDES_SCHEMA_VERSION,
                found: 2,
            }
        );
    }

    #[test]
    fn overrides_validates_collision_resolution_invariants() {
        let h1 = sample_hash(b"winner");
        let valid_keep_both = r#"
schema_version = 1

[[collision_overrides]]
collision_id = "col-0001"
resolution = "keep_both"
"#;
        let parsed = OverridesConfig::from_toml_str(valid_keep_both).expect("valid keep_both");
        assert_eq!(
            parsed.collision_overrides[0].resolution,
            CollisionResolution::KeepBoth
        );
        assert_eq!(parsed.collision_overrides[0].winner_hash, None);

        let missing_winner = r#"
schema_version = 1

[[collision_overrides]]
collision_id = "col-0001"
resolution = "select_winner"
"#;
        assert!(matches!(
            OverridesConfig::from_toml_str(missing_winner),
            Err(DomainError::InvalidOverrides(_))
        ));

        let unexpected_winner = format!(
            r#"
schema_version = 1

[[collision_overrides]]
collision_id = "col-0001"
resolution = "keep_both"
winner_hash = "{h1}"
"#
        );
        assert!(matches!(
            OverridesConfig::from_toml_str(&unexpected_winner),
            Err(DomainError::InvalidOverrides(_))
        ));
    }

    #[test]
    fn overrides_rejects_duplicate_override_keys() {
        let h1 = sample_hash(b"dup");
        let cases = [
            (
                "metadata_overrides",
                format!(
                    "schema_version = 1\n[[metadata_overrides]]\ncontent_hash = \"{h1}\"\ntitle = \"First\"\n[[metadata_overrides]]\ncontent_hash = \"{h1}\"\ntitle = \"Second\"\n"
                ),
            ),
            (
                "collision_overrides",
                "schema_version = 1\n[[collision_overrides]]\ncollision_id = \"col-1\"\nresolution = \"keep_both\"\n[[collision_overrides]]\ncollision_id = \"col-1\"\nresolution = \"keep_both\"\n"
                    .to_string(),
            ),
            (
                "playlist_overrides",
                "schema_version = 1\n[[playlist_overrides]]\nvideo_id = \"vid1\"\ntarget_rel_path = \"A/B/01.mp3\"\n[[playlist_overrides]]\nvideo_id = \"vid1\"\ntarget_rel_path = \"A/B/02.mp3\"\n"
                    .to_string(),
            ),
        ];

        let mut failures = Vec::new();
        for (label, raw) in cases {
            if !matches!(
                OverridesConfig::from_toml_str(&raw),
                Err(DomainError::InvalidOverrides(_))
            ) {
                failures.push(format!(
                    "expected InvalidOverrides for duplicate key in {label}"
                ));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }
}
