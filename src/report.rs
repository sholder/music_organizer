use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::domain::analysis::{AnalysisCatalog, AnalysisErrorKind};
use crate::domain::audio::{AudioFormat, CoreTagField, QualityTier};
use crate::domain::ids::{ContentHash, SourceRootId, VideoId};
use crate::domain::source::SourceRole;

/// Renders a deterministic, human-readable Markdown summary report for Stage 1
/// (`analysis_report.md`).
pub fn render_analysis_report(catalog: &AnalysisCatalog) -> String {
    let mut out = String::new();

    let _ = writeln!(out, "# Stage 1 Analysis Report\n");
    let _ = writeln!(out, "- **Generated At**: `{}`", catalog.created_at);
    let _ = writeln!(out, "- **Schema Version**: `{}`", catalog.schema_version);
    let _ = writeln!(out, "- **Roots Scanned**: `{}`", catalog.roots.len());
    let _ = writeln!(
        out,
        "- **Audio Files**: `{}` ({})",
        catalog.audio_files.len(),
        format_bytes(catalog.audio_files.iter().map(|f| f.size_bytes).sum())
    );
    let _ = writeln!(
        out,
        "- **Album Art Files**: `{}` ({})",
        catalog.album_art.len(),
        format_bytes(catalog.album_art.iter().map(|f| f.size_bytes).sum())
    );
    let _ = writeln!(out, "- **Playlists**: `{}`", catalog.playlists.len());
    let _ = writeln!(out, "- **Errors & Warnings**: `{}`\n", catalog.errors.len());

    // 1. Source Roots
    let _ = writeln!(out, "## Source Roots\n");
    if catalog.roots.is_empty() {
        let _ = writeln!(out, "No source roots scanned.\n");
    } else {
        let mut audio_counts: BTreeMap<&SourceRootId, (u64, u64)> = BTreeMap::new();
        for f in &catalog.audio_files {
            let entry = audio_counts.entry(&f.root_id).or_default();
            entry.0 += 1;
            entry.1 += f.size_bytes;
        }
        let mut art_counts: BTreeMap<&SourceRootId, u64> = BTreeMap::new();
        for f in &catalog.album_art {
            *art_counts.entry(&f.root_id).or_default() += 1;
        }
        let mut playlist_counts: BTreeMap<&SourceRootId, u64> = BTreeMap::new();
        for p in &catalog.playlists {
            *playlist_counts.entry(&p.root_id).or_default() += 1;
        }

        let _ = writeln!(
            out,
            "| Root ID | Role | Path | Audio Files | Album Art | Playlists | Audio Size |"
        );
        let _ = writeln!(out, "| --- | --- | --- | ---: | ---: | ---: | ---: |");
        for root in &catalog.roots {
            let (audio_count, audio_bytes) = audio_counts.get(&root.id).copied().unwrap_or((0, 0));
            let art_count = art_counts.get(&root.id).copied().unwrap_or(0);
            let pl_count = playlist_counts.get(&root.id).copied().unwrap_or(0);
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} |",
                format_md_code_cell(root.id.as_str()),
                format_role(root.role),
                format_md_code_cell(&root.root_path.display().to_string()),
                audio_count,
                art_count,
                pl_count,
                format_bytes(audio_bytes)
            );
        }
        let _ = writeln!(out);
    }

    // 2. Audio Formats
    let _ = writeln!(out, "## Audio Formats\n");
    if catalog.audio_files.is_empty() {
        let _ = writeln!(out, "No audio files discovered.\n");
    } else {
        let mut by_format: BTreeMap<AudioFormat, (u64, u64)> = BTreeMap::new();
        for file in &catalog.audio_files {
            let entry = by_format.entry(file.properties.format).or_default();
            entry.0 += 1;
            entry.1 += file.size_bytes;
        }
        let _ = writeln!(out, "| Format | Quality Tier | Files | Total Size |");
        let _ = writeln!(out, "| --- | --- | ---: | ---: |");
        for (format, (count, bytes)) in by_format {
            let tier = match format.quality_tier() {
                QualityTier::Lossless => "lossless",
                QualityTier::Lossy => "lossy",
            };
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} |",
                format,
                tier,
                count,
                format_bytes(bytes)
            );
        }
        let _ = writeln!(out);
    }

    // 3. Exact Duplicates
    let _ = writeln!(out, "## Exact Duplicates\n");
    let mut by_hash: BTreeMap<ContentHash, (u64, u64)> = BTreeMap::new();
    for file in &catalog.audio_files {
        let entry = by_hash
            .entry(file.content_hash)
            .or_insert((0, file.size_bytes));
        entry.0 += 1;
    }
    let unique_hashes = by_hash.len() as u64;
    let mut duplicate_groups: u64 = 0;
    let mut redundant_files: u64 = 0;
    let mut redundant_bytes: u64 = 0;
    for (count, size_bytes) in by_hash.values().copied() {
        if count > 1 {
            duplicate_groups += 1;
            let extras = count - 1;
            redundant_files += extras;
            redundant_bytes = redundant_bytes.saturating_add(extras.saturating_mul(size_bytes));
        }
    }
    let _ = writeln!(
        out,
        "- **Total Audio Files**: {}",
        catalog.audio_files.len()
    );
    let _ = writeln!(out, "- **Unique Content Hashes**: {unique_hashes}");
    let _ = writeln!(out, "- **Duplicate Hash Groups**: {duplicate_groups}");
    let _ = writeln!(out, "- **Redundant Duplicate Files**: {redundant_files}");
    let _ = writeln!(
        out,
        "- **Reclaimable Duplicate Size**: {}\n",
        format_bytes(redundant_bytes)
    );

    // 4. Tag Completeness
    let _ = writeln!(out, "## Tag Completeness\n");
    let mut complete_tags: u64 = 0;
    let mut missing_artist: u64 = 0;
    let mut missing_album: u64 = 0;
    let mut missing_title: u64 = 0;
    let mut missing_track: u64 = 0;
    let mut compilations: u64 = 0;
    for file in &catalog.audio_files {
        let missing = file.tags.missing_core_fields();
        if missing.is_empty() {
            complete_tags += 1;
        } else {
            for field in missing {
                match field {
                    CoreTagField::Artist => missing_artist += 1,
                    CoreTagField::Album => missing_album += 1,
                    CoreTagField::Title => missing_title += 1,
                    CoreTagField::TrackNumber => missing_track += 1,
                }
            }
        }
        if file.tags.is_compilation {
            compilations += 1;
        }
    }
    let _ = writeln!(out, "- **Complete Core Tags**: {complete_tags}");
    let _ = writeln!(out, "- **Missing Artist**: {missing_artist}");
    let _ = writeln!(out, "- **Missing Album**: {missing_album}");
    let _ = writeln!(out, "- **Missing Title**: {missing_title}");
    let _ = writeln!(out, "- **Missing Track Number**: {missing_track}");
    let _ = writeln!(out, "- **Compilation-Flagged Tracks**: {compilations}\n");

    // 5. Playlists & Offline Video ID Coverage
    let _ = writeln!(out, "## Playlists & Offline Video ID Coverage\n");
    let total_playlist_entries: usize = catalog.playlists.iter().map(|p| p.entries.len()).sum();
    let distinct_playlist_vids: BTreeSet<&VideoId> = catalog
        .playlists
        .iter()
        .flat_map(|p| p.entries.iter().map(|e| &e.video_id))
        .collect();
    let indexed_vids: BTreeSet<&VideoId> = catalog
        .takeout_metadata
        .iter()
        .filter_map(|m| m.video_id.as_ref())
        .collect();
    let covered_vids = distinct_playlist_vids
        .iter()
        .filter(|vid| indexed_vids.contains(*vid))
        .count();
    let coverage_display = if distinct_playlist_vids.is_empty() {
        "0 / 0 (N/A)".to_string()
    } else {
        let pct = (covered_vids as f64 / distinct_playlist_vids.len() as f64) * 100.0;
        format!(
            "{covered_vids} / {} ({pct:.1}%)",
            distinct_playlist_vids.len()
        )
    };

    let _ = writeln!(out, "- **Playlist CSVs**: {}", catalog.playlists.len());
    let _ = writeln!(
        out,
        "- **Total Playlist Entries**: {total_playlist_entries}"
    );
    let _ = writeln!(
        out,
        "- **Distinct Playlist Video IDs**: {}",
        distinct_playlist_vids.len()
    );
    let _ = writeln!(
        out,
        "- **Companion Metadata Rows**: {}",
        catalog.takeout_metadata.len()
    );
    let _ = writeln!(out, "- **Offline Video ID Coverage**: {coverage_display}\n");

    // 6. Ignored / Boilerplate Files
    let _ = writeln!(out, "## Ignored / Boilerplate Files\n");
    let _ = writeln!(
        out,
        "- **Total Ignored Files**: {} ({})\n",
        catalog.ignored_summary.total_files,
        format_bytes(catalog.ignored_summary.total_bytes)
    );
    if !catalog.ignored_summary.by_extension.is_empty() {
        let _ = writeln!(out, "| Extension | Files | Total Size |");
        let _ = writeln!(out, "| --- | ---: | ---: |");
        for (ext, stats) in &catalog.ignored_summary.by_extension {
            let _ = writeln!(
                out,
                "| {} | {} | {} |",
                format_md_code_cell(ext),
                stats.file_count,
                format_bytes(stats.total_bytes)
            );
        }
        let _ = writeln!(out);
    }

    // 7. Errors & Warnings
    let _ = writeln!(out, "## Errors & Warnings\n");
    if catalog.errors.is_empty() {
        let _ = writeln!(out, "None.\n");
    } else {
        let _ = writeln!(out, "| Root ID | Kind | Path | Message |");
        let _ = writeln!(out, "| --- | --- | --- | --- |");
        for err in &catalog.errors {
            let _ = writeln!(
                out,
                "| {} | `{}` | {} | {} |",
                format_md_code_cell(err.root_id.as_str()),
                format_error_kind(err.kind),
                format_md_code_cell(err.rel_path.as_str()),
                escape_md_cell(&err.message)
            );
        }
        let _ = writeln!(out);
    }

    out
}

fn format_role(role: SourceRole) -> &'static str {
    match role {
        SourceRole::TakeoutExport => "takeout_export",
        SourceRole::ExistingLibrary => "existing_library",
        SourceRole::ExistingUnifiedTarget => "existing_unified_target",
    }
}

fn format_error_kind(kind: AnalysisErrorKind) -> &'static str {
    match kind {
        AnalysisErrorKind::Io => "io",
        AnalysisErrorKind::AudioProbe => "audio_probe",
        AnalysisErrorKind::CsvParse => "csv_parse",
        AnalysisErrorKind::SymlinkSkipped => "symlink_skipped",
    }
}

fn escape_md_cell(raw: &str) -> String {
    raw.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn format_md_code_cell(raw: &str) -> String {
    let escaped = escape_md_cell(raw);
    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for ch in escaped.chars() {
        if ch == '`' {
            current_run += 1;
            max_run = max_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    let fence = "`".repeat(max_run + 1);
    if escaped.starts_with('`') || escaped.ends_with('`') {
        format!("{fence} {escaped} {fence}")
    } else {
        format!("{fence}{escaped}{fence}")
    }
}

/// Formats a byte count into a human-readable IEC unit string.
pub fn format_bytes(bytes: u64) -> String {
    const KIB_U64: u64 = 1024;
    const MIB_U64: u64 = 1024 * 1024;
    const GIB_U64: u64 = 1024 * 1024 * 1024;

    if bytes < KIB_U64 {
        format!("{bytes} B")
    } else if bytes < MIB_U64 {
        format!("{:.2} KiB", bytes as f64 / KIB_U64 as f64)
    } else if bytes < GIB_U64 {
        format!("{:.2} MiB", bytes as f64 / MIB_U64 as f64)
    } else {
        format!("{:.2} GiB", bytes as f64 / GIB_U64 as f64)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::domain::analysis::{AnalysisError, AnalysisErrorKind, IgnoredExtensionSummary};
    use crate::domain::audio::{AudioFormat, AudioProperties, AudioTags, TrackNumber};
    use crate::domain::ids::{ContentHash, RelativePath, SourceRootId, VideoId};
    use crate::domain::playlist::{PlaylistEntry, PlaylistRecord, TakeoutMetadataEntry};
    use crate::domain::source::{AudioFileRecord, SourceRole, SourceRoot};
    use crate::domain::time::{Timestamp, TrackDuration};

    #[test]
    fn render_analysis_report_includes_all_required_summary_sections() {
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let mut catalog = AnalysisCatalog::new(ts);

        let r1 = SourceRootId::new("takeout-1").unwrap();
        let r2 = SourceRootId::new("existing-1").unwrap();
        catalog.roots.push(SourceRoot {
            id: r1.clone(),
            role: SourceRole::TakeoutExport,
            root_path: PathBuf::from("Takeout"),
        });
        catalog.roots.push(SourceRoot {
            id: r2.clone(),
            role: SourceRole::ExistingLibrary,
            root_path: PathBuf::from("OldLib"),
        });

        let dup_hash = ContentHash::from_blake3(blake3::hash(b"same-audio"));
        let unique_hash = ContentHash::from_blake3(blake3::hash(b"other-audio"));

        catalog.audio_files.push(AudioFileRecord {
            root_id: r1.clone(),
            rel_path: RelativePath::new("uploads/a.mp3").unwrap(),
            size_bytes: 2048,
            content_hash: dup_hash,
            properties: AudioProperties {
                format: AudioFormat::Mp3,
                bitrate_kbps: Some(320),
                sample_rate_hz: Some(44_100),
                bit_depth: None,
                duration: Some(TrackDuration::from_millis(120_000)),
            },
            tags: AudioTags {
                artist: Some("Pink Floyd".to_string()),
                album: Some("Wish You Were Here".to_string()),
                title: Some("Shine On".to_string()),
                track_number: Some(TrackNumber::new(1).unwrap()),
                ..AudioTags::default()
            },
            parent_folder_name: Some("uploads".to_string()),
            original_filename: "a.mp3".to_string(),
        });
        // Exact duplicate in existing library
        catalog.audio_files.push(AudioFileRecord {
            root_id: r2.clone(),
            rel_path: RelativePath::new("Wish You Were Here/01.mp3").unwrap(),
            size_bytes: 2048,
            content_hash: dup_hash,
            properties: AudioProperties {
                format: AudioFormat::Mp3,
                bitrate_kbps: Some(320),
                sample_rate_hz: Some(44_100),
                bit_depth: None,
                duration: Some(TrackDuration::from_millis(120_000)),
            },
            tags: AudioTags::default(),
            parent_folder_name: Some("Wish You Were Here".to_string()),
            original_filename: "01.mp3".to_string(),
        });
        catalog.audio_files.push(AudioFileRecord {
            root_id: r2.clone(),
            rel_path: RelativePath::new("Album/02.flac").unwrap(),
            size_bytes: 8192,
            content_hash: unique_hash,
            properties: AudioProperties {
                format: AudioFormat::Flac,
                bitrate_kbps: Some(900),
                sample_rate_hz: Some(44_100),
                bit_depth: Some(16),
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            tags: AudioTags {
                artist: Some("Band".to_string()),
                album: Some("Album".to_string()),
                title: Some("Track 2".to_string()),
                track_number: Some(TrackNumber::new(2).unwrap()),
                ..AudioTags::default()
            },
            parent_folder_name: Some("Album".to_string()),
            original_filename: "02.flac".to_string(),
        });

        catalog.playlists.push(PlaylistRecord {
            root_id: r1.clone(),
            rel_path: RelativePath::new("playlists/Mix.csv").unwrap(),
            playlist_name: "Mix".to_string(),
            entries: vec![
                PlaylistEntry {
                    video_id: VideoId::new("vid1").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vid2").unwrap(),
                    added_at: None,
                },
            ],
        });
        catalog.takeout_metadata.push(TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("music library songs.csv").unwrap(),
            video_id: Some(VideoId::new("vid1").unwrap()),
            title: Some("Shine On".to_string()),
            album: Some("Wish You Were Here".to_string()),
            artists: vec!["Pink Floyd".to_string()],
            duration: None,
        });

        catalog.ignored_summary.total_files = 1;
        catalog.ignored_summary.total_bytes = 512;
        catalog.ignored_summary.by_extension.insert(
            "html".to_string(),
            IgnoredExtensionSummary {
                file_count: 1,
                total_bytes: 512,
            },
        );
        catalog.errors.push(AnalysisError {
            root_id: r1,
            rel_path: RelativePath::new("uploads/corrupt.mp3").unwrap(),
            kind: AnalysisErrorKind::AudioProbe,
            message: "corrupt header".to_string(),
        });

        let report = render_analysis_report(&catalog);
        let expected_snippets = [
            "# Stage 1 Analysis Report",
            "## Source Roots",
            "takeout-1",
            "existing-1",
            "## Audio Formats",
            "flac",
            "mp3",
            "## Exact Duplicates",
            "## Tag Completeness",
            "## Playlists & Offline Video ID Coverage",
            "50.0%",
            "## Ignored / Boilerplate Files",
            "html",
            "## Errors & Warnings",
            "corrupt.mp3",
        ];

        let mut missing = Vec::new();
        for snippet in expected_snippets {
            if !report.contains(snippet) {
                missing.push(snippet);
            }
        }
        assert!(
            missing.is_empty(),
            "missing snippets {missing:?} in report:\n{report}"
        );
    }

    #[test]
    fn render_analysis_report_handles_empty_catalog_and_special_characters() {
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let empty = AnalysisCatalog::new(ts);
        let empty_md = render_analysis_report(&empty);
        assert!(empty_md.contains("0 / 0 (N/A)"));
        assert!(empty_md.contains("None."));

        let mut tricky = AnalysisCatalog::new(ts);
        let root_id = SourceRootId::new("root|1").unwrap();
        tricky.roots.push(SourceRoot {
            id: root_id.clone(),
            role: SourceRole::TakeoutExport,
            root_path: PathBuf::from("dir`with`ticks|pipe"),
        });
        tricky.errors.push(AnalysisError {
            root_id,
            rel_path: RelativePath::new("song`1|2.mp3").unwrap(),
            kind: AnalysisErrorKind::AudioProbe,
            message: "bad | header\nnext line".to_string(),
        });
        let tricky_md = render_analysis_report(&tricky);
        assert!(tricky_md.contains("`root\\|1`"));
        assert!(tricky_md.contains("``dir`with`ticks\\|pipe``"));
        assert!(tricky_md.contains("``song`1\\|2.mp3``"));
        assert!(tricky_md.contains("bad \\| header next line"));
    }

    #[test]
    fn format_bytes_formats_iec_boundaries_accurately() {
        let cases = [
            (0u64, "0 B"),
            (1023, "1023 B"),
            (1024, "1.00 KiB"),
            (1024 * 1024, "1.00 MiB"),
            (1024 * 1024 * 1024, "1.00 GiB"),
        ];
        let mut failures = Vec::new();
        for (input, expected) in cases {
            let actual = format_bytes(input);
            if actual != expected {
                failures.push(format!("{input}: got {actual:?}, expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }
}
