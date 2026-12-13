use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::domain::analysis::{AnalysisError, AnalysisErrorKind, IgnoredSummary};
use crate::domain::audio::AudioFormat;
use crate::domain::ids::{RelativePath, SourceRootId};

use super::audio_probe;
use super::csv_parser::{self, CsvKind};

/// Discovered supported audio file awaiting hashing and tag probing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAudio {
    pub rel_path: RelativePath,
    pub abs_path: PathBuf,
    pub format: AudioFormat,
    pub parent_folder_name: Option<String>,
    pub original_filename: String,
}

/// Discovered album art image located in a directory containing audio files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAlbumArt {
    pub rel_path: RelativePath,
    pub abs_path: PathBuf,
    pub album_folder_rel: Option<RelativePath>,
    pub extension: String,
}

/// Discovered Takeout CSV (playlist or companion metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredCsv {
    pub rel_path: RelativePath,
    pub abs_path: PathBuf,
}

/// Complete read-only discovery result for a single configured root directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScannedRoot {
    pub audio_files: Vec<DiscoveredAudio>,
    pub album_art: Vec<DiscoveredAlbumArt>,
    pub playlist_csvs: Vec<DiscoveredCsv>,
    pub companion_metadata_csvs: Vec<DiscoveredCsv>,
    pub ignored_summary: IgnoredSummary,
    pub errors: Vec<AnalysisError>,
}

struct RegularFileEntry {
    rel_path: RelativePath,
    abs_path: PathBuf,
    content_detected_format: Option<AudioFormat>,
}

/// Deterministically scans `root_path` read-only without following symlinks and
/// classifies every discovered file.
pub fn scan_root(root_id: &SourceRootId, root_path: &Path) -> ScannedRoot {
    let mut result = ScannedRoot::default();
    let mut regular_files = Vec::new();
    let mut audio_directories: BTreeSet<Option<RelativePath>> = BTreeSet::new();

    for entry_result in WalkDir::new(root_path)
        .follow_links(false)
        .sort_by_file_name()
    {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(err) => {
                let rel_path = err
                    .path()
                    .and_then(|p| p.strip_prefix(root_path).ok())
                    .and_then(|p| RelativePath::from_path(p).ok())
                    .unwrap_or_else(|| {
                        RelativePath::from_validated_segments(vec!["_walk_error".to_string()])
                    });
                result.errors.push(AnalysisError {
                    root_id: root_id.clone(),
                    rel_path,
                    kind: AnalysisErrorKind::Io,
                    message: err.to_string(),
                });
                continue;
            }
        };

        if entry.depth() == 0 {
            continue;
        }

        let abs_path = entry.path().to_path_buf();
        let rel_path = match abs_path.strip_prefix(root_path) {
            Ok(stripped) => match RelativePath::from_path(stripped) {
                Ok(rel) => rel,
                Err(err) => {
                    result.errors.push(AnalysisError {
                        root_id: root_id.clone(),
                        rel_path: RelativePath::from_validated_segments(vec![
                            "_invalid_path".to_string(),
                        ]),
                        kind: AnalysisErrorKind::Io,
                        message: format!("invalid relative path '{}': {err}", abs_path.display()),
                    });
                    continue;
                }
            },
            Err(err) => {
                result.errors.push(AnalysisError {
                    root_id: root_id.clone(),
                    rel_path: RelativePath::from_validated_segments(vec![
                        "_invalid_path".to_string(),
                    ]),
                    kind: AnalysisErrorKind::Io,
                    message: format!(
                        "failed to strip root prefix for '{}': {err}",
                        abs_path.display()
                    ),
                });
                continue;
            }
        };

        if entry.file_type().is_symlink() {
            result.errors.push(AnalysisError {
                root_id: root_id.clone(),
                rel_path,
                kind: AnalysisErrorKind::SymlinkSkipped,
                message: "symlink skipped during read-only scan".to_string(),
            });
            continue;
        }

        if !entry.file_type().is_file() {
            continue;
        }

        let file_name = rel_path.file_name().unwrap_or_default();
        let mut content_detected_format = None;
        if !is_apple_double(file_name) && !is_macos_metadata_file(file_name) {
            if let Some(ext) = rel_path.extension() {
                if AudioFormat::from_extension(ext).is_some() {
                    audio_directories.insert(rel_path.parent());
                }
            } else {
                match audio_probe::detect_audio_format_by_content(&abs_path) {
                    Ok(Some(format)) => {
                        content_detected_format = Some(format);
                        audio_directories.insert(rel_path.parent());
                    }
                    Ok(None) => {}
                    Err(err) => {
                        result.errors.push(AnalysisError {
                            root_id: root_id.clone(),
                            rel_path,
                            kind: AnalysisErrorKind::Io,
                            message: format!("failed to inspect extensionless file: {err}"),
                        });
                        continue;
                    }
                }
            }
        }

        regular_files.push(RegularFileEntry {
            rel_path,
            abs_path,
            content_detected_format,
        });
    }

    for file in regular_files {
        let original_filename = file.rel_path.file_name().unwrap_or_default().to_string();
        if is_apple_double(&original_filename) {
            record_ignored_file(
                &mut result,
                root_id,
                &file.rel_path,
                &file.abs_path,
                Some("appledouble"),
            );
            continue;
        }

        if let Some(format) = file.content_detected_format {
            let parent_folder_name = file
                .rel_path
                .parent()
                .and_then(|p| p.file_name().map(str::to_string));
            result.audio_files.push(DiscoveredAudio {
                rel_path: file.rel_path,
                abs_path: file.abs_path,
                format,
                parent_folder_name,
                original_filename,
            });
            continue;
        }

        let lower_ext = file.rel_path.extension().map(str::to_ascii_lowercase);

        if let Some(ref ext) = lower_ext {
            if let Some(format) = AudioFormat::from_extension(ext) {
                let parent_folder_name = file
                    .rel_path
                    .parent()
                    .and_then(|p| p.file_name().map(str::to_string));

                result.audio_files.push(DiscoveredAudio {
                    rel_path: file.rel_path,
                    abs_path: file.abs_path,
                    format,
                    parent_folder_name,
                    original_filename,
                });
                continue;
            }

            if is_album_art_extension(ext) {
                let album_folder_rel = file.rel_path.parent();
                if audio_directories.contains(&album_folder_rel) {
                    result.album_art.push(DiscoveredAlbumArt {
                        rel_path: file.rel_path,
                        abs_path: file.abs_path,
                        album_folder_rel,
                        extension: ext.clone(),
                    });
                    continue;
                }
            }

            if ext == "csv" {
                match csv_parser::classify_csv_file(&file.abs_path) {
                    Ok(CsvKind::Playlist) => {
                        result.playlist_csvs.push(DiscoveredCsv {
                            rel_path: file.rel_path,
                            abs_path: file.abs_path,
                        });
                        continue;
                    }
                    Ok(CsvKind::CompanionMetadata) => {
                        result.companion_metadata_csvs.push(DiscoveredCsv {
                            rel_path: file.rel_path,
                            abs_path: file.abs_path,
                        });
                        continue;
                    }
                    Ok(CsvKind::Ignored) => {}
                    Err(err) => {
                        result.errors.push(AnalysisError {
                            root_id: root_id.clone(),
                            rel_path: file.rel_path,
                            kind: AnalysisErrorKind::Io,
                            message: format!("failed to inspect CSV file: {err}"),
                        });
                        continue;
                    }
                }
            }
        }

        record_ignored_file(
            &mut result,
            root_id,
            &file.rel_path,
            &file.abs_path,
            lower_ext.as_deref(),
        );
    }

    result
}

fn is_apple_double(file_name: &str) -> bool {
    file_name.starts_with("._")
}

fn is_macos_metadata_file(file_name: &str) -> bool {
    matches!(file_name, "Icon\r" | ".DS_Store")
}

fn is_album_art_extension(lower_ext: &str) -> bool {
    matches!(lower_ext, "jpg" | "jpeg" | "png")
}

fn record_ignored_file(
    result: &mut ScannedRoot,
    root_id: &SourceRootId,
    rel_path: &RelativePath,
    abs_path: &Path,
    category: Option<&str>,
) {
    let size_bytes = match std::fs::metadata(abs_path) {
        Ok(meta) => meta.len(),
        Err(err) => {
            result.errors.push(AnalysisError {
                root_id: root_id.clone(),
                rel_path: rel_path.clone(),
                kind: AnalysisErrorKind::Io,
                message: format!("failed to read ignored file metadata: {err}"),
            });
            return;
        }
    };
    record_ignored(&mut result.ignored_summary, category, size_bytes);
}

fn record_ignored(summary: &mut IgnoredSummary, lower_ext: Option<&str>, size_bytes: u64) {
    let key = lower_ext.unwrap_or("(none)").to_string();
    summary.total_files += 1;
    summary.total_bytes += size_bytes;
    let entry = summary.by_extension.entry(key).or_default();
    entry.file_count += 1;
    entry.total_bytes += size_bytes;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::analysis::AnalysisErrorKind;

    #[test]
    fn scan_root_classifies_audio_art_csvs_and_ignored_files_deterministically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        // Album directory with cover art alphabetically BEFORE the audio file
        let album_dir = root.join("Dark Side");
        std::fs::create_dir_all(&album_dir).unwrap();
        std::fs::write(album_dir.join("00_cover.JPG"), b"fake-jpeg").unwrap();
        std::fs::write(album_dir.join("02 - Breathe.mp3"), b"mp3-b").unwrap();
        std::fs::write(album_dir.join("01 - Speak To Me.FLAC"), b"flac-a").unwrap();

        // Stray HTML boilerplate and stray image in a directory with NO audio
        let html_dir = root.join("archive_browser");
        std::fs::create_dir_all(&html_dir).unwrap();
        std::fs::write(html_dir.join("banner.png"), b"not-album-art").unwrap();
        std::fs::write(html_dir.join("index.html"), b"<html></html>").unwrap();

        // Takeout CSVs
        let csv_dir = root.join("playlists");
        std::fs::create_dir_all(&csv_dir).unwrap();
        std::fs::write(
            csv_dir.join("Favorites.csv"),
            "Video ID,Playlist Video Creation Timestamp\nzPUA2RB6EOg,2020-07-22T01:32:49+00:00\n",
        )
        .unwrap();
        std::fs::write(
            csv_dir.join("music library songs.csv"),
            "Video ID,Song Title,Album Title,Artist Name 1\nzPUA2RB6EOg,Song,Album,Artist\n",
        )
        .unwrap();
        std::fs::write(csv_dir.join("unrelated.csv"), "Foo,Bar\n1,2\n").unwrap();

        let root_id = SourceRootId::new("takeout-1").unwrap();
        let scanned = scan_root(&root_id, root);

        assert!(scanned.errors.is_empty());

        // Audio files are deterministically sorted
        let audio_rels: Vec<&str> = scanned
            .audio_files
            .iter()
            .map(|a| a.rel_path.as_str())
            .collect();
        assert_eq!(
            audio_rels,
            vec![
                "Dark Side/01 - Speak To Me.FLAC",
                "Dark Side/02 - Breathe.mp3"
            ]
        );
        assert_eq!(scanned.audio_files[0].format, AudioFormat::Flac);
        assert_eq!(
            scanned.audio_files[0].parent_folder_name.as_deref(),
            Some("Dark Side")
        );

        // Only cover art inside an audio directory is classified as AlbumArt
        assert_eq!(scanned.album_art.len(), 1);
        assert_eq!(
            scanned.album_art[0].rel_path.as_str(),
            "Dark Side/00_cover.JPG"
        );
        assert_eq!(
            scanned.album_art[0]
                .album_folder_rel
                .as_ref()
                .map(RelativePath::as_str),
            Some("Dark Side")
        );
        assert_eq!(scanned.album_art[0].extension, "jpg");

        // CSVs classified properly
        assert_eq!(scanned.playlist_csvs.len(), 1);
        assert_eq!(
            scanned.playlist_csvs[0].rel_path.as_str(),
            "playlists/Favorites.csv"
        );
        assert_eq!(scanned.companion_metadata_csvs.len(), 1);
        assert_eq!(
            scanned.companion_metadata_csvs[0].rel_path.as_str(),
            "playlists/music library songs.csv"
        );

        // Stray banner.png, index.html, and unrelated.csv are counted in ignored_summary
        assert_eq!(scanned.ignored_summary.total_files, 3);
        assert_eq!(
            scanned
                .ignored_summary
                .by_extension
                .get("png")
                .map(|s| s.file_count),
            Some(1)
        );
        assert_eq!(
            scanned
                .ignored_summary
                .by_extension
                .get("html")
                .map(|s| s.file_count),
            Some(1)
        );
        assert_eq!(
            scanned
                .ignored_summary
                .by_extension
                .get("csv")
                .map(|s| s.file_count),
            Some(1)
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_root_records_symlinks_without_following_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let target = root.join("real.mp3");
        std::fs::write(&target, b"mp3").unwrap();
        std::os::unix::fs::symlink(&target, root.join("link.mp3")).unwrap();

        let root_id = SourceRootId::new("existing-1").unwrap();
        let scanned = scan_root(&root_id, root);

        assert_eq!(scanned.audio_files.len(), 1);
        assert_eq!(scanned.audio_files[0].rel_path.as_str(), "real.mp3");
        assert_eq!(scanned.errors.len(), 1);
        assert_eq!(scanned.errors[0].kind, AnalysisErrorKind::SymlinkSkipped);
        assert_eq!(scanned.errors[0].rel_path.as_str(), "link.mp3");
    }

    #[test]
    fn scan_root_ignores_macos_appledouble_sidecar_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let album_dir = dir.path().join("Album");
        std::fs::create_dir_all(&album_dir).unwrap();
        std::fs::write(album_dir.join("01 - Song.mp3"), b"real-mp3").unwrap();
        std::fs::write(album_dir.join("._01 - Song.mp3"), b"appledouble-audio").unwrap();
        std::fs::write(album_dir.join("._cover.jpg"), b"appledouble-art").unwrap();
        std::fs::write(album_dir.join("._Favorites.csv"), b"appledouble-csv").unwrap();

        // Directory with ONLY an AppleDouble mp3 + stray cover.jpg must NOT count as an audio dir
        let ghost_dir = dir.path().join("Ghost");
        std::fs::create_dir_all(&ghost_dir).unwrap();
        std::fs::write(ghost_dir.join("._fake.mp3"), b"appledouble-only").unwrap();
        std::fs::write(ghost_dir.join("cover.jpg"), b"stray-jpg").unwrap();

        let root_id = SourceRootId::new("existing-1").unwrap();
        let scanned = scan_root(&root_id, dir.path());

        assert_eq!(scanned.audio_files.len(), 1);
        assert_eq!(
            scanned.audio_files[0].rel_path.as_str(),
            "Album/01 - Song.mp3"
        );
        assert!(scanned.album_art.is_empty());
        assert!(scanned.playlist_csvs.is_empty());
        assert_eq!(
            scanned
                .ignored_summary
                .by_extension
                .get("appledouble")
                .map(|s| s.file_count),
            Some(4)
        );
        assert_eq!(
            scanned
                .ignored_summary
                .by_extension
                .get("jpg")
                .map(|s| s.file_count),
            Some(1)
        );
    }

    #[test]
    fn scan_root_detects_extensionless_audio_via_magic_bytes_and_ignores_icon_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let uploads = dir.path().join("uploads");
        std::fs::create_dir_all(&uploads).unwrap();

        // Valid MP3 frame bytes with no file extension (e.g. Takeout export quirk)
        let mut mp3_bytes = Vec::new();
        let mut frame = vec![0u8; 417];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x90;
        frame[3] = 0x00;
        for _ in 0..4 {
            mp3_bytes.extend_from_slice(&frame);
        }
        std::fs::write(uploads.join("The Innsmouth Look"), &mp3_bytes).unwrap();
        // macOS custom folder Icon\r and plain text README without extension
        std::fs::write(uploads.join("Icon\r"), b"").unwrap();
        std::fs::write(uploads.join("README"), b"notes").unwrap();

        let root_id = SourceRootId::new("takeout-1").unwrap();
        let scanned = scan_root(&root_id, dir.path());

        assert!(scanned.errors.is_empty());
        assert_eq!(scanned.audio_files.len(), 1);
        assert_eq!(
            scanned.audio_files[0].rel_path.as_str(),
            "uploads/The Innsmouth Look"
        );
        assert_eq!(scanned.audio_files[0].format, AudioFormat::Mp3);
        assert_eq!(
            scanned
                .ignored_summary
                .by_extension
                .get("(none)")
                .map(|s| s.file_count),
            Some(2)
        );
    }
}
