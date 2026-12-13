use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::audio::{AudioFormat, AudioProperties, AudioTags};
use super::ids::{ContentHash, RelativePath, SourceRootId};

/// Origin role of a scanned directory root.
///
/// Ordered by precedence for deduplication and collision tie-breaking:
/// `ExistingUnifiedTarget > ExistingLibrary > TakeoutExport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceRole {
    TakeoutExport,
    ExistingLibrary,
    ExistingUnifiedTarget,
}

/// Classification of a file discovered during Stage 1 scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Audio(AudioFormat),
    AlbumArt,
    PlaylistCsv,
    CompanionMetadataCsv,
    Ignored,
}

/// Configured directory root scanned in Stage 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRoot {
    pub id: SourceRootId,
    pub role: SourceRole,
    pub root_path: PathBuf,
}

/// Cataloged audio file entry from Stage 1 analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFileRecord {
    pub root_id: SourceRootId,
    pub rel_path: RelativePath,
    pub size_bytes: u64,
    pub content_hash: ContentHash,
    pub properties: AudioProperties,
    pub tags: AudioTags,
    pub parent_folder_name: Option<String>,
    pub original_filename: String,
}

/// Cataloged folder-level album art sidecar image from Stage 1 analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumArtRecord {
    pub root_id: SourceRootId,
    pub rel_path: RelativePath,
    pub album_folder_rel: Option<RelativePath>,
    pub size_bytes: u64,
    pub content_hash: ContentHash,
    pub extension: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_role_precedence_matches_design_order() {
        assert!(SourceRole::ExistingUnifiedTarget > SourceRole::ExistingLibrary);
        assert!(SourceRole::ExistingLibrary > SourceRole::TakeoutExport);
    }
}
