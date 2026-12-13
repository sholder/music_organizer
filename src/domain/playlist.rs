use serde::{Deserialize, Serialize};

use super::ids::{RelativePath, SourceRootId, VideoId};
use super::time::{Timestamp, TrackDuration};

/// Single track entry parsed from a YouTube Music Takeout playlist CSV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub video_id: VideoId,
    pub added_at: Option<Timestamp>,
}

/// Parsed Takeout playlist CSV record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistRecord {
    pub root_id: SourceRootId,
    pub rel_path: RelativePath,
    pub playlist_name: String,
    pub entries: Vec<PlaylistEntry>,
}

/// Row parsed from a companion Takeout metadata CSV (`music library songs.csv`
/// or `music uploads metadata.csv`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoutMetadataEntry {
    pub source_csv_rel: RelativePath,
    pub video_id: Option<VideoId>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub artists: Vec<String>,
    #[serde(
        default,
        rename = "duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub duration: Option<TrackDuration>,
}
