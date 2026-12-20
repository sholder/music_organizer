mod collisions;
mod dedup;
mod starter_overrides;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::cli::{EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, PlanArgs};
use crate::domain::DomainError;
use crate::domain::analysis::AnalysisCatalog;
use crate::domain::ids::{CollisionId, ContentHash, RelativePath, SourceRootId, VideoId};
use crate::domain::overrides::{CollisionOverride, MetadataOverride, OverridesConfig};
use crate::domain::plan::{
    CopyKind, CopyOperation, MigrationPlan, MissingTagRecord, PlanSummary, ReplaceOperation,
    SkippedDuplicate,
};
use crate::domain::source::{SourceRole, SourceRoot};
use crate::domain::time::Timestamp;
use crate::inference;
use crate::io::IoError;
use crate::io::artifact_writer::{self, ArtifactWriter};
use crate::matching::{self, PlannedTrack};
use crate::report;
use crate::sanitize::{CaseFoldedPath, sanitize_segment};

use self::collisions::{CollisionResolutionResult, allocate_unique_file_path, resolve_collisions};
use self::dedup::{
    DeduplicatedAudio, deduplicate_and_route, detect_split_compilations,
    is_unsorted_or_playlists_dir, non_empty, resolve_casing_and_format_targets,
};

pub use self::starter_overrides::render_starter_overrides;

/// Errors returned by Stage 2 (`plan`) execution.
#[derive(Debug, Error)]
pub enum PlanError {
    #[error("failed to read input file '{path}': {source}")]
    ReadInput {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("catalog references unknown source root ID '{root_id}'")]
    UnknownSourceRoot { root_id: SourceRootId },

    #[error("invalid unsorted directory name '{value}': {reason}")]
    InvalidUnsortedDir { value: String, reason: String },

    #[error(
        "collision override '{collision_id}' specifies winner_hash '{winner_hash}' which is not a candidate in that collision"
    )]
    InvalidCollisionOverrideWinner {
        collision_id: CollisionId,
        winner_hash: ContentHash,
    },

    #[error(
        "playlist override for video_id '{video_id}' targets '{target_rel_path}', which is not a planned or existing target track"
    )]
    InvalidPlaylistOverrideTarget {
        video_id: VideoId,
        target_rel_path: RelativePath,
    },

    #[error("target root '{target_root}' overlaps read-only source root '{source_root}'")]
    TargetInsideSourceRoot {
        target_root: PathBuf,
        source_root: PathBuf,
    },

    #[error(
        "target root '{requested_target}' does not match cataloged existing target library '{catalog_target}'"
    )]
    TargetRootMismatch {
        catalog_target: PathBuf,
        requested_target: PathBuf,
    },

    #[error(transparent)]
    Domain(#[from] DomainError),

    #[error(transparent)]
    ArtifactWrite(#[from] IoError),
}

impl PlanError {
    /// Maps this error to the CLI exit code defined in `docs/design_doc.md` §3.3.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::ReadInput { .. }
            | Self::UnknownSourceRoot { .. }
            | Self::InvalidUnsortedDir { .. }
            | Self::InvalidCollisionOverrideWinner { .. }
            | Self::InvalidPlaylistOverrideTarget { .. }
            | Self::TargetInsideSourceRoot { .. }
            | Self::TargetRootMismatch { .. }
            | Self::Domain(_) => EXIT_USAGE_OR_INPUT_ERROR,
            Self::ArtifactWrite(
                IoError::InvalidArtifactExtension { .. }
                | IoError::ArtifactInsideSourceRoot { .. }
                | IoError::OverridesAlreadyExists { .. }
                | IoError::Domain(_),
            ) => EXIT_USAGE_OR_INPUT_ERROR,
            Self::ArtifactWrite(IoError::Fs { .. }) => EXIT_RUNTIME_ERROR,
        }
    }
}

/// Configuration options for [`build_migration_plan`].
#[derive(Debug, Clone)]
pub struct PlanOptions {
    pub target_root: PathBuf,
    pub unsorted_dir: String,
    pub use_takeout_csv: bool,
    pub allow_quality_upgrades: bool,
    pub created_at: Timestamp,
}

/// Pure deterministic Stage 2 planner computing a [`MigrationPlan`] from an
/// [`AnalysisCatalog`] and optional [`OverridesConfig`].
pub fn build_migration_plan(
    catalog: &AnalysisCatalog,
    overrides: &OverridesConfig,
    options: PlanOptions,
) -> Result<MigrationPlan, PlanError> {
    let PlanOptions {
        target_root,
        unsorted_dir,
        use_takeout_csv,
        allow_quality_upgrades,
        created_at,
    } = options;
    overrides.validate()?;
    let sanitized_unsorted_dir = validate_unsorted_dir(&unsorted_dir)?;
    let unsorted_dir_folded = CaseFoldedPath::from_str_segment(&sanitized_unsorted_dir);
    let playlists_dir_folded = CaseFoldedPath::from_str_segment("Playlists");

    let roots_by_id: BTreeMap<&SourceRootId, &SourceRoot> =
        catalog.roots.iter().map(|r| (&r.id, r)).collect();
    let excluded_hashes: BTreeSet<ContentHash> = overrides
        .exclusions
        .content_hashes
        .iter()
        .copied()
        .collect();
    let metadata_overrides: BTreeMap<ContentHash, &MetadataOverride> = overrides
        .metadata_overrides
        .iter()
        .map(|o| (o.content_hash, o))
        .collect();
    let collision_overrides: BTreeMap<&CollisionId, &CollisionOverride> = overrides
        .collision_overrides
        .iter()
        .map(|o| (&o.collision_id, o))
        .collect();

    // 1. Deduplicate by content hash, resolve effective tags, and route directories.
    let mut batch = deduplicate_and_route(
        catalog,
        &roots_by_id,
        &excluded_hashes,
        &metadata_overrides,
        &sanitized_unsorted_dir,
        &unsorted_dir_folded,
        use_takeout_csv,
    )?;

    // 2–3. Resolve canonical directory casing & format target filenames.
    resolve_casing_and_format_targets(
        &mut batch.items,
        &batch.casing_index,
        &unsorted_dir_folded,
        &playlists_dir_folded,
    );

    // 4. Split-compilation advisories for ExistingLibrary `<Album>/` folders.
    let existing_lib_count = catalog
        .roots
        .iter()
        .filter(|r| r.role == SourceRole::ExistingLibrary)
        .count();
    let split_compilation_advisories =
        detect_split_compilations(&batch.items, existing_lib_count > 1);

    // 5–6. Group and resolve collisions with two-pass path reservation.
    let mut collision_result = resolve_collisions(
        &batch.items,
        &collision_overrides,
        &unsorted_dir_folded,
        &playlists_dir_folded,
        allow_quality_upgrades,
    )?;

    // 7. Build audio copy/replace ops, missing-tag records, skipped duplicates, and planned tracks.
    let mut assembled = assemble_operations_and_tracks(
        &batch.items,
        &batch.existing_lib_folders_by_hash,
        &mut collision_result,
        &unsorted_dir_folded,
        &playlists_dir_folded,
    );

    // 8. Album art mapping & deduplication (strictly scoped to ExistingLibrary album folders).
    map_album_art(
        catalog,
        &roots_by_id,
        &assembled.album_folder_destinations,
        &mut collision_result.reserved_paths,
        &mut assembled.copy_operations,
    )?;

    // 9. Offline playlist resolution (validates all playlist_overrides targets).
    assembled
        .planned_tracks
        .sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    let playlists = matching::plan_playlists(
        &catalog.playlists,
        &catalog.takeout_metadata,
        &assembled.planned_tracks,
        &overrides.playlist_overrides,
        &overrides.exclusions.playlist_names,
    )
    .map_err(|err| PlanError::InvalidPlaylistOverrideTarget {
        video_id: err.video_id,
        target_rel_path: err.target_rel_path,
    })?;

    // 10. Sort all collections deterministically and compute summary.
    let mut plan = MigrationPlan::new(created_at, catalog.created_at, target_root);
    plan.source_roots = catalog.roots.clone();
    plan.copy_operations = assembled.copy_operations;
    plan.replace_operations = assembled.replace_operations;
    plan.skipped_exact_duplicates = assembled.skipped_exact_duplicates;
    plan.already_in_target = batch.already_in_target;
    plan.collisions = collision_result.collisions;
    plan.missing_tag_records = assembled.missing_tag_records;
    plan.split_compilation_advisories = split_compilation_advisories;
    plan.playlists = playlists;
    sort_and_summarize_plan(
        &mut plan,
        assembled.unsorted_surviving_count,
        assembled.csv_assisted_surviving_count,
    );

    Ok(plan)
}

struct AssembledOperations<'a> {
    copy_operations: Vec<CopyOperation>,
    replace_operations: Vec<ReplaceOperation>,
    skipped_exact_duplicates: Vec<SkippedDuplicate>,
    missing_tag_records: Vec<MissingTagRecord>,
    planned_tracks: Vec<PlannedTrack>,
    album_folder_destinations:
        BTreeMap<(&'a SourceRootId, Option<RelativePath>), BTreeSet<RelativePath>>,
    unsorted_surviving_count: u64,
    csv_assisted_surviving_count: u64,
}

fn assemble_operations_and_tracks<'a>(
    items: &[DeduplicatedAudio<'a>],
    existing_lib_folders_by_hash: &BTreeMap<
        ContentHash,
        BTreeSet<(&'a SourceRootId, Option<RelativePath>)>,
    >,
    collision_result: &mut CollisionResolutionResult,
    unsorted_dir_folded: &CaseFoldedPath,
    playlists_dir_folded: &CaseFoldedPath,
) -> AssembledOperations<'a> {
    let mut copy_operations: Vec<CopyOperation> = Vec::new();
    let mut replace_operations: Vec<ReplaceOperation> = Vec::new();
    let mut skipped_exact_duplicates: Vec<SkippedDuplicate> = Vec::new();
    let mut missing_tag_records: Vec<MissingTagRecord> = Vec::new();
    let mut planned_tracks: Vec<PlannedTrack> = Vec::new();
    let mut album_folder_destinations: BTreeMap<
        (&'a SourceRootId, Option<RelativePath>),
        BTreeSet<RelativePath>,
    > = BTreeMap::new();
    let mut unsorted_surviving_count: u64 = 0;
    let mut csv_assisted_surviving_count: u64 = 0;

    for (idx, item) in items.iter().enumerate() {
        let final_rel = collision_result.final_paths_by_idx.get(&idx);

        // Record ExistingLibrary album folder -> destination album directory mapping
        // for all ExistingLibrary hashes (including exact duplicates, already_in_target,
        // and collision losers whose winner landed in a non-unsorted destination album).
        if let Some(source_folders) = existing_lib_folders_by_hash.get(&item.record.content_hash)
            && let Some(Some(dest_dir)) = collision_result.winning_dest_dir_by_idx.get(&idx)
            && !is_unsorted_or_playlists_dir(dest_dir, unsorted_dir_folded, playlists_dir_folded)
        {
            for (src_root_id, src_folder) in source_folders {
                album_folder_destinations
                    .entry((*src_root_id, src_folder.clone()))
                    .or_default()
                    .insert(dest_dir.clone());
            }
        }

        if item.already_in_target {
            if !collision_result.superseded_target_indices.contains(&idx) {
                planned_tracks.push(to_planned_track(item, item.target_rel_path.clone()));
            }
            continue;
        }

        let effective_rel = final_rel.unwrap_or(&item.target_rel_path);

        if !item.duplicate_sources.is_empty() {
            skipped_exact_duplicates.push(SkippedDuplicate {
                canonical_target_rel: effective_rel.clone(),
                content_hash: item.record.content_hash,
                skipped_sources: item.duplicate_sources.clone(),
            });
        }

        if !item.embedded_missing.is_empty() {
            missing_tag_records.push(MissingTagRecord {
                source_path: item.source_path.clone(),
                content_hash: item.record.content_hash,
                missing_fields: item.embedded_missing.clone(),
                existing_tags: item.record.tags.clone(),
                inferred_suggestions: item.inferred_suggestions.clone(),
                planned_target_rel: effective_rel.clone(),
                routed_to_unsorted: item.routed_to_unsorted,
                override_applied: item.override_applied,
                csv_assisted: item.csv_applied,
            });
        }

        if let Some(allocated_rel) = final_rel {
            if item.routed_to_unsorted {
                unsorted_surviving_count += 1;
            } else if item.csv_applied {
                csv_assisted_surviving_count += 1;
            }
            if let Some(replaced_files) =
                collision_result.replace_targets_by_winner_idx.remove(&idx)
            {
                replace_operations.push(ReplaceOperation {
                    kind: CopyKind::Audio,
                    source_path: item.source_path.clone(),
                    source_size_bytes: item.record.size_bytes,
                    source_hash: item.record.content_hash,
                    target_rel_path: allocated_rel.clone(),
                    replaced_files,
                });
            } else {
                copy_operations.push(CopyOperation {
                    kind: CopyKind::Audio,
                    source_path: item.source_path.clone(),
                    source_size_bytes: item.record.size_bytes,
                    source_hash: item.record.content_hash,
                    target_rel_path: allocated_rel.clone(),
                });
            }
            planned_tracks.push(to_planned_track(item, allocated_rel.clone()));
        }
    }

    AssembledOperations {
        copy_operations,
        replace_operations,
        skipped_exact_duplicates,
        missing_tag_records,
        planned_tracks,
        album_folder_destinations,
        unsorted_surviving_count,
        csv_assisted_surviving_count,
    }
}

fn map_album_art(
    catalog: &AnalysisCatalog,
    roots_by_id: &BTreeMap<&SourceRootId, &SourceRoot>,
    album_folder_destinations: &BTreeMap<
        (&SourceRootId, Option<RelativePath>),
        BTreeSet<RelativePath>,
    >,
    reserved_paths: &mut BTreeSet<CaseFoldedPath>,
    copy_operations: &mut Vec<CopyOperation>,
) -> Result<(), PlanError> {
    let mut target_art_hashes: BTreeSet<(CaseFoldedPath, ContentHash)> = BTreeSet::new();
    for art in &catalog.album_art {
        let root = lookup_source_root(roots_by_id, &art.root_id)?;
        if root.role == SourceRole::ExistingUnifiedTarget {
            reserved_paths.insert(CaseFoldedPath::from_relative_path(&art.rel_path));
            if let Some(parent) = art.rel_path.parent() {
                target_art_hashes.insert((
                    CaseFoldedPath::from_relative_path(&parent),
                    art.content_hash,
                ));
            }
        }
    }

    for art in &catalog.album_art {
        let root = lookup_source_root(roots_by_id, &art.root_id)?;
        // Per docs/design_doc.md §6.4: only associate album art from ExistingLibrary album folders.
        if root.role != SourceRole::ExistingLibrary {
            continue;
        }
        let Some(dest_dirs) =
            album_folder_destinations.get(&(&art.root_id, art.album_folder_rel.clone()))
        else {
            continue;
        };

        let source_path = root.root_path.join(art.rel_path.to_path_buf());
        let raw_name = art.rel_path.file_name().unwrap_or("cover");
        let raw_stem = raw_name
            .rfind('.')
            .filter(|&dot| dot > 0)
            .map(|dot| &raw_name[..dot])
            .unwrap_or(raw_name);

        for dest_dir in dest_dirs {
            let dir_key = CaseFoldedPath::from_relative_path(dest_dir);
            if !target_art_hashes.insert((dir_key, art.content_hash)) {
                continue;
            }
            let art_target =
                allocate_unique_file_path(Some(dest_dir), raw_stem, &art.extension, reserved_paths);
            copy_operations.push(CopyOperation {
                kind: CopyKind::AlbumArt,
                source_path: source_path.clone(),
                source_size_bytes: art.size_bytes,
                source_hash: art.content_hash,
                target_rel_path: art_target,
            });
        }
    }

    Ok(())
}

fn lookup_source_root<'a>(
    roots_by_id: &BTreeMap<&SourceRootId, &'a SourceRoot>,
    root_id: &SourceRootId,
) -> Result<&'a SourceRoot, PlanError> {
    roots_by_id
        .get(root_id)
        .copied()
        .ok_or_else(|| PlanError::UnknownSourceRoot {
            root_id: root_id.clone(),
        })
}

fn sort_and_summarize_plan(
    plan: &mut MigrationPlan,
    unsorted_surviving_count: u64,
    csv_assisted_surviving_count: u64,
) {
    plan.copy_operations
        .sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    plan.replace_operations
        .sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    plan.skipped_exact_duplicates.sort_by(|a, b| {
        (&a.canonical_target_rel, a.content_hash).cmp(&(&b.canonical_target_rel, b.content_hash))
    });
    plan.already_in_target
        .sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    plan.collisions
        .sort_by(|a, b| a.collision_id.cmp(&b.collision_id));
    plan.missing_tag_records
        .sort_by(|a, b| (&a.source_path, a.content_hash).cmp(&(&b.source_path, b.content_hash)));

    plan.summary = PlanSummary {
        total_files_to_copy: plan.copy_operations.len() as u64,
        total_bytes_to_copy: plan
            .copy_operations
            .iter()
            .map(|op| op.source_size_bytes)
            .chain(
                plan.replace_operations
                    .iter()
                    .map(|rep| rep.source_size_bytes),
            )
            .fold(0u64, u64::saturating_add),
        exact_duplicate_files_skipped: plan
            .skipped_exact_duplicates
            .iter()
            .map(|d| d.skipped_sources.len() as u64)
            .sum(),
        already_in_target_count: plan.already_in_target.len() as u64,
        collision_count: plan.collisions.len() as u64,
        missing_tag_count: plan.missing_tag_records.len() as u64,
        unsorted_count: unsorted_surviving_count,
        csv_assisted_count: csv_assisted_surviving_count,
        quality_upgrades_count: plan.replace_operations.len() as u64,
        playlists_planned: plan.playlists.len() as u64,
        playlist_entries_matched: plan
            .playlists
            .iter()
            .map(|p| p.matched_entries.len() as u64)
            .sum(),
        playlist_entries_unmatched: plan
            .playlists
            .iter()
            .map(|p| p.unmatched_entries.len() as u64)
            .sum(),
        playlist_entries_unresolved: plan
            .playlists
            .iter()
            .map(|p| p.unresolved_video_ids.len() as u64)
            .sum(),
        playlist_entries_ambiguous: plan
            .playlists
            .iter()
            .map(|p| p.ambiguous_entries.len() as u64)
            .sum(),
    };
}

/// Runs Stage 2 (`plan`) from validated CLI arguments, reading `analysis.json`
/// and optional `overrides.toml`, and writing `plan.json`, `plan_report.md`,
/// and optional `--init-overrides` via [`ArtifactWriter`].
pub fn run_plan(args: &PlanArgs) -> Result<MigrationPlan, PlanError> {
    let raw_analysis =
        fs::read_to_string(&args.analysis).map_err(|source| PlanError::ReadInput {
            path: args.analysis.clone(),
            source,
        })?;
    let catalog = AnalysisCatalog::from_json_str(&raw_analysis)?;

    let overrides = match &args.overrides {
        Some(path) => {
            let raw_toml = fs::read_to_string(path).map_err(|source| PlanError::ReadInput {
                path: path.clone(),
                source,
            })?;
            OverridesConfig::from_toml_str(&raw_toml)?
        }
        None => OverridesConfig::default(),
    };

    let resolved_target_root = artifact_writer::resolve_for_containment(&args.target_root)
        .map_err(|source| {
            PlanError::ArtifactWrite(IoError::Fs {
                path: args.target_root.clone(),
                source,
            })
        })?;

    let mut protected_roots: Vec<PathBuf> = Vec::new();
    for root in &catalog.roots {
        let resolved_root =
            artifact_writer::resolve_for_containment(&root.root_path).map_err(|source| {
                PlanError::ArtifactWrite(IoError::Fs {
                    path: root.root_path.clone(),
                    source,
                })
            })?;
        if root.role == SourceRole::ExistingUnifiedTarget {
            if resolved_root != resolved_target_root {
                return Err(PlanError::TargetRootMismatch {
                    catalog_target: root.root_path.clone(),
                    requested_target: args.target_root.clone(),
                });
            }
        } else if resolved_target_root.starts_with(&resolved_root)
            || resolved_root.starts_with(&resolved_target_root)
        {
            return Err(PlanError::TargetInsideSourceRoot {
                target_root: args.target_root.clone(),
                source_root: root.root_path.clone(),
            });
        }
        protected_roots.push(root.root_path.clone());
    }
    protected_roots.push(resolved_target_root.clone());

    // Fail fast on artifact paths before computing or writing anything.
    let writer = ArtifactWriter::new(protected_roots);
    writer.validate_json_path(&args.output)?;
    writer.validate_markdown_path(&args.report)?;
    if let Some(init_path) = &args.init_overrides {
        writer.validate_toml_path(init_path)?;
        ensure_not_existing_overrides(init_path)?;
    }

    let plan = build_migration_plan(
        &catalog,
        &overrides,
        PlanOptions {
            target_root: resolved_target_root,
            unsorted_dir: args.unsorted_dir.clone(),
            use_takeout_csv: args.use_takeout_csv,
            allow_quality_upgrades: args.allow_quality_upgrades,
            created_at: Timestamp::now(),
        },
    )?;

    let report_md = report::render_plan_report(&plan);
    writer.write_migration_plan(&args.output, &plan)?;
    writer.write_markdown_report(&args.report, &report_md)?;

    if let Some(init_path) = &args.init_overrides {
        let starter_toml = render_starter_overrides(&plan);
        writer.write_starter_overrides_new(init_path, &starter_toml)?;
    }

    Ok(plan)
}

fn validate_unsorted_dir(raw: &str) -> Result<String, PlanError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PlanError::InvalidUnsortedDir {
            value: raw.to_string(),
            reason: "directory name must not be empty".to_string(),
        });
    }
    if trimmed.chars().all(|c| c == '.' || c.is_whitespace()) {
        return Err(PlanError::InvalidUnsortedDir {
            value: raw.to_string(),
            reason: "directory name must not consist only of dots".to_string(),
        });
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\') || c.is_control())
    {
        return Err(PlanError::InvalidUnsortedDir {
            value: raw.to_string(),
            reason: "directory name must be a single path segment without separators or control characters".to_string(),
        });
    }
    let sanitized = sanitize_segment(trimmed);
    if CaseFoldedPath::from_str_segment(&sanitized).as_str() == "playlists" {
        return Err(PlanError::InvalidUnsortedDir {
            value: raw.to_string(),
            reason: "directory name collides with reserved 'Playlists' folder".to_string(),
        });
    }
    Ok(sanitized)
}

fn ensure_not_existing_overrides(path: &Path) -> Result<(), PlanError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(PlanError::ArtifactWrite(IoError::OverridesAlreadyExists {
            path: path.to_path_buf(),
        })),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(PlanError::ArtifactWrite(IoError::Fs {
            path: path.to_path_buf(),
            source,
        })),
    }
}

fn to_planned_track(item: &DeduplicatedAudio<'_>, target_rel_path: RelativePath) -> PlannedTrack {
    let mut artists = Vec::new();
    for candidate in [
        item.effective_tags.artist.as_deref(),
        item.effective_tags.album_artist.as_deref(),
        item.effective_tags.effective_artist(),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !artists.iter().any(|a| a == trimmed) {
            artists.push(trimmed.to_string());
        }
    }

    let title = non_empty(item.effective_tags.title.as_deref())
        .map(str::to_string)
        .or_else(|| {
            let stem = inference::strip_audio_extension(&item.record.original_filename).trim();
            (!stem.is_empty()).then(|| stem.to_string())
        });

    PlannedTrack {
        target_rel_path,
        title: title.clone(),
        album: non_empty(item.effective_tags.album.as_deref()).map(str::to_string),
        artists,
        display_artist: non_empty(item.effective_tags.artist.as_deref())
            .or_else(|| item.effective_tags.effective_artist())
            .map(str::to_string),
        display_title: title,
        duration: item.record.properties.duration,
    }
}
