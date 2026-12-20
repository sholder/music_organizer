use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::ids::{ContentHash, RelativePath};
use super::time::Timestamp;

/// Category of item processed during Stage 3 execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionItemKind {
    Audio,
    AlbumArt,
    Playlist,
}

/// Per-item outcome recorded during Stage 3 execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOutcome {
    Copied,
    Replaced,
    SkippedAlreadyPresent,
    Written,
    Failed,
}

/// Single JSONL audit event appended to `execution_log.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionEvent {
    pub timestamp: Timestamp,
    pub kind: ExecutionItemKind,
    pub target_rel_path: RelativePath,
    pub source_path: Option<PathBuf>,
    pub content_hash: Option<ContentHash>,
    pub bytes_written: Option<u64>,
    pub outcome: ExecutionOutcome,
    pub error: Option<String>,
}

impl ExecutionEvent {
    pub fn to_jsonl_line(&self) -> Result<String, DomainError> {
        serde_json::to_string(self).map_err(|err| DomainError::InvalidArtifact {
            artifact: "execution_log.jsonl",
            message: err.to_string(),
        })
    }

    pub fn from_jsonl_line(line: &str) -> Result<Self, DomainError> {
        serde_json::from_str(line.trim()).map_err(|err| DomainError::InvalidArtifact {
            artifact: "execution_log.jsonl",
            message: err.to_string(),
        })
    }
}

/// Aggregate summary of a Stage 3 execution run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionSummary {
    pub copied_count: u64,
    #[serde(default)]
    pub replaced_count: u64,
    pub skipped_already_present_count: u64,
    pub playlists_written_count: u64,
    pub failed_count: u64,
    pub total_bytes_copied: u64,
    pub dry_run: bool,
}

impl ExecutionSummary {
    pub fn record_event(&mut self, event: &ExecutionEvent) {
        match event.outcome {
            ExecutionOutcome::Copied => {
                self.copied_count += 1;
                if let Some(bytes) = event.bytes_written {
                    self.total_bytes_copied += bytes;
                }
            }
            ExecutionOutcome::Replaced => {
                self.replaced_count += 1;
                if let Some(bytes) = event.bytes_written {
                    self.total_bytes_copied += bytes;
                }
            }
            ExecutionOutcome::SkippedAlreadyPresent => {
                self.skipped_already_present_count += 1;
            }
            ExecutionOutcome::Written => {
                if event.kind == ExecutionItemKind::Playlist {
                    self.playlists_written_count += 1;
                }
            }
            ExecutionOutcome::Failed => {
                self.failed_count += 1;
            }
        }
    }

    pub fn has_failures(&self) -> bool {
        self.failed_count > 0
    }
}

/// Wall-clock phase durations captured during a Stage 3 (`execute`) run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecutionTimings {
    pub preflight: Duration,
    pub copy_files: Duration,
    pub write_playlists: Duration,
    pub total: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_event_round_trips_single_jsonl_line() {
        let event = ExecutionEvent {
            timestamp: Timestamp::parse_rfc3339("2026-06-03T12:00:00Z").unwrap(),
            kind: ExecutionItemKind::Audio,
            target_rel_path: RelativePath::new("Artist/Album/01 - Song.mp3").unwrap(),
            source_path: Some(PathBuf::from("takeout/song.mp3")),
            content_hash: Some(ContentHash::from_blake3(blake3::hash(b"audio"))),
            bytes_written: Some(2048),
            outcome: ExecutionOutcome::Copied,
            error: None,
        };

        let line = event.to_jsonl_line().expect("serialize jsonl");
        assert!(!line.contains('\n'));
        let parsed = ExecutionEvent::from_jsonl_line(&line).expect("parse jsonl");
        assert_eq!(parsed, event);
    }

    #[test]
    fn execution_summary_accumulates_event_counts() {
        let ts = Timestamp::parse_rfc3339("2026-06-03T12:00:00Z").unwrap();
        let mut summary = ExecutionSummary::default();

        summary.record_event(&ExecutionEvent {
            timestamp: ts,
            kind: ExecutionItemKind::Audio,
            target_rel_path: RelativePath::new("A/B/01.mp3").unwrap(),
            source_path: None,
            content_hash: None,
            bytes_written: Some(1000),
            outcome: ExecutionOutcome::Copied,
            error: None,
        });
        summary.record_event(&ExecutionEvent {
            timestamp: ts,
            kind: ExecutionItemKind::Audio,
            target_rel_path: RelativePath::new("A/B/02.mp3").unwrap(),
            source_path: None,
            content_hash: None,
            bytes_written: None,
            outcome: ExecutionOutcome::SkippedAlreadyPresent,
            error: None,
        });
        summary.record_event(&ExecutionEvent {
            timestamp: ts,
            kind: ExecutionItemKind::Playlist,
            target_rel_path: RelativePath::new("Playlists/Mix.m3u8").unwrap(),
            source_path: None,
            content_hash: None,
            bytes_written: Some(128),
            outcome: ExecutionOutcome::Written,
            error: None,
        });
        summary.record_event(&ExecutionEvent {
            timestamp: ts,
            kind: ExecutionItemKind::AlbumArt,
            target_rel_path: RelativePath::new("A/B/cover.jpg").unwrap(),
            source_path: None,
            content_hash: None,
            bytes_written: None,
            outcome: ExecutionOutcome::Failed,
            error: Some("disk full".to_string()),
        });

        assert_eq!(summary.copied_count, 1);
        assert_eq!(summary.total_bytes_copied, 1000);
        assert_eq!(summary.skipped_already_present_count, 1);
        assert_eq!(summary.playlists_written_count, 1);
        assert_eq!(summary.failed_count, 1);
        assert!(summary.has_failures());
    }
}
