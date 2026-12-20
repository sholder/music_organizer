use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write as _};
use std::path::Path;
use std::time::Duration;

use crate::domain::analysis::{AnalysisCatalog, AnalysisErrorKind};
use crate::domain::audio::{AudioFormat, CoreTagField, QualityTier};
use crate::domain::execution::{
    ExecutionEvent, ExecutionItemKind, ExecutionOutcome, ExecutionSummary, ExecutionTimings,
};
use crate::domain::ids::{ContentHash, SourceRootId, VideoId};
use crate::domain::plan::{
    CollisionReason, CopyKind, InferenceSource, InferredField, InferredSuggestions, MigrationPlan,
};
use crate::domain::source::SourceRole;
use crate::domain::time::Timestamp;

/// Column alignment used by [`MdWriter::table`] to emit `---` or `---:` separators.
#[derive(Clone, Copy)]
enum Align {
    Left,
    Right,
}

/// Lightweight Markdown builder that keeps headings, key-value bullets, and
/// GFM tables consistent across the Stage 1–3 reports.
///
/// Block helpers ([`Self::heading`], [`Self::paragraph`], [`Self::table`],
/// [`Self::table_or_empty`]) emit a trailing blank line automatically, so
/// callers only need [`Self::blank_line`] after a run of [`Self::bullet`] lines.
///
/// Use [`Self::finish`] to output the completed string when the report is done.
struct MdWriter(String);

impl MdWriter {
    fn new() -> Self {
        Self(String::new())
    }

    fn finish(self) -> String {
        self.0
    }

    /// Writes an ATX heading (e.g., `heading(2, "Summary")` -> `## Summary\n\n`).
    fn heading(&mut self, level: usize, title: &str) {
        let hashes = "#".repeat(level);
        let _ = writeln!(self.0, "{hashes} {title}\n");
    }

    /// Writes a single `- **Label**: value` line without a trailing blank line.
    fn bullet(&mut self, label: &str, value: impl Display) {
        let _ = writeln!(self.0, "- **{label}**: {value}");
    }

    fn blank_line(&mut self) {
        self.0.push('\n');
    }

    /// Writes a paragraph of text followed by a blank line.
    fn paragraph(&mut self, text: &str) {
        let _ = writeln!(self.0, "{text}\n");
    }

    /// Writes a GFM table with header, alignment separator, rows, and a trailing blank line.
    ///
    /// Asserts in debug builds that every row matches `columns.len()`.
    fn table(&mut self, columns: &[(&str, Align)], rows: &[Vec<String>]) {
        self.0.push('|');
        for (header, _) in columns {
            let _ = write!(self.0, " {header} |");
        }
        self.0.push('\n');

        self.0.push('|');
        for (_, align) in columns {
            let sep = match align {
                Align::Left => "---",
                Align::Right => "---:",
            };
            let _ = write!(self.0, " {sep} |");
        }
        self.0.push('\n');

        for row in rows {
            debug_assert_eq!(
                row.len(),
                columns.len(),
                "markdown table row column count must match header"
            );
            self.0.push('|');
            for cell in row {
                let _ = write!(self.0, " {cell} |");
            }
            self.0.push('\n');
        }
        self.0.push('\n');
    }

    /// Writes [`Self::table`] when `rows` is non-empty, or `empty_msg` as a paragraph otherwise.
    fn table_or_empty(&mut self, columns: &[(&str, Align)], rows: &[Vec<String>], empty_msg: &str) {
        if rows.is_empty() {
            self.paragraph(empty_msg);
        } else {
            self.table(columns, rows);
        }
    }
}

/// Renders a deterministic, human-readable Markdown summary report for Stage 1
/// (`analysis_report.md`).
pub fn render_analysis_report(catalog: &AnalysisCatalog) -> String {
    let mut md = MdWriter::new();

    md.heading(1, "Stage 1 Analysis Report");
    md.bullet("Generated At", format!("`{}`", catalog.created_at));
    md.bullet("Schema Version", format!("`{}`", catalog.schema_version));
    md.bullet("Roots Scanned", format!("`{}`", catalog.roots.len()));
    md.bullet(
        "Audio Files",
        format!(
            "`{}` ({})",
            catalog.audio_files.len(),
            format_bytes(catalog.audio_files.iter().map(|f| f.size_bytes).sum())
        ),
    );
    md.bullet(
        "Album Art Files",
        format!(
            "`{}` ({})",
            catalog.album_art.len(),
            format_bytes(catalog.album_art.iter().map(|f| f.size_bytes).sum())
        ),
    );
    md.bullet("Playlists", format!("`{}`", catalog.playlists.len()));
    md.bullet("Errors & Warnings", format!("`{}`", catalog.errors.len()));
    md.blank_line();

    // 1. Source Roots
    md.heading(2, "Source Roots");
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
    let root_rows: Vec<Vec<String>> = catalog
        .roots
        .iter()
        .map(|root| {
            let (audio_count, audio_bytes) = audio_counts.get(&root.id).copied().unwrap_or((0, 0));
            let art_count = art_counts.get(&root.id).copied().unwrap_or(0);
            let pl_count = playlist_counts.get(&root.id).copied().unwrap_or(0);
            vec![
                format_md_code_cell(root.id.as_str()),
                format_role(root.role).to_string(),
                format_md_code_cell(&root.root_path.display().to_string()),
                audio_count.to_string(),
                art_count.to_string(),
                pl_count.to_string(),
                format_bytes(audio_bytes),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Root ID", Align::Left),
            ("Role", Align::Left),
            ("Path", Align::Left),
            ("Audio Files", Align::Right),
            ("Album Art", Align::Right),
            ("Playlists", Align::Right),
            ("Audio Size", Align::Right),
        ],
        &root_rows,
        "No source roots scanned.",
    );

    // 2. Audio Formats
    md.heading(2, "Audio Formats");
    let mut by_format: BTreeMap<AudioFormat, (u64, u64)> = BTreeMap::new();
    for file in &catalog.audio_files {
        let entry = by_format.entry(file.properties.format).or_default();
        entry.0 += 1;
        entry.1 += file.size_bytes;
    }
    let format_rows: Vec<Vec<String>> = by_format
        .into_iter()
        .map(|(format, (count, bytes))| {
            let tier = match format.quality_tier() {
                QualityTier::Lossless => "lossless",
                QualityTier::Lossy => "lossy",
            };
            vec![
                format!("`{format}`"),
                tier.to_string(),
                count.to_string(),
                format_bytes(bytes),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Format", Align::Left),
            ("Quality Tier", Align::Left),
            ("Files", Align::Right),
            ("Total Size", Align::Right),
        ],
        &format_rows,
        "No audio files discovered.",
    );

    // 3. Exact Duplicates
    md.heading(2, "Exact Duplicates");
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
    md.bullet("Total Audio Files", catalog.audio_files.len());
    md.bullet("Unique Content Hashes", unique_hashes);
    md.bullet("Duplicate Hash Groups", duplicate_groups);
    md.bullet("Redundant Duplicate Files", redundant_files);
    md.bullet("Reclaimable Duplicate Size", format_bytes(redundant_bytes));
    md.blank_line();

    // 4. Tag Completeness
    md.heading(2, "Tag Completeness");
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
    md.bullet("Complete Core Tags", complete_tags);
    md.bullet("Missing Artist", missing_artist);
    md.bullet("Missing Album", missing_album);
    md.bullet("Missing Title", missing_title);
    md.bullet("Missing Track Number", missing_track);
    md.bullet("Compilation-Flagged Tracks", compilations);
    md.blank_line();

    // 5. Playlists & Offline Video ID Coverage
    md.heading(2, "Playlists & Offline Video ID Coverage");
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

    md.bullet("Playlist CSVs", catalog.playlists.len());
    md.bullet("Total Playlist Entries", total_playlist_entries);
    md.bullet("Distinct Playlist Video IDs", distinct_playlist_vids.len());
    md.bullet("Companion Metadata Rows", catalog.takeout_metadata.len());
    md.bullet("Offline Video ID Coverage", coverage_display);
    md.blank_line();

    // 6. Ignored / Boilerplate Files
    md.heading(2, "Ignored / Boilerplate Files");
    md.bullet(
        "Total Ignored Files",
        format!(
            "{} ({})",
            catalog.ignored_summary.total_files,
            format_bytes(catalog.ignored_summary.total_bytes)
        ),
    );
    md.blank_line();
    if !catalog.ignored_summary.by_extension.is_empty() {
        let ignored_rows: Vec<Vec<String>> = catalog
            .ignored_summary
            .by_extension
            .iter()
            .map(|(ext, stats)| {
                vec![
                    format_md_code_cell(ext),
                    stats.file_count.to_string(),
                    format_bytes(stats.total_bytes),
                ]
            })
            .collect();
        md.table(
            &[
                ("Extension", Align::Left),
                ("Files", Align::Right),
                ("Total Size", Align::Right),
            ],
            &ignored_rows,
        );
    }

    // 7. Errors & Warnings
    md.heading(2, "Errors & Warnings");
    let error_rows: Vec<Vec<String>> = catalog
        .errors
        .iter()
        .map(|err| {
            vec![
                format_md_code_cell(err.root_id.as_str()),
                format!("`{}`", format_error_kind(err.kind)),
                format_md_code_cell(err.rel_path.as_str()),
                escape_md_cell(&err.message),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Root ID", Align::Left),
            ("Kind", Align::Left),
            ("Path", Align::Left),
            ("Message", Align::Left),
        ],
        &error_rows,
        "None.",
    );

    md.finish()
}

/// Renders a deterministic, human-readable Markdown summary and anomaly report
/// for Stage 2 (`plan_report.md`).
pub fn render_plan_report(plan: &MigrationPlan) -> String {
    let mut md = MdWriter::new();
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

    md.heading(1, "Stage 2 Migration Plan Report");
    md.bullet("Generated At", format!("`{}`", plan.created_at));
    md.bullet(
        "Analysis Catalog Timestamp",
        format!("`{}`", plan.analysis_created_at),
    );
    md.bullet(
        "Target Root",
        format_md_code_cell(&plan.target_root.display().to_string()),
    );
    md.bullet(
        "Files to Copy",
        format!(
            "`{}` (`{audio_ops}` audio, `{art_ops}` album art)",
            plan.summary.total_files_to_copy
        ),
    );
    if plan.summary.quality_upgrades_count > 0 {
        md.bullet(
            "Quality Upgrades (Archive-Backed Replacements)",
            format!("`{}`", plan.summary.quality_upgrades_count),
        );
    }
    md.bullet(
        "Required Target Space",
        format_bytes(plan.summary.total_bytes_to_copy),
    );
    md.bullet(
        "Exact Duplicate Files Skipped",
        format!("`{}`", plan.summary.exact_duplicate_files_skipped),
    );
    md.bullet(
        "Already Present in Target",
        format!("`{}`", plan.summary.already_in_target_count),
    );
    md.bullet(
        "Non-Identical Collisions",
        format!("`{}`", plan.summary.collision_count),
    );
    md.bullet(
        "Missing-Tag Audio Files",
        format!(
            "`{}` (`{}` routed to unsorted, `{}` placed via Takeout CSV)",
            plan.summary.missing_tag_count,
            plan.summary.unsorted_count,
            plan.summary.csv_assisted_count
        ),
    );
    md.bullet(
        "Playlists Planned",
        format!("`{}`", plan.summary.playlists_planned),
    );
    md.blank_line();

    // 1. Non-Identical Collisions
    md.heading(2, "Non-Identical Collisions");
    let collision_rows: Vec<Vec<String>> = plan
        .collisions
        .iter()
        .map(|col| {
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
            vec![
                format_md_code_cell(col.collision_id.as_str()),
                format!("`{reason}`"),
                format_md_code_cell(col.target_rel_path.as_str()),
                escape_md_cell(&winner_desc),
                escape_md_cell(&losers_desc),
                status.to_string(),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Collision ID", Align::Left),
            ("Reason", Align::Left),
            ("Target Path", Align::Left),
            ("Winner", Align::Left),
            ("Losers", Align::Left),
            ("Status", Align::Left),
        ],
        &collision_rows,
        "None.",
    );

    // 2. Split-Compilation Advisories
    md.heading(2, "Split-Compilation Advisories");
    let advisory_rows: Vec<Vec<String>> = plan
        .split_compilation_advisories
        .iter()
        .map(|adv| {
            vec![
                format_md_code_cell(&adv.source_album_folder),
                adv.track_count.to_string(),
                escape_md_cell(&adv.resolved_artists.join(", ")),
                "Consider `album_artist` or `is_compilation = true` override".to_string(),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Source Album Folder", Align::Left),
            ("Tracks", Align::Right),
            ("Resolved Artists", Align::Left),
            ("Recommendation", Align::Left),
        ],
        &advisory_rows,
        "None.",
    );

    // 3. Missing-Tag Files & Inferred Suggestions
    md.heading(2, "Missing-Tag Files & Inferred Suggestions");
    if plan.missing_tag_records.is_empty() {
        md.paragraph("None.");
    } else {
        let (unsorted_records, placed_records): (Vec<_>, Vec<_>) = plan
            .missing_tag_records
            .iter()
            .partition(|rec| rec.routed_to_unsorted);

        md.heading(3, "Routed to Unsorted (Missing Artist or Album)");
        render_missing_tag_table(&mut md, &unsorted_records);

        md.heading(3, "Placed Tracks with Incomplete Embedded Tags");
        render_missing_tag_table(&mut md, &placed_records);
    }

    // 4. Playlist Match Summary
    md.heading(2, "Playlists");
    if plan.playlists.is_empty() {
        md.paragraph("No playlists planned.");
    } else {
        let playlist_rows: Vec<Vec<String>> = plan
            .playlists
            .iter()
            .map(|pl| {
                vec![
                    escape_md_cell(&pl.playlist_name),
                    format_md_code_cell(pl.target_rel_path.as_str()),
                    pl.matched_entries.len().to_string(),
                    pl.unmatched_entries.len().to_string(),
                    pl.unresolved_video_ids.len().to_string(),
                    pl.ambiguous_entries.len().to_string(),
                ]
            })
            .collect();
        md.table(
            &[
                ("Playlist", Align::Left),
                ("Output Path", Align::Left),
                ("Matched", Align::Right),
                ("Unmatched", Align::Right),
                ("Unresolved IDs", Align::Right),
                ("Ambiguous", Align::Right),
            ],
            &playlist_rows,
        );

        // Actionable playlist anomaly details
        let ambiguous_rows: Vec<Vec<String>> = plan
            .playlists
            .iter()
            .flat_map(|pl| {
                pl.ambiguous_entries.iter().map(move |amb| {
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
                    vec![
                        escape_md_cell(&pl.playlist_name),
                        format_md_code_cell(amb.video_id.as_str()),
                        escape_md_cell(&track_label),
                        candidates,
                    ]
                })
            })
            .collect();
        if !ambiguous_rows.is_empty() {
            md.heading(3, "Ambiguous Playlist Matches");
            md.table(
                &[
                    ("Playlist", Align::Left),
                    ("Video ID", Align::Left),
                    ("Track", Align::Left),
                    ("Candidate Targets", Align::Left),
                ],
                &ambiguous_rows,
            );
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
            md.heading(3, "Unresolved Playlist Video IDs");
            md.bullet(
                "Distinct Unresolved Video IDs",
                format!(
                    "`{}` across `{affected_playlists}` playlist(s) (`{unresolved_entries_total}` total entries; likely streaming-only YouTube Music tracks without companion metadata).",
                    distinct_unresolved.len()
                ),
            );
            md.paragraph("- Full per-playlist Video ID lists are preserved in `plan.json`.");
        }

        let unmatched_rows: Vec<Vec<String>> = plan
            .playlists
            .iter()
            .flat_map(|pl| {
                pl.unmatched_entries.iter().map(move |entry| {
                    vec![
                        escape_md_cell(&pl.playlist_name),
                        format_md_code_cell(entry.video_id.as_str()),
                        escape_md_cell(entry.artists.first().map(String::as_str).unwrap_or("—")),
                        escape_md_cell(entry.title.as_deref().unwrap_or("—")),
                        escape_md_cell(entry.album.as_deref().unwrap_or("—")),
                    ]
                })
            })
            .collect();
        if !unmatched_rows.is_empty() {
            md.heading(3, "Unmatched Local Playlist Entries");
            md.table(
                &[
                    ("Playlist", Align::Left),
                    ("Video ID", Align::Left),
                    ("Artist", Align::Left),
                    ("Title", Align::Left),
                    ("Album", Align::Left),
                ],
                &unmatched_rows,
            );
        }
    }

    // 5. Exact Duplicates & Already-in-Target Summary
    md.heading(2, "Deduplication & Incremental Target Summary");
    md.bullet(
        "Exact Duplicate Groups Collapsed",
        plan.skipped_exact_duplicates.len(),
    );
    md.bullet(
        "Redundant Copies Skipped",
        plan.summary.exact_duplicate_files_skipped,
    );
    md.bullet(
        "Files Already Present in Target",
        plan.summary.already_in_target_count,
    );
    md.blank_line();

    md.finish()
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
    let mut md = MdWriter::new();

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

    md.heading(1, "Stage 3 Execution Report");
    md.bullet("Generated At", format!("`{generated_at}`"));
    md.bullet("Plan Timestamp", format!("`{plan_created_at}`"));
    md.bullet(
        "Target Root",
        format_md_code_cell(&target_root.display().to_string()),
    );
    md.bullet("Mode", format!("`{mode}`"));
    md.bullet(
        "Files Copied & Verified",
        format!(
            "`{}` (`{copied_audio}` audio, `{copied_art}` album art)",
            summary.copied_count
        ),
    );
    if summary.replaced_count > 0 {
        md.bullet(
            "Quality Upgrades Replaced (Old Archived)",
            format!("`{}`", summary.replaced_count),
        );
    }
    md.bullet(
        "Total Bytes Copied",
        format_bytes(summary.total_bytes_copied),
    );
    md.bullet(
        "Skipped (Already Verified)",
        format!("`{}`", summary.skipped_already_present_count),
    );
    md.bullet(
        "Playlists Written",
        format!("`{}`", summary.playlists_written_count),
    );
    md.bullet("Failed Operations", format!("`{}`", summary.failed_count));
    md.bullet("Total Elapsed", format_duration(timings.total));
    md.blank_line();

    // 1. Failed Operations
    md.heading(2, "Failed Operations");
    let failed_rows: Vec<Vec<String>> = events
        .iter()
        .filter(|e| e.outcome == ExecutionOutcome::Failed)
        .map(|ev| {
            let src = ev
                .source_path
                .as_ref()
                .map(|p| format_md_code_cell(&p.display().to_string()))
                .unwrap_or_else(|| "—".to_string());
            let err_msg = ev.error.as_deref().unwrap_or("unknown error");
            vec![
                format_md_code_cell(ev.target_rel_path.as_str()),
                format!("`{}`", format_execution_kind(ev.kind)),
                src,
                escape_md_cell(err_msg),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Target Path", Align::Left),
            ("Kind", Align::Left),
            ("Source Path", Align::Left),
            ("Error", Align::Left),
        ],
        &failed_rows,
        "None.",
    );

    // 2. Playlists Written
    md.heading(2, "Playlists");
    let playlist_rows: Vec<Vec<String>> = events
        .iter()
        .filter(|e| e.kind == ExecutionItemKind::Playlist)
        .map(|ev| {
            let bytes = ev
                .bytes_written
                .map(format_bytes)
                .unwrap_or_else(|| "—".to_string());
            vec![
                format_md_code_cell(ev.target_rel_path.as_str()),
                bytes,
                format!("`{}`", format_execution_outcome(ev.outcome)),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Playlist Path", Align::Left),
            ("Bytes Written", Align::Right),
            ("Outcome", Align::Left),
        ],
        &playlist_rows,
        "None.",
    );

    // 3. Verification Summary
    md.heading(2, "Integrity & Resume Summary");
    md.bullet("Verified New Copies", summary.copied_count);
    md.bullet(
        "Skipped Already-Verified Files",
        summary.skipped_already_present_count,
    );
    md.bullet("Playlists Generated", summary.playlists_written_count);
    md.bullet("Failures", summary.failed_count);
    md.blank_line();

    // 4. Phase Timings
    md.heading(2, "Stage Timings");
    let timing_rows = vec![
        vec![
            "Pre-Flight Verification".to_string(),
            format_duration(timings.preflight),
        ],
        vec![
            "File Copies & Verification".to_string(),
            format_duration(timings.copy_files),
        ],
        vec![
            "Playlist Generation".to_string(),
            format_duration(timings.write_playlists),
        ],
        vec![
            "**Total**".to_string(),
            format!("**{}**", format_duration(timings.total)),
        ],
    ];
    md.table(
        &[("Phase", Align::Left), ("Duration", Align::Right)],
        &timing_rows,
    );

    md.finish()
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

fn render_missing_tag_table(md: &mut MdWriter, records: &[&crate::domain::plan::MissingTagRecord]) {
    let rows: Vec<Vec<String>> = records
        .iter()
        .map(|rec| {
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
            vec![
                format_md_code_cell(&rec.source_path.display().to_string()),
                missing_str,
                escape_md_cell(&suggestion_str),
                format_md_code_cell(rec.planned_target_rel.as_str()),
                placement.to_string(),
            ]
        })
        .collect();
    md.table_or_empty(
        &[
            ("Source Path", Align::Left),
            ("Missing Fields", Align::Left),
            ("Inferred Suggestions", Align::Left),
            ("Planned Target", Align::Left),
            ("Placement", Align::Left),
        ],
        &rows,
        "None.",
    );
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

fn push_suggestion<T: Display>(
    parts: &mut Vec<String>,
    label: &str,
    field: Option<&InferredField<T>>,
) {
    if let Some(f) = field {
        parts.push(format!(
            "{label}={} ({})",
            f.value,
            format_inference_source(f.source)
        ));
    }
}

fn format_inferred_suggestions(sug: &InferredSuggestions) -> String {
    let mut parts = Vec::new();
    push_suggestion(&mut parts, "album_artist", sug.album_artist.as_ref());
    push_suggestion(&mut parts, "artist", sug.artist.as_ref());
    push_suggestion(&mut parts, "album", sug.album.as_ref());
    push_suggestion(&mut parts, "title", sug.title.as_ref());
    push_suggestion(&mut parts, "track", sug.track_number.as_ref());
    push_suggestion(&mut parts, "disc", sug.disc_number.as_ref());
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
