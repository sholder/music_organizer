use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use crate::domain::analysis::{AnalysisCatalog, AnalysisErrorKind};
use crate::domain::audio::{AudioFormat, CoreTagField, QualityTier};
use crate::domain::execution::{
    ExecutionEvent, ExecutionItemKind, ExecutionOutcome, ExecutionSummary, ExecutionTimings,
};
use crate::domain::ids::{ContentHash, SourceRootId, VideoId};
use crate::domain::plan::{
    CollisionReason, CopyKind, InferenceSource, InferredSuggestions, MigrationPlan,
};
use crate::domain::source::SourceRole;
use crate::domain::time::Timestamp;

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

/// Renders a deterministic, human-readable Markdown summary and anomaly report
/// for Stage 2 (`plan_report.md`).
pub fn render_plan_report(plan: &MigrationPlan) -> String {
    let mut out = String::new();
    let audio_ops = plan
        .copy_operations
        .iter()
        .filter(|op| op.kind == CopyKind::Audio)
        .count();
    let art_ops = plan
        .copy_operations
        .iter()
        .filter(|op| op.kind == CopyKind::AlbumArt)
        .count();

    let _ = writeln!(out, "# Stage 2 Migration Plan Report\n");
    let _ = writeln!(out, "- **Generated At**: `{}`", plan.created_at);
    let _ = writeln!(
        out,
        "- **Analysis Catalog Timestamp**: `{}`",
        plan.analysis_created_at
    );
    let _ = writeln!(
        out,
        "- **Target Root**: {}",
        format_md_code_cell(&plan.target_root.display().to_string())
    );
    let _ = writeln!(
        out,
        "- **Files to Copy**: `{}` (`{audio_ops}` audio, `{art_ops}` album art)",
        plan.summary.total_files_to_copy
    );
    if plan.summary.quality_upgrades_count > 0 {
        let _ = writeln!(
            out,
            "- **Quality Upgrades (Archive-Backed Replacements)**: `{}`",
            plan.summary.quality_upgrades_count
        );
    }
    let _ = writeln!(
        out,
        "- **Required Target Space**: {}",
        format_bytes(plan.summary.total_bytes_to_copy)
    );
    let _ = writeln!(
        out,
        "- **Exact Duplicate Files Skipped**: `{}`",
        plan.summary.exact_duplicate_files_skipped
    );
    let _ = writeln!(
        out,
        "- **Already Present in Target**: `{}`",
        plan.summary.already_in_target_count
    );
    let _ = writeln!(
        out,
        "- **Non-Identical Collisions**: `{}`",
        plan.summary.collision_count
    );
    let _ = writeln!(
        out,
        "- **Missing-Tag Audio Files**: `{}` (`{}` routed to unsorted, `{}` placed via Takeout CSV)",
        plan.summary.missing_tag_count,
        plan.summary.unsorted_count,
        plan.summary.csv_assisted_count
    );
    let _ = writeln!(
        out,
        "- **Playlists Planned**: `{}`\n",
        plan.summary.playlists_planned
    );

    // 1. Non-Identical Collisions
    let _ = writeln!(out, "## Non-Identical Collisions\n");
    if plan.collisions.is_empty() {
        let _ = writeln!(out, "None.\n");
    } else {
        let _ = writeln!(
            out,
            "| Collision ID | Reason | Target Path | Winner | Losers | Status |"
        );
        let _ = writeln!(out, "| --- | --- | --- | --- | --- | --- |");
        for col in &plan.collisions {
            let reason = match col.reason {
                CollisionReason::SamePath => "same_path",
                CollisionReason::CrossFormatTrack => "cross_format_track",
            };
            let winner_desc = format_collision_candidate(&col.winner);
            let losers_desc = col
                .losers
                .iter()
                .map(format_collision_candidate)
                .collect::<Vec<_>>()
                .join("; ");
            let status = if col.keep_both {
                "overridden (keep_both)"
            } else if col.overridden {
                "overridden (select_winner)"
            } else {
                "automatic"
            };
            let _ = writeln!(
                out,
                "| {} | `{}` | {} | {} | {} | {} |",
                format_md_code_cell(col.collision_id.as_str()),
                reason,
                format_md_code_cell(col.target_rel_path.as_str()),
                escape_md_cell(&winner_desc),
                escape_md_cell(&losers_desc),
                status
            );
        }
        let _ = writeln!(out);
    }

    // 2. Split-Compilation Advisories
    let _ = writeln!(out, "## Split-Compilation Advisories\n");
    if plan.split_compilation_advisories.is_empty() {
        let _ = writeln!(out, "None.\n");
    } else {
        let _ = writeln!(
            out,
            "| Source Album Folder | Tracks | Resolved Artists | Recommendation |"
        );
        let _ = writeln!(out, "| --- | ---: | --- | --- |");
        for adv in &plan.split_compilation_advisories {
            let _ = writeln!(
                out,
                "| {} | {} | {} | Consider `album_artist` or `is_compilation = true` override |",
                format_md_code_cell(&adv.source_album_folder),
                adv.track_count,
                escape_md_cell(&adv.resolved_artists.join(", "))
            );
        }
        let _ = writeln!(out);
    }

    // 3. Missing-Tag Files & Inferred Suggestions
    let _ = writeln!(out, "## Missing-Tag Files & Inferred Suggestions\n");
    if plan.missing_tag_records.is_empty() {
        let _ = writeln!(out, "None.\n");
    } else {
        let (unsorted_records, placed_records): (Vec<_>, Vec<_>) = plan
            .missing_tag_records
            .iter()
            .partition(|rec| rec.routed_to_unsorted);

        let _ = writeln!(out, "### Routed to Unsorted (Missing Artist or Album)\n");
        render_missing_tag_table(&mut out, &unsorted_records);

        let _ = writeln!(out, "### Placed Tracks with Incomplete Embedded Tags\n");
        render_missing_tag_table(&mut out, &placed_records);
    }

    // 4. Playlist Match Summary
    let _ = writeln!(out, "## Playlists\n");
    if plan.playlists.is_empty() {
        let _ = writeln!(out, "No playlists planned.\n");
    } else {
        let _ = writeln!(
            out,
            "| Playlist | Output Path | Matched | Unmatched | Unresolved IDs | Ambiguous |"
        );
        let _ = writeln!(out, "| --- | --- | ---: | ---: | ---: | ---: |");
        for pl in &plan.playlists {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} |",
                escape_md_cell(&pl.playlist_name),
                format_md_code_cell(pl.target_rel_path.as_str()),
                pl.matched_entries.len(),
                pl.unmatched_entries.len(),
                pl.unresolved_video_ids.len(),
                pl.ambiguous_entries.len()
            );
        }
        let _ = writeln!(out);

        // Actionable playlist anomaly details
        let has_ambiguous = plan
            .playlists
            .iter()
            .any(|p| !p.ambiguous_entries.is_empty());
        if has_ambiguous {
            let _ = writeln!(out, "### Ambiguous Playlist Matches\n");
            let _ = writeln!(out, "| Playlist | Video ID | Track | Candidate Targets |");
            let _ = writeln!(out, "| --- | --- | --- | --- |");
            for pl in &plan.playlists {
                for amb in &pl.ambiguous_entries {
                    let track_label = format!(
                        "{} - {}",
                        amb.artists.first().map(String::as_str).unwrap_or("?"),
                        amb.title.as_deref().unwrap_or("?")
                    );
                    let candidates = amb
                        .candidate_targets
                        .iter()
                        .map(|c| format_md_code_cell(c.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} |",
                        escape_md_cell(&pl.playlist_name),
                        format_md_code_cell(amb.video_id.as_str()),
                        escape_md_cell(&track_label),
                        candidates
                    );
                }
            }
            let _ = writeln!(out);
        }

        let mut distinct_unresolved: BTreeSet<&VideoId> = BTreeSet::new();
        let mut unresolved_entries_total: usize = 0;
        let mut affected_playlists: usize = 0;
        for pl in &plan.playlists {
            if !pl.unresolved_video_ids.is_empty() {
                affected_playlists += 1;
                unresolved_entries_total += pl.unresolved_video_ids.len();
                for vid in &pl.unresolved_video_ids {
                    distinct_unresolved.insert(vid);
                }
            }
        }
        if !distinct_unresolved.is_empty() {
            let _ = writeln!(out, "### Unresolved Playlist Video IDs\n");
            let _ = writeln!(
                out,
                "- **Distinct Unresolved Video IDs**: `{}` across `{affected_playlists}` playlist(s) (`{unresolved_entries_total}` total entries; likely streaming-only YouTube Music tracks without companion metadata).",
                distinct_unresolved.len()
            );
            let _ = writeln!(
                out,
                "- Full per-playlist Video ID lists are preserved in `plan.json`.\n"
            );
        }

        let has_unmatched = plan
            .playlists
            .iter()
            .any(|p| !p.unmatched_entries.is_empty());
        if has_unmatched {
            let _ = writeln!(out, "### Unmatched Local Playlist Entries\n");
            let _ = writeln!(out, "| Playlist | Video ID | Artist | Title | Album |");
            let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
            for pl in &plan.playlists {
                for entry in &pl.unmatched_entries {
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} | {} |",
                        escape_md_cell(&pl.playlist_name),
                        format_md_code_cell(entry.video_id.as_str()),
                        escape_md_cell(entry.artists.first().map(String::as_str).unwrap_or("—")),
                        escape_md_cell(entry.title.as_deref().unwrap_or("—")),
                        escape_md_cell(entry.album.as_deref().unwrap_or("—"))
                    );
                }
            }
            let _ = writeln!(out);
        }
    }

    // 5. Exact Duplicates & Already-in-Target Summary
    let _ = writeln!(out, "## Deduplication & Incremental Target Summary\n");
    let _ = writeln!(
        out,
        "- **Exact Duplicate Groups Collapsed**: {}",
        plan.skipped_exact_duplicates.len()
    );
    let _ = writeln!(
        out,
        "- **Redundant Copies Skipped**: {}",
        plan.summary.exact_duplicate_files_skipped
    );
    let _ = writeln!(
        out,
        "- **Files Already Present in Target**: {}\n",
        plan.summary.already_in_target_count
    );

    out
}

/// Renders a deterministic, human-readable Markdown summary report for Stage 3
/// (`execution_report.md`).
pub fn render_execution_report(
    generated_at: Timestamp,
    plan_created_at: Timestamp,
    target_root: &Path,
    summary: &ExecutionSummary,
    events: &[ExecutionEvent],
    timings: &ExecutionTimings,
) -> String {
    let mut out = String::new();

    let copied_audio = events
        .iter()
        .filter(|e| e.outcome == ExecutionOutcome::Copied && e.kind == ExecutionItemKind::Audio)
        .count();
    let copied_art = events
        .iter()
        .filter(|e| e.outcome == ExecutionOutcome::Copied && e.kind == ExecutionItemKind::AlbumArt)
        .count();
    let mode = if summary.dry_run {
        "dry-run"
    } else {
        "execute"
    };

    let _ = writeln!(out, "# Stage 3 Execution Report\n");
    let _ = writeln!(out, "- **Generated At**: `{generated_at}`");
    let _ = writeln!(out, "- **Plan Timestamp**: `{plan_created_at}`");
    let _ = writeln!(
        out,
        "- **Target Root**: {}",
        format_md_code_cell(&target_root.display().to_string())
    );
    let _ = writeln!(out, "- **Mode**: `{mode}`");
    let _ = writeln!(
        out,
        "- **Files Copied & Verified**: `{}` (`{copied_audio}` audio, `{copied_art}` album art)",
        summary.copied_count
    );
    if summary.replaced_count > 0 {
        let _ = writeln!(
            out,
            "- **Quality Upgrades Replaced (Old Archived)**: `{}`",
            summary.replaced_count
        );
    }
    let _ = writeln!(
        out,
        "- **Total Bytes Copied**: {}",
        format_bytes(summary.total_bytes_copied)
    );
    let _ = writeln!(
        out,
        "- **Skipped (Already Verified)**: `{}`",
        summary.skipped_already_present_count
    );
    let _ = writeln!(
        out,
        "- **Playlists Written**: `{}`",
        summary.playlists_written_count
    );
    let _ = writeln!(out, "- **Failed Operations**: `{}`", summary.failed_count);
    let _ = writeln!(
        out,
        "- **Total Elapsed**: {}\n",
        format_duration(timings.total)
    );

    // 1. Failed Operations
    let _ = writeln!(out, "## Failed Operations\n");
    let failed: Vec<&ExecutionEvent> = events
        .iter()
        .filter(|e| e.outcome == ExecutionOutcome::Failed)
        .collect();
    if failed.is_empty() {
        let _ = writeln!(out, "None.\n");
    } else {
        let _ = writeln!(out, "| Target Path | Kind | Source Path | Error |");
        let _ = writeln!(out, "| --- | --- | --- | --- |");
        for ev in failed {
            let src = ev
                .source_path
                .as_ref()
                .map(|p| format_md_code_cell(&p.display().to_string()))
                .unwrap_or_else(|| "—".to_string());
            let err_msg = ev.error.as_deref().unwrap_or("unknown error");
            let _ = writeln!(
                out,
                "| {} | `{}` | {} | {} |",
                format_md_code_cell(ev.target_rel_path.as_str()),
                format_execution_kind(ev.kind),
                src,
                escape_md_cell(err_msg)
            );
        }
        let _ = writeln!(out);
    }

    // 2. Playlists Written
    let _ = writeln!(out, "## Playlists\n");
    let playlist_events: Vec<&ExecutionEvent> = events
        .iter()
        .filter(|e| e.kind == ExecutionItemKind::Playlist)
        .collect();
    if playlist_events.is_empty() {
        let _ = writeln!(out, "None.\n");
    } else {
        let _ = writeln!(out, "| Playlist Path | Bytes Written | Outcome |");
        let _ = writeln!(out, "| --- | ---: | --- |");
        for ev in playlist_events {
            let bytes = ev
                .bytes_written
                .map(format_bytes)
                .unwrap_or_else(|| "—".to_string());
            let _ = writeln!(
                out,
                "| {} | {} | `{}` |",
                format_md_code_cell(ev.target_rel_path.as_str()),
                bytes,
                format_execution_outcome(ev.outcome)
            );
        }
        let _ = writeln!(out);
    }

    // 3. Verification Summary
    let _ = writeln!(out, "## Integrity & Resume Summary\n");
    let _ = writeln!(out, "- **Verified New Copies**: {}", summary.copied_count);
    let _ = writeln!(
        out,
        "- **Skipped Already-Verified Files**: {}",
        summary.skipped_already_present_count
    );
    let _ = writeln!(
        out,
        "- **Playlists Generated**: {}",
        summary.playlists_written_count
    );
    let _ = writeln!(out, "- **Failures**: {}\n", summary.failed_count);

    // 4. Phase Timings
    let _ = writeln!(out, "## Stage Timings\n");
    let _ = writeln!(out, "| Phase | Duration |");
    let _ = writeln!(out, "| --- | ---: |");
    let _ = writeln!(
        out,
        "| Pre-Flight Verification | {} |",
        format_duration(timings.preflight)
    );
    let _ = writeln!(
        out,
        "| File Copies & Verification | {} |",
        format_duration(timings.copy_files)
    );
    let _ = writeln!(
        out,
        "| Playlist Generation | {} |",
        format_duration(timings.write_playlists)
    );
    let _ = writeln!(
        out,
        "| **Total** | **{}** |\n",
        format_duration(timings.total)
    );

    out
}

fn format_execution_kind(kind: ExecutionItemKind) -> &'static str {
    match kind {
        ExecutionItemKind::Audio => "audio",
        ExecutionItemKind::AlbumArt => "album_art",
        ExecutionItemKind::Playlist => "playlist",
    }
}

fn format_execution_outcome(outcome: ExecutionOutcome) -> &'static str {
    match outcome {
        ExecutionOutcome::Copied => "copied",
        ExecutionOutcome::Replaced => "replaced",
        ExecutionOutcome::SkippedAlreadyPresent => "skipped_already_present",
        ExecutionOutcome::Written => "written",
        ExecutionOutcome::Failed => "failed",
    }
}

fn render_missing_tag_table(out: &mut String, records: &[&crate::domain::plan::MissingTagRecord]) {
    if records.is_empty() {
        let _ = writeln!(out, "None.\n");
        return;
    }

    let _ = writeln!(
        out,
        "| Source Path | Missing Fields | Inferred Suggestions | Planned Target | Placement |"
    );
    let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
    for rec in records {
        let missing_str = rec
            .missing_fields
            .iter()
            .map(|f| match f {
                CoreTagField::Artist => "artist",
                CoreTagField::Album => "album",
                CoreTagField::Title => "title",
                CoreTagField::TrackNumber => "track_number",
            })
            .collect::<Vec<_>>()
            .join(", ");
        let suggestion_str = format_inferred_suggestions(&rec.inferred_suggestions);
        let placement = if rec.routed_to_unsorted {
            "unsorted"
        } else if rec.override_applied && rec.csv_assisted {
            "overridden + csv"
        } else if rec.override_applied {
            "overridden"
        } else if rec.csv_assisted {
            "placed (csv)"
        } else {
            "placed"
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            format_md_code_cell(&rec.source_path.display().to_string()),
            missing_str,
            escape_md_cell(&suggestion_str),
            format_md_code_cell(rec.planned_target_rel.as_str()),
            placement
        );
    }
    let _ = writeln!(out);
}

fn format_collision_candidate(cand: &crate::domain::plan::CollisionCandidate) -> String {
    let mut specs = vec![cand.properties.format.to_string()];
    if let Some(kbps) = cand.properties.bitrate_kbps {
        specs.push(format!("{kbps} kbps"));
    }
    if let Some(hz) = cand.properties.sample_rate_hz {
        specs.push(format!("{hz} Hz"));
    }
    if let Some(depth) = cand.properties.bit_depth {
        specs.push(format!("{depth}-bit"));
    }
    format!(
        "{} ({}, {})",
        cand.source_path.display(),
        specs.join(", "),
        cand.content_hash.short_hex()
    )
}

fn format_inferred_suggestions(sug: &InferredSuggestions) -> String {
    let mut parts = Vec::new();
    if let Some(ref f) = sug.album_artist {
        parts.push(format!(
            "album_artist={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
    if let Some(ref f) = sug.artist {
        parts.push(format!(
            "artist={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
    if let Some(ref f) = sug.album {
        parts.push(format!(
            "album={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
    if let Some(ref f) = sug.title {
        parts.push(format!(
            "title={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
    if let Some(ref f) = sug.track_number {
        parts.push(format!(
            "track={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
    if let Some(ref f) = sug.disc_number {
        parts.push(format!(
            "disc={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join("; ")
    }
}

fn format_inference_source(source: InferenceSource) -> &'static str {
    match source {
        InferenceSource::CompanionCsv => "csv",
        InferenceSource::ParentFolder => "folder",
        InferenceSource::FilenamePattern => "filename",
    }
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

/// Formats a [`Duration`] into a concise human-readable string (`ms`, `s`, `m s`, or `h m s`).
///
/// Rounds using integer arithmetic before unit-threshold checks so boundary values
/// roll over cleanly (e.g., `59_995 ms` -> `1m 00.0s`, `3_599_950 ms` -> `1h 00m 00s`).
pub fn format_duration(duration: Duration) -> String {
    let total_ms = duration.as_millis();
    if total_ms < 1_000 {
        return format!("{total_ms} ms");
    }

    let nanos = duration.as_nanos();
    let centis = nanos.saturating_add(5_000_000) / 10_000_000;
    if centis < 6_000 {
        return format!("{}.{:02} s", centis / 100, centis % 100);
    }

    let tenths = nanos.saturating_add(50_000_000) / 100_000_000;
    if tenths < 36_000 {
        let mins = tenths / 600;
        let rem_tenths = tenths % 600;
        return format!("{mins}m {:02}.{}s", rem_tenths / 10, rem_tenths % 10);
    }

    let secs = nanos.saturating_add(500_000_000) / 1_000_000_000;
    let hours = secs / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_secs = secs % 60;
    format!("{hours}h {mins:02}m {rem_secs:02}s")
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

    #[test]
    fn render_plan_report_includes_required_sections_and_empty_states() {
        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let plan = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        let md = render_plan_report(&plan);

        let required = [
            "# Stage 2 Migration Plan Report",
            "## Non-Identical Collisions",
            "## Split-Compilation Advisories",
            "## Missing-Tag Files & Inferred Suggestions",
            "## Playlists",
            "## Deduplication & Incremental Target Summary",
        ];
        let mut missing = Vec::new();
        for heading in required {
            if !md.contains(heading) {
                missing.push(heading);
            }
        }
        assert!(missing.is_empty(), "missing {missing:?} in:\n{md}");
    }

    #[test]
    fn render_plan_report_renders_populated_anomalies_and_escapes_markdown_cells() {
        use crate::domain::ids::CollisionId;
        use crate::domain::plan::{
            AmbiguousPlaylistEntry, CollisionCandidate, CollisionRecord, InferredField,
            MissingTagRecord, PlannedPlaylist, SplitCompilationAdvisory, UnmatchedPlaylistEntry,
        };

        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let mut plan = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        let h1 = ContentHash::from_blake3(blake3::hash(b"winner"));
        let h2 = ContentHash::from_blake3(blake3::hash(b"loser"));

        plan.collisions.push(CollisionRecord {
            collision_id: CollisionId::from_hashes(&[h1, h2]).unwrap(),
            reason: CollisionReason::CrossFormatTrack,
            target_rel_path: RelativePath::new("Band/Album/01 - Song`1.flac").unwrap(),
            winner: CollisionCandidate {
                root_id: SourceRootId::new("takeout-1").unwrap(),
                role: SourceRole::TakeoutExport,
                source_path: PathBuf::from("/src/a|b.flac"),
                content_hash: h1,
                properties: AudioProperties {
                    format: AudioFormat::Flac,
                    bitrate_kbps: Some(900),
                    sample_rate_hz: Some(48_000),
                    bit_depth: Some(24),
                    duration: None,
                },
                tags: AudioTags::default(),
                original_target_rel: RelativePath::new("Band/Album/01 - Song`1.flac").unwrap(),
            },
            losers: vec![CollisionCandidate {
                root_id: SourceRootId::new("existing-1").unwrap(),
                role: SourceRole::ExistingLibrary,
                source_path: PathBuf::from("/src/c.mp3"),
                content_hash: h2,
                properties: AudioProperties {
                    format: AudioFormat::Mp3,
                    bitrate_kbps: Some(320),
                    sample_rate_hz: Some(44_100),
                    bit_depth: None,
                    duration: None,
                },
                tags: AudioTags::default(),
                original_target_rel: RelativePath::new("Band/Album/01 - Song`1.mp3").unwrap(),
            }],
            overridden: false,
            keep_both: false,
        });
        plan.split_compilation_advisories
            .push(SplitCompilationAdvisory {
                source_album_folder: "OST|Vol 1".to_string(),
                resolved_artists: vec!["Artist A".into(), "Artist B".into()],
                track_count: 2,
            });
        plan.missing_tag_records.push(MissingTagRecord {
            source_path: PathBuf::from("/src/untagged`track.mp3"),
            content_hash: h2,
            missing_fields: vec![CoreTagField::Artist, CoreTagField::Album],
            existing_tags: AudioTags::default(),
            inferred_suggestions: InferredSuggestions {
                artist: Some(InferredField {
                    value: "Inferred|Band".into(),
                    source: InferenceSource::CompanionCsv,
                }),
                ..InferredSuggestions::default()
            },
            planned_target_rel: RelativePath::new("_Unsorted/untagged`track.mp3").unwrap(),
            routed_to_unsorted: true,
            override_applied: false,
            csv_assisted: false,
        });
        plan.missing_tag_records.push(MissingTagRecord {
            source_path: PathBuf::from("/src/csv_placed.mp3"),
            content_hash: h1,
            missing_fields: vec![CoreTagField::Artist, CoreTagField::Album],
            existing_tags: AudioTags::default(),
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("Band/Album/CSV Placed.mp3").unwrap(),
            routed_to_unsorted: false,
            override_applied: false,
            csv_assisted: true,
        });
        plan.missing_tag_records.push(MissingTagRecord {
            source_path: PathBuf::from("/src/hybrid.mp3"),
            content_hash: h1,
            missing_fields: vec![CoreTagField::Artist, CoreTagField::Album],
            existing_tags: AudioTags::default(),
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("Band/Manual/Hybrid.mp3").unwrap(),
            routed_to_unsorted: false,
            override_applied: true,
            csv_assisted: true,
        });
        plan.summary.csv_assisted_count = 2;
        plan.playlists.push(PlannedPlaylist {
            playlist_name: "Mix|1".to_string(),
            target_rel_path: RelativePath::new("Playlists/Mix_1.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: vec![UnmatchedPlaylistEntry {
                video_id: VideoId::new("vidStream").unwrap(),
                title: Some("Cloud Song".into()),
                album: Some("Cloud Album".into()),
                artists: vec!["Cloud Artist".into()],
            }],
            unresolved_video_ids: vec![VideoId::new("vidUnres").unwrap()],
            ambiguous_entries: vec![AmbiguousPlaylistEntry {
                video_id: VideoId::new("vidAmb").unwrap(),
                title: Some("Dup".into()),
                album: None,
                artists: vec!["Band".into()],
                candidate_targets: vec![
                    RelativePath::new("Band/A/01 - Dup.mp3").unwrap(),
                    RelativePath::new("Band/B/01 - Dup.mp3").unwrap(),
                ],
            }],
        });

        let md = render_plan_report(&plan);
        let expected = [
            "48000 Hz",
            "24-bit",
            &h1.short_hex(),
            "``Band/Album/01 - Song`1.flac``",
            "/src/a\\|b.flac",
            "`OST\\|Vol 1`",
            "Inferred\\|Band (csv)",
            "`2` placed via Takeout CSV",
            "| placed (csv) |",
            "| overridden + csv |",
            "### Ambiguous Playlist Matches",
            "`vidAmb`",
            "`Band/A/01 - Dup.mp3`",
            "### Unresolved Playlist Video IDs",
            "- **Distinct Unresolved Video IDs**: `1` across `1` playlist(s) (`1` total entries",
            "plan.json",
            "### Unmatched Local Playlist Entries",
            "`vidStream`",
        ];
        let mut missing = Vec::new();
        for snippet in expected {
            if !md.contains(snippet) {
                missing.push(snippet);
            }
        }
        assert!(missing.is_empty(), "missing {missing:?} in:\n{md}");
        assert!(
            !md.contains("vidUnres"),
            "unresolved raw Video ID must not be dumped into plan_report.md:\n{md}"
        );
    }

    #[test]
    fn render_plan_report_separates_unsorted_and_placed_missing_tag_tracks() {
        use crate::domain::plan::MissingTagRecord;

        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let h_unsorted = ContentHash::from_blake3(blake3::hash(b"unsorted-track"));
        let h_placed = ContentHash::from_blake3(blake3::hash(b"placed-no-tracknum"));

        let unsorted_rec = MissingTagRecord {
            source_path: PathBuf::from("/src/no_artist.mp3"),
            content_hash: h_unsorted,
            missing_fields: vec![CoreTagField::Artist, CoreTagField::Album],
            existing_tags: AudioTags::default(),
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("_Unsorted/no_artist.mp3").unwrap(),
            routed_to_unsorted: true,
            override_applied: false,
            csv_assisted: false,
        };
        let placed_rec = MissingTagRecord {
            source_path: PathBuf::from("/src/03 Dr Steinman.mp3"),
            content_hash: h_placed,
            missing_fields: vec![CoreTagField::TrackNumber],
            existing_tags: AudioTags {
                artist: Some("Garry Schyman".into()),
                album: Some("Bioshock Score".into()),
                title: Some("Dr Steinman".into()),
                ..AudioTags::default()
            },
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("Garry Schyman/Bioshock Score/Dr Steinman.mp3")
                .unwrap(),
            routed_to_unsorted: false,
            override_applied: false,
            csv_assisted: false,
        };

        // 1. Both buckets populated: Unsorted subsection appears before Placed subsection
        let mut plan_both = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_both.missing_tag_records = vec![placed_rec.clone(), unsorted_rec.clone()];
        let md_both = render_plan_report(&plan_both);

        let unsorted_hdr = "### Routed to Unsorted (Missing Artist or Album)";
        let placed_hdr = "### Placed Tracks with Incomplete Embedded Tags";
        let unsorted_pos = md_both
            .find(unsorted_hdr)
            .expect("unsorted subsection heading");
        let placed_pos = md_both.find(placed_hdr).expect("placed subsection heading");
        assert!(unsorted_pos < placed_pos);

        let unsorted_section = &md_both[unsorted_pos..placed_pos];
        let playlists_pos = md_both.find("## Playlists").expect("playlists heading");
        let placed_section = &md_both[placed_pos..playlists_pos];
        assert!(unsorted_section.contains("/src/no_artist.mp3"));
        assert!(!unsorted_section.contains("/src/03 Dr Steinman.mp3"));
        assert!(placed_section.contains("/src/03 Dr Steinman.mp3"));
        assert!(!placed_section.contains("/src/no_artist.mp3"));

        // 2. Only placed incomplete tracks (0 unsorted): Unsorted subsection renders None.
        let mut plan_only_placed = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_only_placed.missing_tag_records = vec![placed_rec];
        let md_only_placed = render_plan_report(&plan_only_placed);
        let u_pos = md_only_placed.find(unsorted_hdr).expect("unsorted heading");
        let p_pos = md_only_placed.find(placed_hdr).expect("placed heading");
        let pl_pos = md_only_placed
            .find("## Playlists")
            .expect("playlists heading");
        assert!(md_only_placed[u_pos..p_pos].contains("None."));
        assert!(md_only_placed[p_pos..pl_pos].contains("/src/03 Dr Steinman.mp3"));

        // 3. Only unsorted tracks (0 placed): Placed subsection renders None.
        let mut plan_only_unsorted = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_only_unsorted.missing_tag_records = vec![unsorted_rec];
        let md_only_unsorted = render_plan_report(&plan_only_unsorted);
        let u_pos2 = md_only_unsorted
            .find(unsorted_hdr)
            .expect("unsorted heading");
        let p_pos2 = md_only_unsorted.find(placed_hdr).expect("placed heading");
        assert!(md_only_unsorted[u_pos2..p_pos2].contains("/src/no_artist.mp3"));
        let playlists_pos = md_only_unsorted
            .find("## Playlists")
            .expect("playlists heading");
        assert!(md_only_unsorted[p_pos2..playlists_pos].contains("None."));
    }

    #[test]
    fn render_plan_report_summarizes_unresolved_video_ids_without_listing_raw_ids() {
        use crate::domain::plan::{AmbiguousPlaylistEntry, PlannedPlaylist};

        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let mut plan = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan.playlists = vec![
            PlannedPlaylist {
                playlist_name: "Roadtrip".into(),
                target_rel_path: RelativePath::new("Playlists/Roadtrip.m3u8").unwrap(),
                matched_entries: Vec::new(),
                unmatched_entries: Vec::new(),
                unresolved_video_ids: vec![
                    VideoId::new("vidShared01").unwrap(),
                    VideoId::new("vidOnlyA002").unwrap(),
                ],
                ambiguous_entries: vec![AmbiguousPlaylistEntry {
                    video_id: VideoId::new("vidAmb00001").unwrap(),
                    title: Some("C'mon Kid".into()),
                    album: None,
                    artists: vec!["Dave Hause".into()],
                    candidate_targets: vec![
                        RelativePath::new("Dave Hause/A/01 - C'mon Kid.mp3").unwrap(),
                        RelativePath::new("Various Artists/B/01 - C'mon Kid.mp3").unwrap(),
                    ],
                }],
            },
            PlannedPlaylist {
                playlist_name: "Workout".into(),
                target_rel_path: RelativePath::new("Playlists/Workout.m3u8").unwrap(),
                matched_entries: Vec::new(),
                unmatched_entries: Vec::new(),
                unresolved_video_ids: vec![
                    VideoId::new("vidShared01").unwrap(),
                    VideoId::new("vidOnlyB003").unwrap(),
                ],
                ambiguous_entries: Vec::new(),
            },
            PlannedPlaylist {
                playlist_name: "Clean Local".into(),
                target_rel_path: RelativePath::new("Playlists/Clean Local.m3u8").unwrap(),
                matched_entries: Vec::new(),
                unmatched_entries: Vec::new(),
                unresolved_video_ids: Vec::new(),
                ambiguous_entries: Vec::new(),
            },
        ];

        let md = render_plan_report(&plan);

        // Per-playlist table preserves exact unresolved counts (including unaffected playlist)
        assert!(md.contains("| Roadtrip | `Playlists/Roadtrip.m3u8` | 0 | 0 | 2 | 1 |"));
        assert!(md.contains("| Workout | `Playlists/Workout.m3u8` | 0 | 0 | 2 | 0 |"));
        assert!(md.contains("| Clean Local | `Playlists/Clean Local.m3u8` | 0 | 0 | 0 | 0 |"));

        // Actionable Ambiguous table still lists vidAmb00001
        assert!(md.contains("### Ambiguous Playlist Matches"));
        assert!(md.contains("`vidAmb00001`"));

        // Unresolved section summarizes counts (3 distinct across 2 affected playlists, not 3,
        // 4 total entries) and does NOT list raw unresolved Video IDs
        let unres_pos = md
            .find("### Unresolved Playlist Video IDs")
            .expect("unresolved subsection");
        let dedup_pos = md
            .find("## Deduplication & Incremental Target Summary")
            .expect("dedup section");
        let unres_section = &md[unres_pos..dedup_pos];
        assert!(
            unres_section.contains(
                "- **Distinct Unresolved Video IDs**: `3` across `2` playlist(s) (`4` total entries"
            ),
            "unexpected unresolved summary:\n{unres_section}"
        );
        assert!(unres_section.contains("plan.json"));
        for raw_vid in ["vidShared01", "vidOnlyA002", "vidOnlyB003"] {
            assert!(
                !md.contains(raw_vid),
                "raw unresolved Video ID {raw_vid} must not appear in plan_report.md"
            );
        }

        // Non-empty playlists with zero unresolved IDs omit the Unresolved subsection entirely
        let mut plan_no_unres = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_no_unres.playlists = vec![PlannedPlaylist {
            playlist_name: "Clean Local".into(),
            target_rel_path: RelativePath::new("Playlists/Clean Local.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        }];
        let md_no_unres = render_plan_report(&plan_no_unres);
        assert!(md_no_unres.contains("| Clean Local | `Playlists/Clean Local.m3u8` |"));
        assert!(!md_no_unres.contains("### Unresolved Playlist Video IDs"));
    }

    #[test]
    fn render_execution_report_renders_summary_playlists_and_escaped_failures() {
        let ts = Timestamp::parse_rfc3339("2026-06-03T12:00:00Z").unwrap();
        let events = vec![
            ExecutionEvent {
                timestamp: ts,
                kind: ExecutionItemKind::Audio,
                target_rel_path: RelativePath::new("Band/Album/01 - Song.mp3").unwrap(),
                source_path: Some(PathBuf::from("/src/song.mp3")),
                content_hash: Some(ContentHash::from_blake3(blake3::hash(b"song"))),
                bytes_written: Some(2048),
                outcome: ExecutionOutcome::Copied,
                error: None,
            },
            ExecutionEvent {
                timestamp: ts,
                kind: ExecutionItemKind::AlbumArt,
                target_rel_path: RelativePath::new("Band/Album/cover.jpg").unwrap(),
                source_path: Some(PathBuf::from("/src/cover.jpg")),
                content_hash: Some(ContentHash::from_blake3(blake3::hash(b"art"))),
                bytes_written: None,
                outcome: ExecutionOutcome::SkippedAlreadyPresent,
                error: None,
            },
            ExecutionEvent {
                timestamp: ts,
                kind: ExecutionItemKind::Playlist,
                target_rel_path: RelativePath::new("Playlists/Mix.m3u8").unwrap(),
                source_path: None,
                content_hash: None,
                bytes_written: Some(128),
                outcome: ExecutionOutcome::Written,
                error: None,
            },
            ExecutionEvent {
                timestamp: ts,
                kind: ExecutionItemKind::Audio,
                target_rel_path: RelativePath::new("Band/Album/02 - Bad`Track.mp3").unwrap(),
                source_path: Some(PathBuf::from("/src/a|b.mp3")),
                content_hash: None,
                bytes_written: None,
                outcome: ExecutionOutcome::Failed,
                error: Some("disk|io\nfailure".into()),
            },
        ];
        let mut summary = ExecutionSummary::default();
        for ev in &events {
            summary.record_event(ev);
        }

        let timings = ExecutionTimings {
            preflight: Duration::from_millis(450),
            copy_files: Duration::from_millis(3_250),
            write_playlists: Duration::from_millis(12),
            total: Duration::from_millis(3_712),
        };
        let md = render_execution_report(
            ts,
            ts,
            Path::new("/dst/unified"),
            &summary,
            &events,
            &timings,
        );
        let expected = [
            "# Stage 3 Execution Report",
            "- **Files Copied & Verified**: `1` (`1` audio, `0` album art)",
            "- **Total Bytes Copied**: 2.00 KiB",
            "- **Skipped (Already Verified)**: `1`",
            "- **Playlists Written**: `1`",
            "- **Failed Operations**: `1`",
            "- **Total Elapsed**: 3.71 s",
            "## Failed Operations",
            "``Band/Album/02 - Bad`Track.mp3``",
            "`/src/a\\|b.mp3`",
            "disk\\|io failure",
            "## Playlists",
            "`Playlists/Mix.m3u8`",
            "## Integrity & Resume Summary",
            "## Stage Timings",
            "| Pre-Flight Verification | 450 ms |",
            "| File Copies & Verification | 3.25 s |",
            "| Playlist Generation | 12 ms |",
            "| **Total** | **3.71 s** |",
        ];
        let mut missing = Vec::new();
        for snippet in expected {
            if !md.contains(snippet) {
                missing.push(snippet);
            }
        }
        assert!(missing.is_empty(), "missing {missing:?} in:\n{md}");
    }

    #[test]
    fn format_duration_formats_milliseconds_seconds_minutes_and_hours() {
        let cases = [
            (Duration::from_millis(0), "0 ms"),
            (Duration::from_millis(42), "42 ms"),
            (Duration::from_millis(999), "999 ms"),
            (Duration::from_millis(1_000), "1.00 s"),
            (Duration::from_millis(12_345), "12.35 s"),
            (Duration::from_millis(59_994), "59.99 s"),
            (Duration::from_millis(59_995), "1m 00.0s"),
            (Duration::from_millis(59_999), "1m 00.0s"),
            (Duration::from_millis(65_200), "1m 05.2s"),
            (Duration::from_millis(119_949), "1m 59.9s"),
            (Duration::from_millis(119_950), "2m 00.0s"),
            (Duration::from_millis(3_599_949), "59m 59.9s"),
            (Duration::from_millis(3_599_950), "1h 00m 00s"),
            (Duration::from_secs(3_723), "1h 02m 03s"),
            (Duration::from_millis(3_723_600), "1h 02m 04s"),
        ];
        let mut failures = Vec::new();
        for (input, expected) in cases {
            let actual = format_duration(input);
            if actual != expected {
                failures.push(format!("{input:?}: got {actual:?}, expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }
}
