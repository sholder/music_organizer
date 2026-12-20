use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::cli::{EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, PlanArgs};
use crate::domain::DomainError;
use crate::domain::analysis::AnalysisCatalog;
use crate::domain::audio::{AudioProperties, AudioTags, CoreTagField, QualityTier};
use crate::domain::ids::{CollisionId, ContentHash, RelativePath, SourceRootId, VideoId};
use crate::domain::overrides::{
    CollisionOverride, CollisionResolution, MetadataOverride, OverridesConfig,
};
use crate::domain::plan::{
    AlreadyPresentRecord, CollisionCandidate, CollisionReason, CollisionRecord, CopyKind,
    CopyOperation, InferenceSource, InferredSuggestions, MigrationPlan, MissingTagRecord,
    PlanSummary, ReplaceOperation, ReplacedFile, SkippedDuplicate, SplitCompilationAdvisory,
};
use crate::domain::source::{AudioFileRecord, SourceRole, SourceRoot};
use crate::domain::time::Timestamp;
use crate::inference::{self, CompanionCsvIndex};
use crate::io::IoError;
use crate::io::artifact_writer::{self, ArtifactWriter};
use crate::matching::{self, PlannedTrack};
use crate::report;
use crate::sanitize::{
    CaseFoldedPath, DirectoryCasingIndex, sanitize_filename, sanitize_filename_with_suffix,
    sanitize_segment,
};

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

struct DeduplicatedAudio<'a> {
    record: &'a AudioFileRecord,
    role: SourceRole,
    source_path: PathBuf,
    duplicate_sources: Vec<PathBuf>,
    already_in_target: bool,
    effective_tags: AudioTags,
    override_applied: bool,
    csv_applied: bool,
    embedded_missing: Vec<CoreTagField>,
    inferred_suggestions: InferredSuggestions,
    routed_to_unsorted: bool,
    raw_dest_dir: Option<RelativePath>,
    resolved_dest_dir: Option<RelativePath>,
    target_rel_path: RelativePath,
    target_stem: String,
    target_ext: String,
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

    // 1. Exact content-hash deduplication & track ExistingLibrary folder provenance per hash
    let mut by_hash: BTreeMap<ContentHash, Vec<(&AudioFileRecord, SourceRole, PathBuf)>> =
        BTreeMap::new();
    let mut existing_lib_folders_by_hash: BTreeMap<
        ContentHash,
        BTreeSet<(&SourceRootId, Option<RelativePath>)>,
    > = BTreeMap::new();

    for record in &catalog.audio_files {
        if excluded_hashes.contains(&record.content_hash) {
            continue;
        }
        let root =
            roots_by_id
                .get(&record.root_id)
                .ok_or_else(|| PlanError::UnknownSourceRoot {
                    root_id: record.root_id.clone(),
                })?;
        let source_path = root.root_path.join(record.rel_path.to_path_buf());
        if root.role == SourceRole::ExistingLibrary {
            existing_lib_folders_by_hash
                .entry(record.content_hash)
                .or_default()
                .insert((&record.root_id, record.rel_path.parent()));
        }
        by_hash
            .entry(record.content_hash)
            .or_default()
            .push((record, root.role, source_path));
    }

    let csv_index = CompanionCsvIndex::build(&catalog.takeout_metadata);
    let mut casing_index = DirectoryCasingIndex::new();
    let mut already_in_target = Vec::new();
    let mut items: Vec<DeduplicatedAudio<'_>> = Vec::new();

    for (content_hash, mut group) in by_hash {
        // Precedence: ExistingUnifiedTarget > ExistingLibrary > TakeoutExport,
        // then lexicographical (root_id, rel_path).
        group.sort_by(|a, b| {
            (Reverse(a.1), &a.0.root_id, &a.0.rel_path).cmp(&(
                Reverse(b.1),
                &b.0.root_id,
                &b.0.rel_path,
            ))
        });

        let has_takeout_source = group
            .iter()
            .any(|(_, r, _)| *r == SourceRole::TakeoutExport);
        let (canonical, role, source_path) = group.remove(0);
        let duplicate_sources: Vec<PathBuf> = group.into_iter().map(|(_, _, p)| p).collect();
        let is_in_target = role == SourceRole::ExistingUnifiedTarget;

        if is_in_target {
            let parent_dir = canonical.rel_path.parent();
            if let Some(ref parent) = parent_dir {
                casing_index.seed_existing_target(parent);
            }
            already_in_target.push(AlreadyPresentRecord {
                target_rel_path: canonical.rel_path.clone(),
                content_hash,
                matching_sources: duplicate_sources.clone(),
            });

            let target_rel_path = canonical.rel_path.clone();
            let ext = canonical.properties.format.extension().to_string();
            let stem = inference::strip_audio_extension(
                target_rel_path
                    .file_name()
                    .unwrap_or(&canonical.original_filename),
            )
            .to_string();

            let is_under_unsorted = parent_dir
                .as_ref()
                .and_then(|p| p.components().next())
                .is_some_and(|first| {
                    CaseFoldedPath::from_str_segment(first) == unsorted_dir_folded
                });

            items.push(DeduplicatedAudio {
                record: canonical,
                role,
                source_path,
                duplicate_sources,
                already_in_target: true,
                effective_tags: canonical.tags.clone(),
                override_applied: false,
                csv_applied: false,
                embedded_missing: Vec::new(),
                inferred_suggestions: InferredSuggestions::default(),
                routed_to_unsorted: is_under_unsorted,
                raw_dest_dir: parent_dir.clone(),
                resolved_dest_dir: parent_dir,
                target_rel_path,
                target_stem: stem,
                target_ext: ext,
            });
            continue;
        }

        let ovr = metadata_overrides.get(&content_hash).copied();
        let embedded_missing = canonical.tags.missing_core_fields();
        let inferred_suggestions = if embedded_missing.is_empty() {
            InferredSuggestions::default()
        } else {
            inference::infer_suggestions(canonical, role, &csv_index)
        };
        let (effective_tags, csv_applied) = resolve_effective_tags(
            &canonical.tags,
            &inferred_suggestions,
            use_takeout_csv && has_takeout_source,
            ovr,
        );

        let artist_opt = effective_tags.effective_artist();
        let album_opt = non_empty(effective_tags.album.as_deref());

        let (routed_to_unsorted, raw_dest_dir) = match (artist_opt, album_opt) {
            (Some(artist), Some(album)) => {
                let dir = RelativePath::from_validated_segments(vec![
                    sanitize_segment(artist),
                    sanitize_segment(album),
                ]);
                casing_index.observe(&dir);
                (false, dir)
            }
            _ => {
                let dir = if role == SourceRole::ExistingLibrary
                    && let Some(parent) = non_empty(canonical.parent_folder_name.as_deref())
                {
                    RelativePath::from_validated_segments(vec![
                        sanitized_unsorted_dir.clone(),
                        sanitize_segment(parent),
                    ])
                } else {
                    RelativePath::from_validated_segments(vec![sanitized_unsorted_dir.clone()])
                };
                casing_index.observe(&dir);
                (true, dir)
            }
        };

        let ext = canonical.properties.format.extension().to_string();
        items.push(DeduplicatedAudio {
            record: canonical,
            role,
            source_path,
            duplicate_sources,
            already_in_target: false,
            effective_tags,
            override_applied: ovr.is_some(),
            csv_applied,
            embedded_missing,
            inferred_suggestions,
            routed_to_unsorted,
            raw_dest_dir: Some(raw_dest_dir.clone()),
            resolved_dest_dir: Some(raw_dest_dir),
            target_rel_path: canonical.rel_path.clone(),
            target_stem: String::new(),
            target_ext: ext,
        });
    }

    // 2. Resolve canonical directory casing & compute album-level formatting stats
    //    (including already-in-target `<Artist>/<Album>/` tracks for incremental consistency).
    #[derive(Default)]
    struct AlbumFormatting {
        track_count: usize,
        max_track_number: u16,
        is_multi_disc: bool,
    }
    let mut album_stats: BTreeMap<CaseFoldedPath, AlbumFormatting> = BTreeMap::new();

    for item in &mut items {
        if !item.already_in_target
            && let Some(ref raw_dir) = item.raw_dest_dir
        {
            item.resolved_dest_dir = Some(casing_index.resolve_dir(raw_dir));
        }
        if is_album_directory_item(item, &unsorted_dir_folded, &playlists_dir_folded)
            && let Some(ref dir) = item.resolved_dest_dir
        {
            let key = CaseFoldedPath::from_relative_path(dir);
            let stats = album_stats.entry(key).or_default();
            stats.track_count += 1;
            if let Some(t) = item.effective_tags.track_number {
                stats.max_track_number = stats.max_track_number.max(t.get());
            }
            if item.effective_tags.disc_number.is_some_and(|d| d.get() > 1)
                || item.effective_tags.total_discs.is_some_and(|td| td > 1)
            {
                stats.is_multi_disc = true;
            }
        }
    }

    // 3. Format target filenames for all non-already-in-target tracks
    for item in &mut items {
        if item.already_in_target {
            continue;
        }
        let Some(ref dest_dir) = item.resolved_dest_dir else {
            continue;
        };
        let dir_key = CaseFoldedPath::from_relative_path(dest_dir);
        let (is_multi_disc, track_width) = if item.routed_to_unsorted {
            (false, 2usize)
        } else {
            let stats = album_stats.get(&dir_key);
            let multi = stats.is_some_and(|s| s.is_multi_disc);
            let width = if stats.is_some_and(|s| s.track_count >= 100 || s.max_track_number >= 100)
            {
                3
            } else {
                2
            };
            (multi, width)
        };

        let raw_stem = format_track_stem(
            &item.effective_tags,
            &item.record.original_filename,
            is_multi_disc,
            track_width,
        );
        let filename = sanitize_filename(&raw_stem, &item.target_ext);
        let sanitized_stem = filename
            .strip_suffix(&format!(".{}", item.target_ext))
            .unwrap_or(&filename)
            .to_string();

        let mut segments: Vec<String> = dest_dir.components().map(str::to_string).collect();
        segments.push(filename);

        item.target_stem = sanitized_stem;
        item.target_rel_path = RelativePath::from_validated_segments(segments);
    }

    // 4. Split-compilation advisories for ExistingLibrary `<Album>/` folders
    let existing_lib_count = catalog
        .roots
        .iter()
        .filter(|r| r.role == SourceRole::ExistingLibrary)
        .count();
    let split_compilation_advisories = detect_split_compilations(&items, existing_lib_count > 1);

    // 5. Unified collision grouping via Disjoint Set (Union-Find):
    //    - Any two items sharing a case-folded full target path collide (`SamePath`),
    //      including incremental `already_in_target` files under `<unsorted_dir>/`.
    //    - Genuine `<Artist>/<Album>/` tracks sharing `(dir, stem)` also collide
    //      (`CrossFormatTrack`).
    let mut uf = UnionFind::new(items.len());

    let mut by_full_path: BTreeMap<CaseFoldedPath, Vec<usize>> = BTreeMap::new();
    let mut by_album_stem: BTreeMap<(CaseFoldedPath, CaseFoldedPath), Vec<usize>> = BTreeMap::new();

    for (idx, item) in items.iter().enumerate() {
        let full_key = CaseFoldedPath::from_relative_path(&item.target_rel_path);
        by_full_path.entry(full_key).or_default().push(idx);

        if is_album_directory_item(item, &unsorted_dir_folded, &playlists_dir_folded)
            && let Some(ref dir) = item.resolved_dest_dir
        {
            let album_key = (
                CaseFoldedPath::from_relative_path(dir),
                CaseFoldedPath::from_str_segment(&item.target_stem),
            );
            by_album_stem.entry(album_key).or_default().push(idx);
        }
    }

    for indices in by_full_path.values() {
        if let Some(&first) = indices.first() {
            for &other in &indices[1..] {
                uf.union(first, other);
            }
        }
    }
    for indices in by_album_stem.values() {
        if let Some(&first) = indices.first() {
            for &other in &indices[1..] {
                uf.union(first, other);
            }
        }
    }

    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..items.len() {
        components.entry(uf.find(idx)).or_default().push(idx);
    }

    // 6. Two-pass collision resolution & path reservation:
    //    Pass 1: Reserve all `already_in_target` paths, all non-colliding single-item
    //    target paths, and all collision winner paths (deferring a `keep_both` non-target
    //    winner if its path is occupied on disk by an `already_in_target` candidate).
    //    Pass 2: Allocate disambiguated `(2)`/`(3)` paths for all deferred `keep_both`
    //    candidates against the COMPLETE `reserved_paths` set.
    let mut reserved_paths: BTreeSet<CaseFoldedPath> = BTreeSet::new();
    let mut on_disk_target_paths: BTreeSet<CaseFoldedPath> = BTreeSet::new();
    for item in &items {
        if item.already_in_target {
            let folded = CaseFoldedPath::from_relative_path(&item.target_rel_path);
            reserved_paths.insert(folded.clone());
            on_disk_target_paths.insert(folded);
        }
    }

    let mut collisions = Vec::new();
    let mut final_paths_by_idx: BTreeMap<usize, RelativePath> = BTreeMap::new();
    let mut deferred_keep_both: Vec<usize> = Vec::new();
    // Tracks the winning destination directory per item index (even for collision losers!)
    // so ExistingLibrary album art is preserved when a Takeout FLAC beats an ExistingLibrary MP3.
    let mut winning_dest_dir_by_idx: BTreeMap<usize, Option<RelativePath>> = BTreeMap::new();
    // Tracks eligible quality-upgrade / override-selected replacements of ExistingUnifiedTarget files.
    let mut replace_targets_by_winner_idx: BTreeMap<usize, Vec<ReplacedFile>> = BTreeMap::new();
    let mut superseded_target_indices: BTreeSet<usize> = BTreeSet::new();

    for group_indices in components.values() {
        if group_indices.len() == 1 {
            let idx = group_indices[0];
            let item = &items[idx];
            reserved_paths.insert(CaseFoldedPath::from_relative_path(&item.target_rel_path));
            winning_dest_dir_by_idx.insert(idx, item.resolved_dest_dir.clone());
            if !item.already_in_target {
                final_paths_by_idx.insert(idx, item.target_rel_path.clone());
            }
            continue;
        }

        let mut ranked = group_indices.clone();
        ranked.sort_by(|&a, &b| collision_rank_key(&items[b]).cmp(&collision_rank_key(&items[a])));

        let distinct_paths: BTreeSet<CaseFoldedPath> = ranked
            .iter()
            .map(|&idx| CaseFoldedPath::from_relative_path(&items[idx].target_rel_path))
            .collect();
        let reason = if distinct_paths.len() == 1 {
            CollisionReason::SamePath
        } else {
            CollisionReason::CrossFormatTrack
        };

        let hashes: Vec<ContentHash> = ranked
            .iter()
            .map(|&idx| items[idx].record.content_hash)
            .collect();
        let collision_id = CollisionId::from_hashes(&hashes)?;

        let mut overridden = false;
        let mut keep_both = false;

        if let Some(ovr) = collision_overrides.get(&collision_id) {
            overridden = true;
            match ovr.resolution {
                CollisionResolution::SelectWinner => {
                    if let Some(winner_hash) = ovr.winner_hash {
                        let Some(pos) = ranked
                            .iter()
                            .position(|&idx| items[idx].record.content_hash == winner_hash)
                        else {
                            return Err(PlanError::InvalidCollisionOverrideWinner {
                                collision_id,
                                winner_hash,
                            });
                        };
                        let chosen = ranked.remove(pos);
                        ranked.insert(0, chosen);
                    }
                }
                CollisionResolution::KeepBoth => {
                    keep_both = true;
                }
            }
        }

        let winner_idx = ranked[0];
        let loser_indices = &ranked[1..];
        let winner_target = items[winner_idx].target_rel_path.clone();
        let winner_dest_dir = items[winner_idx].resolved_dest_dir.clone();

        for &idx in &ranked {
            winning_dest_dir_by_idx.insert(idx, winner_dest_dir.clone());
        }

        collisions.push(CollisionRecord {
            collision_id,
            reason,
            target_rel_path: winner_target.clone(),
            winner: to_collision_candidate(&items[winner_idx]),
            losers: loser_indices
                .iter()
                .map(|&idx| to_collision_candidate(&items[idx]))
                .collect(),
            overridden,
            keep_both,
        });

        if !items[winner_idx].already_in_target {
            let winner_folded = CaseFoldedPath::from_relative_path(&winner_target);
            if keep_both && on_disk_target_paths.contains(&winner_folded) {
                // Never overwrite an on-disk `already_in_target` file under `keep_both`.
                deferred_keep_both.push(winner_idx);
            } else {
                reserved_paths.insert(winner_folded);
                final_paths_by_idx.insert(winner_idx, winner_target);
            }
        }

        if keep_both {
            for &loser_idx in loser_indices {
                if !items[loser_idx].already_in_target {
                    deferred_keep_both.push(loser_idx);
                }
            }
        } else if !items[winner_idx].already_in_target {
            let target_losers: Vec<usize> = loser_indices
                .iter()
                .copied()
                .filter(|&idx| items[idx].already_in_target)
                .collect();
            let eligible_upgrade = !target_losers.is_empty()
                && (overridden
                    || (allow_quality_upgrades
                        && target_losers
                            .iter()
                            .all(|&l| is_strict_quality_upgrade(&items[winner_idx], &items[l]))));
            if eligible_upgrade {
                let mut replaced: Vec<ReplacedFile> = target_losers
                    .iter()
                    .map(|&l| ReplacedFile {
                        target_rel_path: items[l].target_rel_path.clone(),
                        expected_hash: items[l].record.content_hash,
                        expected_size_bytes: items[l].record.size_bytes,
                    })
                    .collect();
                replaced.sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
                replace_targets_by_winner_idx.insert(winner_idx, replaced);
                superseded_target_indices.extend(target_losers);
            }
        }
    }

    // Pass 2: Allocate disambiguated paths for deferred `keep_both` candidates
    // in deterministic order against the complete `reserved_paths` set.
    deferred_keep_both.sort_by(|&a, &b| {
        (
            &items[a].target_rel_path,
            &items[a].record.root_id,
            &items[a].record.rel_path,
        )
            .cmp(&(
                &items[b].target_rel_path,
                &items[b].record.root_id,
                &items[b].record.rel_path,
            ))
    });
    for idx in deferred_keep_both {
        let item = &items[idx];
        let allocated = allocate_unique_file_path(
            item.resolved_dest_dir.as_ref(),
            &item.target_stem,
            &item.target_ext,
            &mut reserved_paths,
        );
        final_paths_by_idx.insert(idx, allocated);
    }

    // 7. Build audio CopyOperations, post-collision MissingTagRecords, SkippedDuplicates,
    //    and PlannedTracks using final resolved/disambiguated paths.
    let mut copy_operations: Vec<CopyOperation> = Vec::new();
    let mut replace_operations: Vec<ReplaceOperation> = Vec::new();
    let mut skipped_exact_duplicates: Vec<SkippedDuplicate> = Vec::new();
    let mut missing_tag_records: Vec<MissingTagRecord> = Vec::new();
    let mut planned_tracks: Vec<PlannedTrack> = Vec::new();
    let mut album_folder_destinations: BTreeMap<
        (&SourceRootId, Option<RelativePath>),
        BTreeSet<RelativePath>,
    > = BTreeMap::new();
    let mut unsorted_surviving_count: u64 = 0;
    let mut csv_assisted_surviving_count: u64 = 0;

    for (idx, item) in items.iter().enumerate() {
        let final_rel = final_paths_by_idx.get(&idx);

        // Record ExistingLibrary album folder -> destination album directory mapping
        // for all ExistingLibrary hashes (including exact duplicates, already_in_target,
        // and collision losers whose winner landed in a non-unsorted destination album).
        if let Some(source_folders) = existing_lib_folders_by_hash.get(&item.record.content_hash)
            && let Some(Some(dest_dir)) = winning_dest_dir_by_idx.get(&idx)
            && !is_unsorted_or_playlists_dir(dest_dir, &unsorted_dir_folded, &playlists_dir_folded)
        {
            for (src_root_id, src_folder) in source_folders {
                album_folder_destinations
                    .entry((src_root_id, src_folder.clone()))
                    .or_default()
                    .insert(dest_dir.clone());
            }
        }

        if item.already_in_target {
            if !superseded_target_indices.contains(&idx) {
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
            if let Some(replaced_files) = replace_targets_by_winner_idx.remove(&idx) {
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

    // 8. Album art mapping & deduplication (strictly scoped to ExistingLibrary album folders)
    let mut target_art_hashes: BTreeSet<(CaseFoldedPath, ContentHash)> = BTreeSet::new();
    for art in &catalog.album_art {
        let root = roots_by_id
            .get(&art.root_id)
            .ok_or_else(|| PlanError::UnknownSourceRoot {
                root_id: art.root_id.clone(),
            })?;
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
        let root = roots_by_id
            .get(&art.root_id)
            .ok_or_else(|| PlanError::UnknownSourceRoot {
                root_id: art.root_id.clone(),
            })?;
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
            let art_target = allocate_unique_file_path(
                Some(dest_dir),
                raw_stem,
                &art.extension,
                &mut reserved_paths,
            );
            copy_operations.push(CopyOperation {
                kind: CopyKind::AlbumArt,
                source_path: source_path.clone(),
                source_size_bytes: art.size_bytes,
                source_hash: art.content_hash,
                target_rel_path: art_target,
            });
        }
    }

    // 9. Offline playlist resolution (validates all playlist_overrides targets)
    planned_tracks.sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    let playlists = matching::plan_playlists(
        &catalog.playlists,
        &catalog.takeout_metadata,
        &planned_tracks,
        &overrides.playlist_overrides,
        &overrides.exclusions.playlist_names,
    )
    .map_err(|err| PlanError::InvalidPlaylistOverrideTarget {
        video_id: err.video_id,
        target_rel_path: err.target_rel_path,
    })?;

    // 10. Sort all collections deterministically and compute summary
    copy_operations.sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    replace_operations.sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    skipped_exact_duplicates.sort_by(|a, b| {
        (&a.canonical_target_rel, a.content_hash).cmp(&(&b.canonical_target_rel, b.content_hash))
    });
    already_in_target.sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    collisions.sort_by(|a, b| a.collision_id.cmp(&b.collision_id));
    missing_tag_records
        .sort_by(|a, b| (&a.source_path, a.content_hash).cmp(&(&b.source_path, b.content_hash)));

    let summary = PlanSummary {
        total_files_to_copy: copy_operations.len() as u64,
        total_bytes_to_copy: copy_operations
            .iter()
            .map(|op| op.source_size_bytes)
            .chain(replace_operations.iter().map(|rep| rep.source_size_bytes))
            .fold(0u64, u64::saturating_add),
        exact_duplicate_files_skipped: skipped_exact_duplicates
            .iter()
            .map(|d| d.skipped_sources.len() as u64)
            .sum(),
        already_in_target_count: already_in_target.len() as u64,
        collision_count: collisions.len() as u64,
        missing_tag_count: missing_tag_records.len() as u64,
        unsorted_count: unsorted_surviving_count,
        csv_assisted_count: csv_assisted_surviving_count,
        quality_upgrades_count: replace_operations.len() as u64,
        playlists_planned: playlists.len() as u64,
        playlist_entries_matched: playlists
            .iter()
            .map(|p| p.matched_entries.len() as u64)
            .sum(),
        playlist_entries_unmatched: playlists
            .iter()
            .map(|p| p.unmatched_entries.len() as u64)
            .sum(),
        playlist_entries_unresolved: playlists
            .iter()
            .map(|p| p.unresolved_video_ids.len() as u64)
            .sum(),
        playlist_entries_ambiguous: playlists
            .iter()
            .map(|p| p.ambiguous_entries.len() as u64)
            .sum(),
    };

    let mut plan = MigrationPlan::new(created_at, catalog.created_at, target_root);
    plan.source_roots = catalog.roots.clone();
    plan.copy_operations = copy_operations;
    plan.replace_operations = replace_operations;
    plan.skipped_exact_duplicates = skipped_exact_duplicates;
    plan.already_in_target = already_in_target;
    plan.collisions = collisions;
    plan.missing_tag_records = missing_tag_records;
    plan.split_compilation_advisories = split_compilation_advisories;
    plan.playlists = playlists;
    plan.summary = summary;

    Ok(plan)
}

/// Renders a valid, commented starter `overrides.toml` file pre-populated with
/// missing-tag files (separated into unsorted vs. placed), non-identical collisions,
/// and actionable ambiguous playlist `Video ID`s.
pub fn render_starter_overrides(plan: &MigrationPlan) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Starter overrides.toml generated by `music_organizer plan`"
    );
    let _ = writeln!(
        out,
        "# Uncomment and edit entries below, then re-run `music_organizer plan --overrides overrides.toml`."
    );
    let _ = writeln!(out, "schema_version = 1\n");

    // 1. Metadata overrides for missing-tag tracks (high-priority unsorted first, then placed)
    let (unsorted_records, placed_records): (Vec<_>, Vec<_>) = plan
        .missing_tag_records
        .iter()
        .partition(|rec| rec.routed_to_unsorted);

    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------"
    );
    let _ = writeln!(
        out,
        "# Metadata Overrides — Unsorted Tracks (Missing Artist or Album)"
    );
    let _ = writeln!(
        out,
        "# (guides placement without modifying audio file bytes)"
    );
    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------\n"
    );
    if unsorted_records.is_empty() {
        let _ = writeln!(out, "# No tracks routed to unsorted.\n");
    } else {
        for rec in unsorted_records {
            render_metadata_override_entry(&mut out, rec);
        }
    }

    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------"
    );
    let _ = writeln!(
        out,
        "# Metadata Overrides — Placed Tracks (Optional Track Number / Title Refinements)"
    );
    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------\n"
    );
    if placed_records.is_empty() {
        let _ = writeln!(out, "# No placed tracks with incomplete embedded tags.\n");
    } else {
        for rec in placed_records {
            render_metadata_override_entry(&mut out, rec);
        }
    }

    // 2. Collision overrides
    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------"
    );
    let _ = writeln!(
        out,
        "# Collision Overrides (resolution = \"select_winner\" | \"keep_both\")"
    );
    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------\n"
    );
    if plan.collisions.is_empty() {
        let _ = writeln!(out, "# No non-identical collisions detected.\n");
    } else {
        for col in &plan.collisions {
            let _ = writeln!(
                out,
                "# Collision {} ({:?}) -> {}",
                col.collision_id,
                col.reason,
                sanitize_toml_comment(col.target_rel_path.as_str())
            );
            let _ = writeln!(
                out,
                "#   Winner: {} ({}, {:?} kbps) hash={}",
                sanitize_toml_comment(&col.winner.source_path.display().to_string()),
                col.winner.properties.format,
                col.winner.properties.bitrate_kbps,
                col.winner.content_hash
            );
            for loser in &col.losers {
                let _ = writeln!(
                    out,
                    "#   Loser:  {} ({}, {:?} kbps) hash={}",
                    sanitize_toml_comment(&loser.source_path.display().to_string()),
                    loser.properties.format,
                    loser.properties.bitrate_kbps,
                    loser.content_hash
                );
            }
            let _ = writeln!(out, "# [[collision_overrides]]");
            let _ = writeln!(out, "# collision_id = \"{}\"", col.collision_id);
            let _ = writeln!(out, "# resolution = \"select_winner\"");
            let _ = writeln!(out, "# winner_hash = \"{}\"\n", col.winner.content_hash);
        }
    }

    // 3. Playlist overrides (actionable ambiguous matches only; streaming-only unresolved IDs omitted)
    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------"
    );
    let _ = writeln!(
        out,
        "# Playlist Overrides (map Video ID to target_rel_path)"
    );
    let _ = writeln!(
        out,
        "# ---------------------------------------------------------------------------\n"
    );
    let mut unresolved: BTreeSet<&VideoId> = BTreeSet::new();
    let mut ambiguous: BTreeMap<&VideoId, Vec<&RelativePath>> = BTreeMap::new();
    for pl in &plan.playlists {
        for vid in &pl.unresolved_video_ids {
            unresolved.insert(vid);
        }
        for amb in &pl.ambiguous_entries {
            let entry = ambiguous.entry(&amb.video_id).or_default();
            for cand in &amb.candidate_targets {
                if !entry.contains(&cand) {
                    entry.push(cand);
                }
            }
        }
    }

    if ambiguous.is_empty() {
        let _ = writeln!(out, "# No ambiguous playlist matches detected.\n");
    } else {
        for (vid, candidates) in ambiguous {
            let _ = writeln!(
                out,
                "# Ambiguous Video ID '{}' candidates:",
                sanitize_toml_comment(vid.as_str())
            );
            for cand in &candidates {
                let _ = writeln!(out, "#   - {}", sanitize_toml_comment(cand.as_str()));
            }
            let suggested = candidates
                .first()
                .map(|c| c.as_str())
                .unwrap_or("Artist/Album/01 - Song.mp3");
            let _ = writeln!(out, "# [[playlist_overrides]]");
            let _ = writeln!(out, "# video_id = {}", toml_quote(vid.as_str()));
            let _ = writeln!(out, "# target_rel_path = {}\n", toml_quote(suggested));
        }
    }

    if !unresolved.is_empty() {
        let _ = writeln!(
            out,
            "# Note: {} distinct unresolved Video ID(s) (streaming-only tracks) omitted; see plan.json to map one manually.\n",
            unresolved.len()
        );
    }

    // 4. Exclusions
    let _ = writeln!(out, "[exclusions]");
    let _ = writeln!(out, "content_hashes = []");
    let _ = writeln!(out, "playlist_names = []");

    out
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

fn is_unsorted_or_playlists_dir(
    dir: &RelativePath,
    unsorted_dir_folded: &CaseFoldedPath,
    playlists_dir_folded: &CaseFoldedPath,
) -> bool {
    dir.components().next().is_some_and(|first| {
        let folded = CaseFoldedPath::from_str_segment(first);
        folded == *unsorted_dir_folded || folded == *playlists_dir_folded
    })
}

fn is_album_directory_item(
    item: &DeduplicatedAudio<'_>,
    unsorted_dir_folded: &CaseFoldedPath,
    playlists_dir_folded: &CaseFoldedPath,
) -> bool {
    if item.routed_to_unsorted {
        return false;
    }
    let Some(ref dir) = item.resolved_dest_dir else {
        return false;
    };
    if is_unsorted_or_playlists_dir(dir, unsorted_dir_folded, playlists_dir_folded) {
        return false;
    }
    dir.components().count() == 2
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

/// Resolves effective tags in strict precedence order:
/// `overrides.toml` > embedded audio tags > `CompanionCsv` fallback (when `use_takeout_csv` is enabled).
///
/// Applies `overrides.toml` on top of `embedded` first, then fills only still-missing fields
/// from `CompanionCsv` so `ovr.album_artist` behaves symmetrically with `embedded.album_artist`.
/// Returns `(effective_tags, csv_applied)` where `csv_applied` is `true` iff at least one
/// field was filled from `CompanionCsv`.
fn resolve_effective_tags(
    embedded: &AudioTags,
    inferred: &InferredSuggestions,
    use_takeout_csv: bool,
    ovr: Option<&MetadataOverride>,
) -> (AudioTags, bool) {
    let mut effective = embedded.clone();

    if let Some(ovr) = ovr {
        if let Some(v) = non_empty(ovr.album_artist.as_deref()) {
            effective.album_artist = Some(v.to_string());
        }
        if let Some(v) = non_empty(ovr.artist.as_deref()) {
            effective.artist = Some(v.to_string());
        }
        if let Some(v) = non_empty(ovr.album.as_deref()) {
            effective.album = Some(v.to_string());
        }
        if let Some(v) = non_empty(ovr.title.as_deref()) {
            effective.title = Some(v.to_string());
        }
        if let Some(v) = ovr.track_number {
            effective.track_number = Some(v);
        }
        if let Some(v) = ovr.disc_number {
            effective.disc_number = Some(v);
        }
        if let Some(v) = ovr.is_compilation {
            effective.is_compilation = v;
        }
    }

    let mut csv_applied = false;
    if use_takeout_csv {
        if !effective.has_embedded_artist()
            && let Some(ref field) = inferred.artist
            && field.source == InferenceSource::CompanionCsv
            && let Some(val) = non_empty(Some(field.value.as_str()))
        {
            effective.artist = Some(val.to_string());
            csv_applied = true;
        }
        if non_empty(effective.album.as_deref()).is_none()
            && let Some(ref field) = inferred.album
            && field.source == InferenceSource::CompanionCsv
            && let Some(val) = non_empty(Some(field.value.as_str()))
        {
            effective.album = Some(val.to_string());
            csv_applied = true;
        }
        if non_empty(effective.title.as_deref()).is_none()
            && let Some(ref field) = inferred.title
            && field.source == InferenceSource::CompanionCsv
            && let Some(val) = non_empty(Some(field.value.as_str()))
        {
            effective.title = Some(val.to_string());
            csv_applied = true;
        }
    }

    (effective, csv_applied)
}

fn format_track_stem(
    tags: &AudioTags,
    original_filename: &str,
    is_multi_disc: bool,
    track_width: usize,
) -> String {
    if let Some(title) = non_empty(tags.title.as_deref()) {
        if let Some(track) = tags.track_number {
            if is_multi_disc {
                let disc = tags.disc_number.map(|d| d.get()).unwrap_or(1);
                format!(
                    "{disc}-{:0width$} - {title}",
                    track.get(),
                    width = track_width
                )
            } else {
                format!("{:0width$} - {title}", track.get(), width = track_width)
            }
        } else {
            title.to_string()
        }
    } else {
        inference::strip_audio_extension(original_filename)
            .trim()
            .to_string()
    }
}

fn detect_split_compilations(
    items: &[DeduplicatedAudio<'_>],
    include_root_prefix: bool,
) -> Vec<SplitCompilationAdvisory> {
    let mut by_folder: BTreeMap<(&SourceRootId, RelativePath), (BTreeSet<String>, usize)> =
        BTreeMap::new();

    for item in items {
        if item.already_in_target
            || item.routed_to_unsorted
            || item.role != SourceRole::ExistingLibrary
            || item.effective_tags.is_compilation
            || non_empty(item.effective_tags.album_artist.as_deref()).is_some()
        {
            continue;
        }
        let Some(parent_rel) = item.record.rel_path.parent() else {
            continue;
        };
        let Some(artist_seg) = item
            .resolved_dest_dir
            .as_ref()
            .and_then(|d| d.components().next())
        else {
            continue;
        };
        let entry = by_folder
            .entry((&item.record.root_id, parent_rel))
            .or_default();
        entry.0.insert(artist_seg.to_string());
        entry.1 += 1;
    }

    let mut advisories: Vec<SplitCompilationAdvisory> = by_folder
        .into_iter()
        .filter(|(_, (artists, _))| artists.len() >= 2)
        .map(|((root_id, parent_rel), (artists, track_count))| {
            let label = if include_root_prefix {
                format!("{root_id}:{}", parent_rel.as_str())
            } else {
                parent_rel.as_str().to_string()
            };
            SplitCompilationAdvisory {
                source_album_folder: label,
                resolved_artists: artists.into_iter().collect(),
                track_count,
            }
        })
        .collect();
    advisories.sort_by(|a, b| a.source_album_folder.cmp(&b.source_album_folder));
    advisories
}

/// Quality score ordered so `Lossless > Lossy`; lossy formats prioritize
/// bitrate, whereas lossless formats prioritize sample rate and bit depth
/// (per `docs/PRD.md` §5.2.3).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum QualityScore {
    Lossy {
        bitrate_kbps: u32,
        sample_rate_hz: u32,
        bit_depth: u8,
    },
    Lossless {
        sample_rate_hz: u32,
        bit_depth: u8,
        bitrate_kbps: u32,
    },
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct CollisionRankKey {
    quality: QualityScore,
    role: SourceRole,
    populated_core_tags: usize,
    lex_order: Reverse<(SourceRootId, RelativePath)>,
}

fn collision_rank_key(item: &DeduplicatedAudio<'_>) -> CollisionRankKey {
    let props: &AudioProperties = &item.record.properties;
    let bitrate_kbps = props.bitrate_kbps.unwrap_or(0);
    let sample_rate_hz = props.sample_rate_hz.unwrap_or(0);
    let bit_depth = props.bit_depth.unwrap_or(0);
    let quality = match props.format.quality_tier() {
        QualityTier::Lossy => QualityScore::Lossy {
            bitrate_kbps,
            sample_rate_hz,
            bit_depth,
        },
        QualityTier::Lossless => QualityScore::Lossless {
            sample_rate_hz,
            bit_depth,
            bitrate_kbps,
        },
    };
    CollisionRankKey {
        quality,
        role: item.role,
        populated_core_tags: item.record.tags.populated_core_tag_count(),
        lex_order: Reverse((item.record.root_id.clone(), item.record.rel_path.clone())),
    }
}

fn is_strict_quality_upgrade(
    winner: &DeduplicatedAudio<'_>,
    loser: &DeduplicatedAudio<'_>,
) -> bool {
    collision_rank_key(winner).quality > collision_rank_key(loser).quality
}

fn to_collision_candidate(item: &DeduplicatedAudio<'_>) -> CollisionCandidate {
    CollisionCandidate {
        root_id: item.record.root_id.clone(),
        role: item.role,
        source_path: item.source_path.clone(),
        content_hash: item.record.content_hash,
        properties: item.record.properties.clone(),
        tags: item.record.tags.clone(),
        original_target_rel: item.target_rel_path.clone(),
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

fn allocate_unique_file_path(
    dest_dir: Option<&RelativePath>,
    stem: &str,
    ext: &str,
    reserved_paths: &mut BTreeSet<CaseFoldedPath>,
) -> RelativePath {
    let base_segments: Vec<String> = dest_dir
        .map(|d| d.components().map(str::to_string).collect())
        .unwrap_or_default();

    let first_name = sanitize_filename(stem, ext);
    let mut first_segs = base_segments.clone();
    first_segs.push(first_name);
    let first_rel = RelativePath::from_validated_segments(first_segs);
    if reserved_paths.insert(CaseFoldedPath::from_relative_path(&first_rel)) {
        return first_rel;
    }

    let mut suffix = 2u32;
    loop {
        let name = sanitize_filename_with_suffix(stem, &format!(" ({suffix})"), ext);
        let mut segs = base_segments.clone();
        segs.push(name);
        let rel = RelativePath::from_validated_segments(segs);
        if reserved_paths.insert(CaseFoldedPath::from_relative_path(&rel)) {
            return rel;
        }
        suffix += 1;
    }
}

fn render_metadata_override_entry(out: &mut String, rec: &MissingTagRecord) {
    let _ = writeln!(
        out,
        "# Source: {}",
        sanitize_toml_comment(&rec.source_path.display().to_string())
    );
    let _ = writeln!(
        out,
        "# Planned target: {}",
        sanitize_toml_comment(rec.planned_target_rel.as_str())
    );
    let _ = writeln!(out, "# [[metadata_overrides]]");
    let _ = writeln!(out, "# content_hash = \"{}\"", rec.content_hash);

    if let Some(ref artist) = rec.inferred_suggestions.artist {
        let _ = writeln!(
            out,
            "# artist = {} # inferred ({:?})",
            toml_quote(&artist.value),
            artist.source
        );
    } else if let Some(ref existing) = rec.existing_tags.artist {
        let _ = writeln!(out, "# artist = {}", toml_quote(existing));
    } else {
        let _ = writeln!(out, "# artist = \"\"");
    }

    if let Some(ref album) = rec.inferred_suggestions.album {
        let _ = writeln!(
            out,
            "# album = {} # inferred ({:?})",
            toml_quote(&album.value),
            album.source
        );
    } else if let Some(ref existing) = rec.existing_tags.album {
        let _ = writeln!(out, "# album = {}", toml_quote(existing));
    } else {
        let _ = writeln!(out, "# album = \"\"");
    }

    if let Some(ref title) = rec.inferred_suggestions.title {
        let _ = writeln!(
            out,
            "# title = {} # inferred ({:?})",
            toml_quote(&title.value),
            title.source
        );
    } else if let Some(ref existing) = rec.existing_tags.title {
        let _ = writeln!(out, "# title = {}", toml_quote(existing));
    }

    if let Some(ref track) = rec.inferred_suggestions.track_number {
        let _ = writeln!(
            out,
            "# track_number = {} # inferred ({:?})",
            track.value, track.source
        );
    } else if let Some(existing) = rec.existing_tags.track_number {
        let _ = writeln!(out, "# track_number = {existing}");
    }

    if let Some(ref disc) = rec.inferred_suggestions.disc_number {
        let _ = writeln!(
            out,
            "# disc_number = {} # inferred ({:?})",
            disc.value, disc.source
        );
    }
    let _ = writeln!(out);
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn sanitize_toml_comment(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::audio::{AudioFormat, AudioProperties, AudioTags, DiscNumber, TrackNumber};
    use crate::domain::ids::{RelativePath, VideoId};
    use crate::domain::overrides::{
        CollisionOverride, CollisionResolution, ExclusionsConfig, MetadataOverride,
    };
    use crate::domain::plan::{CollisionReason, CopyKind};
    use crate::domain::playlist::{PlaylistEntry, PlaylistRecord, TakeoutMetadataEntry};
    use crate::domain::source::{AlbumArtRecord, AudioFileRecord, SourceRole, SourceRoot};
    use crate::domain::time::TrackDuration;

    fn hash_of(seed: &str) -> ContentHash {
        ContentHash::from_blake3(blake3::hash(seed.as_bytes()))
    }

    fn base_catalog() -> AnalysisCatalog {
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let mut catalog = AnalysisCatalog::new(ts);
        catalog.roots = vec![
            SourceRoot {
                id: SourceRootId::new("takeout-1").unwrap(),
                role: SourceRole::TakeoutExport,
                root_path: PathBuf::from("/src/takeout1"),
            },
            SourceRoot {
                id: SourceRootId::new("existing-1").unwrap(),
                role: SourceRole::ExistingLibrary,
                root_path: PathBuf::from("/src/existing1"),
            },
            SourceRoot {
                id: SourceRootId::new("target").unwrap(),
                role: SourceRole::ExistingUnifiedTarget,
                root_path: PathBuf::from("/dst/unified"),
            },
        ];
        catalog
    }

    fn make_audio(
        root: &str,
        rel: &str,
        seed: &str,
        format: AudioFormat,
        bitrate_kbps: Option<u32>,
        tags: AudioTags,
    ) -> AudioFileRecord {
        let rel_path = RelativePath::new(rel).unwrap();
        let parent_folder_name = rel_path
            .parent()
            .and_then(|p| p.file_name().map(str::to_string));
        let original_filename = rel_path.file_name().unwrap().to_string();
        AudioFileRecord {
            root_id: SourceRootId::new(root).unwrap(),
            rel_path,
            size_bytes: 4096,
            content_hash: hash_of(seed),
            properties: AudioProperties {
                format,
                bitrate_kbps,
                sample_rate_hz: Some(44_100),
                bit_depth: if format == AudioFormat::Flac || format == AudioFormat::Wav {
                    Some(16)
                } else {
                    None
                },
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            tags,
            parent_folder_name,
            original_filename,
        }
    }

    fn default_test_options() -> PlanOptions {
        PlanOptions {
            target_root: PathBuf::from("/dst/unified"),
            unsorted_dir: "_Unsorted".to_string(),
            use_takeout_csv: false,
            allow_quality_upgrades: false,
            created_at: Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap(),
        }
    }

    #[test]
    fn build_migration_plan_deduplicates_exact_hashes_and_skips_already_in_target() {
        let mut catalog = base_catalog();
        let tags = AudioTags {
            artist: Some("Pink Floyd".into()),
            album: Some("Animals".into()),
            title: Some("Dogs".into()),
            track_number: Some(TrackNumber::new(2).unwrap()),
            ..AudioTags::default()
        };

        catalog.audio_files.push(make_audio(
            "takeout-1",
            "uploads/dogs.mp3",
            "dogs-bytes",
            AudioFormat::Mp3,
            Some(320),
            tags.clone(),
        ));
        catalog.audio_files.push(make_audio(
            "existing-1",
            "Animals/02 - Dogs.mp3",
            "dogs-bytes",
            AudioFormat::Mp3,
            Some(320),
            tags,
        ));

        let pigs_tags = AudioTags {
            artist: Some("Pink Floyd".into()),
            album: Some("Animals".into()),
            title: Some("Pigs".into()),
            track_number: Some(TrackNumber::new(3).unwrap()),
            ..AudioTags::default()
        };
        catalog.audio_files.push(make_audio(
            "takeout-1",
            "uploads/pigs.mp3",
            "pigs-bytes",
            AudioFormat::Mp3,
            Some(320),
            pigs_tags.clone(),
        ));
        catalog.audio_files.push(make_audio(
            "target",
            "Pink Floyd/Animals/03 - Pigs.mp3",
            "pigs-bytes",
            AudioFormat::Mp3,
            Some(320),
            pigs_tags,
        ));

        let plan = build_migration_plan(
            &catalog,
            &OverridesConfig::default(),
            default_test_options(),
        )
        .expect("build plan");

        assert_eq!(plan.copy_operations.len(), 1);
        assert_eq!(
            plan.copy_operations[0].source_path,
            PathBuf::from("/src/existing1/Animals/02 - Dogs.mp3")
        );
        assert_eq!(
            plan.copy_operations[0].target_rel_path.as_str(),
            "Pink Floyd/Animals/02 - Dogs.mp3"
        );
        assert_eq!(plan.skipped_exact_duplicates.len(), 1);
        assert_eq!(plan.skipped_exact_duplicates[0].skipped_sources.len(), 1);
        assert_eq!(plan.already_in_target.len(), 1);
        assert_eq!(
            plan.already_in_target[0].target_rel_path.as_str(),
            "Pink Floyd/Animals/03 - Pigs.mp3"
        );
    }

    #[test]
    fn build_migration_plan_ranks_cross_format_collisions_and_honors_overrides() {
        let mut catalog = base_catalog();
        let tags = AudioTags {
            artist: Some("Pink Floyd".into()),
            album: Some("Wish You Were Here".into()),
            title: Some("Shine On".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            ..AudioTags::default()
        };
        let mp3 = make_audio(
            "existing-1",
            "WYWH/01.mp3",
            "mp3-bytes",
            AudioFormat::Mp3,
            Some(320),
            tags.clone(),
        );
        let flac = make_audio(
            "takeout-1",
            "uploads/01.flac",
            "flac-bytes",
            AudioFormat::Flac,
            Some(950),
            tags,
        );
        let mp3_hash = mp3.content_hash;
        let flac_hash = flac.content_hash;
        catalog.audio_files.push(mp3);
        catalog.audio_files.push(flac);

        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();

        let plan_default = build_migration_plan(
            &catalog,
            &OverridesConfig::default(),
            PlanOptions {
                created_at: ts,
                ..default_test_options()
            },
        )
        .expect("default plan");
        assert_eq!(plan_default.collisions.len(), 1);
        assert_eq!(
            plan_default.collisions[0].reason,
            CollisionReason::CrossFormatTrack
        );
        assert_eq!(plan_default.collisions[0].winner.content_hash, flac_hash);
        assert_eq!(plan_default.copy_operations.len(), 1);
        assert_eq!(plan_default.copy_operations[0].source_hash, flac_hash);

        let col_id = plan_default.collisions[0].collision_id.clone();

        let mut ovr_select = OverridesConfig::default();
        ovr_select.collision_overrides.push(CollisionOverride {
            collision_id: col_id.clone(),
            resolution: CollisionResolution::SelectWinner,
            winner_hash: Some(mp3_hash),
        });
        let plan_select = build_migration_plan(
            &catalog,
            &ovr_select,
            PlanOptions {
                created_at: ts,
                ..default_test_options()
            },
        )
        .expect("select_winner plan");
        assert!(plan_select.collisions[0].overridden);
        assert_eq!(plan_select.collisions[0].winner.content_hash, mp3_hash);
        assert_eq!(plan_select.copy_operations.len(), 1);
        assert_eq!(plan_select.copy_operations[0].source_hash, mp3_hash);

        let mut ovr_keep = OverridesConfig::default();
        ovr_keep.collision_overrides.push(CollisionOverride {
            collision_id: col_id,
            resolution: CollisionResolution::KeepBoth,
            winner_hash: None,
        });
        let plan_keep = build_migration_plan(
            &catalog,
            &ovr_keep,
            PlanOptions {
                created_at: ts,
                ..default_test_options()
            },
        )
        .expect("keep_both plan");
        assert!(plan_keep.collisions[0].keep_both);
        assert_eq!(plan_keep.copy_operations.len(), 2);
    }

    #[test]
    fn build_migration_plan_formats_multidisc_unsorted_overrides_art_and_advisories() {
        let mut catalog = base_catalog();

        catalog.audio_files.push(make_audio(
            "existing-1",
            "The Wall/d1t1.mp3",
            "wall-1-1",
            AudioFormat::Mp3,
            Some(320),
            AudioTags {
                album_artist: Some("Pink Floyd".into()),
                artist: Some("Pink Floyd".into()),
                album: Some("The Wall".into()),
                title: Some("In the Flesh?".into()),
                track_number: Some(TrackNumber::new(1).unwrap()),
                disc_number: Some(DiscNumber::new(1).unwrap()),
                total_discs: Some(2),
                is_compilation: false,
            },
        ));
        catalog.audio_files.push(make_audio(
            "existing-1",
            "The Wall/d2t1.mp3",
            "wall-2-1",
            AudioFormat::Mp3,
            Some(320),
            AudioTags {
                album_artist: Some("Pink Floyd".into()),
                artist: Some("Pink Floyd".into()),
                album: Some("The Wall".into()),
                title: Some("Hey You".into()),
                track_number: Some(TrackNumber::new(1).unwrap()),
                disc_number: Some(DiscNumber::new(2).unwrap()),
                total_discs: Some(2),
                is_compilation: false,
            },
        ));
        catalog.album_art.push(AlbumArtRecord {
            root_id: SourceRootId::new("existing-1").unwrap(),
            rel_path: RelativePath::new("The Wall/cover.jpg").unwrap(),
            album_folder_rel: Some(RelativePath::new("The Wall").unwrap()),
            size_bytes: 500,
            content_hash: hash_of("wall-cover"),
            extension: "jpg".into(),
        });
        // Stray image inside flat Takeout uploads folder must NOT be copied into albums
        catalog.album_art.push(AlbumArtRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("uploads/stray.png").unwrap(),
            album_folder_rel: Some(RelativePath::new("uploads").unwrap()),
            size_bytes: 200,
            content_hash: hash_of("takeout-stray"),
            extension: "png".into(),
        });

        catalog.audio_files.push(make_audio(
            "existing-1",
            "Soundtrack/01.mp3",
            "ost-1",
            AudioFormat::Mp3,
            Some(256),
            AudioTags {
                artist: Some("Artist One".into()),
                album: Some("Movie OST".into()),
                title: Some("Opening".into()),
                track_number: Some(TrackNumber::new(1).unwrap()),
                ..AudioTags::default()
            },
        ));
        catalog.audio_files.push(make_audio(
            "existing-1",
            "Soundtrack/02.mp3",
            "ost-2",
            AudioFormat::Mp3,
            Some(256),
            AudioTags {
                artist: Some("Artist Two".into()),
                album: Some("Movie OST".into()),
                title: Some("Credits".into()),
                track_number: Some(TrackNumber::new(2).unwrap()),
                ..AudioTags::default()
            },
        ));

        let untagged = make_audio(
            "takeout-1",
            "uploads/8th Notes.mp3",
            "untagged-1",
            AudioFormat::Mp3,
            Some(192),
            AudioTags::default(),
        );
        let overridden = make_audio(
            "takeout-1",
            "uploads/A Lot Of Nothing_ IX.mp3",
            "overridden-1",
            AudioFormat::Mp3,
            Some(192),
            AudioTags::default(),
        );
        let overridden_hash = overridden.content_hash;
        let excluded = make_audio(
            "takeout-1",
            "uploads/skip_me.mp3",
            "excluded-1",
            AudioFormat::Mp3,
            Some(192),
            AudioTags::default(),
        );
        let excluded_hash = excluded.content_hash;
        catalog.audio_files.push(untagged);
        catalog.audio_files.push(overridden);
        catalog.audio_files.push(excluded);

        catalog.takeout_metadata.push(TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("8th Notes".into()),
            album: Some("Harmonica 1 FastTrack".into()),
            artists: vec!["Blake Neely".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        });

        catalog.playlists.push(PlaylistRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("playlists/Mix.csv").unwrap(),
            playlist_name: "Mix".into(),
            entries: vec![PlaylistEntry {
                video_id: VideoId::new("unknownVid").unwrap(),
                added_at: None,
            }],
        });

        let overrides = OverridesConfig {
            metadata_overrides: vec![MetadataOverride {
                content_hash: overridden_hash,
                album_artist: None,
                artist: Some("Coheed & Cambria".into()),
                album: Some("In Keeping Secrets: 3".into()),
                title: Some("A Lot Of Nothing: IX".into()),
                track_number: Some(TrackNumber::new(1).unwrap()),
                disc_number: None,
                is_compilation: None,
            }],
            exclusions: ExclusionsConfig {
                content_hashes: vec![excluded_hash],
                playlist_names: Vec::new(),
            },
            ..OverridesConfig::default()
        };

        let plan =
            build_migration_plan(&catalog, &overrides, default_test_options()).expect("build plan");

        let targets: Vec<&str> = plan
            .copy_operations
            .iter()
            .map(|op| op.target_rel_path.as_str())
            .collect();

        assert!(targets.contains(&"Pink Floyd/The Wall/1-01 - In the Flesh_.mp3"));
        assert!(targets.contains(&"Pink Floyd/The Wall/2-01 - Hey You.mp3"));
        assert!(targets.contains(&"Pink Floyd/The Wall/cover.jpg"));
        assert!(!targets.iter().any(|t| t.contains("stray.png")));
        assert!(
            targets
                .contains(&"Coheed & Cambria/In Keeping Secrets_ 3/01 - A Lot Of Nothing_ IX.mp3")
        );
        assert!(targets.contains(&"_Unsorted/8th Notes.mp3"));
        assert!(!targets.iter().any(|t| t.contains("skip_me")));

        let cover_op = plan
            .copy_operations
            .iter()
            .find(|op| op.target_rel_path.as_str() == "Pink Floyd/The Wall/cover.jpg")
            .expect("cover art op");
        assert_eq!(cover_op.kind, CopyKind::AlbumArt);

        assert_eq!(plan.split_compilation_advisories.len(), 1);
        assert_eq!(
            plan.split_compilation_advisories[0].source_album_folder,
            "Soundtrack"
        );

        assert_eq!(plan.missing_tag_records.len(), 2);
        let starter_toml = render_starter_overrides(&plan);
        assert!(
            OverridesConfig::from_toml_str(&starter_toml).is_ok(),
            "generated starter overrides.toml must parse cleanly:\n{starter_toml}"
        );
        assert!(starter_toml.contains("Blake Neely"));
        assert_eq!(plan.playlists[0].unresolved_video_ids.len(), 1);
        assert_eq!(
            plan.playlists[0].unresolved_video_ids[0].as_str(),
            "unknownVid"
        );
        assert!(!starter_toml.contains("unknownVid"));
        assert!(starter_toml.contains("1 distinct unresolved Video ID(s)"));
    }

    #[test]
    fn keep_both_avoids_overlong_loop_existing_target_overwrite_and_single_item_collision() {
        let mut catalog = base_catalog();
        let long_title = "S".repeat(220);
        let tags_a = AudioTags {
            artist: Some("Band".into()),
            album: Some("Album".into()),
            title: Some("Song".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            ..AudioTags::default()
        };
        let tags_song2 = AudioTags {
            artist: Some("Band".into()),
            album: Some("Album".into()),
            title: Some("Song (2)".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            ..AudioTags::default()
        };
        let tags_long = AudioTags {
            artist: Some("Band".into()),
            album: Some("Album".into()),
            title: Some(long_title),
            track_number: Some(TrackNumber::new(2).unwrap()),
            ..AudioTags::default()
        };

        // 1. Existing target file (128 kbps) colliding with higher-bitrate new file (320 kbps)
        //    + a separate track literally titled "Song (2)" -> keep_both must skip (2) and pick (3)!
        let target_song = make_audio(
            "target",
            "Band/Album/01 - Song.mp3",
            "song-target-128",
            AudioFormat::Mp3,
            Some(128),
            tags_a.clone(),
        );
        let new_song = make_audio(
            "takeout-1",
            "uploads/song.mp3",
            "song-new-320",
            AudioFormat::Mp3,
            Some(320),
            tags_a,
        );
        let literal_song_2 = make_audio(
            "takeout-1",
            "uploads/song2.mp3",
            "song-literal-2",
            AudioFormat::Mp3,
            Some(320),
            tags_song2,
        );
        // 2. Two colliding 220-byte titles under keep_both must terminate with distinct paths
        let long_1 = make_audio(
            "takeout-1",
            "uploads/long1.mp3",
            "long-1",
            AudioFormat::Mp3,
            Some(320),
            tags_long.clone(),
        );
        let long_2 = make_audio(
            "existing-1",
            "Album/long2.mp3",
            "long-2",
            AudioFormat::Mp3,
            Some(192),
            tags_long,
        );

        let col_song_id =
            CollisionId::from_hashes(&[target_song.content_hash, new_song.content_hash]).unwrap();
        let col_long_id =
            CollisionId::from_hashes(&[long_1.content_hash, long_2.content_hash]).unwrap();

        catalog.audio_files = vec![target_song, new_song, literal_song_2, long_1, long_2];

        let overrides = OverridesConfig {
            collision_overrides: vec![
                CollisionOverride {
                    collision_id: col_song_id,
                    resolution: CollisionResolution::KeepBoth,
                    winner_hash: None,
                },
                CollisionOverride {
                    collision_id: col_long_id,
                    resolution: CollisionResolution::KeepBoth,
                    winner_hash: None,
                },
            ],
            ..OverridesConfig::default()
        };

        let plan = build_migration_plan(&catalog, &overrides, default_test_options())
            .expect("plan with keep_both succeeds");

        // All copy_operations must have strictly unique case-folded target paths
        let folded_targets: BTreeSet<CaseFoldedPath> = plan
            .copy_operations
            .iter()
            .map(|op| CaseFoldedPath::from_relative_path(&op.target_rel_path))
            .collect();
        assert_eq!(folded_targets.len(), plan.copy_operations.len());

        // Must NOT overwrite on-disk Band/Album/01 - Song.mp3, and must NOT collide with literal Song (2)
        let targets: Vec<&str> = plan
            .copy_operations
            .iter()
            .map(|op| op.target_rel_path.as_str())
            .collect();
        assert!(!targets.contains(&"Band/Album/01 - Song.mp3"));
        assert!(targets.contains(&"Band/Album/01 - Song (2).mp3"));
        assert!(targets.contains(&"Band/Album/01 - Song (3).mp3"));
        assert!(
            targets
                .iter()
                .any(|t| t.ends_with(" (2).mp3") && t.contains("02 - SSS"))
        );
    }

    #[test]
    fn incremental_unsorted_collision_lossless_ranking_art_preservation_and_newline_comments() {
        let mut catalog = base_catalog();

        // 1. Existing target file in _Unsorted collides SamePath with new untagged file
        catalog.audio_files.push(make_audio(
            "target",
            "_Unsorted/foo.mp3",
            "unsorted-existing",
            AudioFormat::Mp3,
            Some(192),
            AudioTags::default(),
        ));
        catalog.audio_files.push(make_audio(
            "takeout-1",
            "uploads/foo.mp3",
            "unsorted-new",
            AudioFormat::Mp3,
            Some(128),
            AudioTags::default(),
        ));

        // 2. Lossless ranking: 24-bit/48kHz FLAC (900 kbps) beats 16-bit/44.1kHz WAV (1411 kbps)
        //    AND ExistingLibrary cover.jpg is STILL copied even though Takeout FLAC won!
        let hires_tags = AudioTags {
            artist: Some("HiRes Band".into()),
            album: Some("HiRes Album".into()),
            title: Some("Crystal".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            ..AudioTags::default()
        };
        let mut hires_flac = make_audio(
            "takeout-1",
            "uploads/crystal.flac",
            "crystal-flac-24-48",
            AudioFormat::Flac,
            Some(900),
            hires_tags.clone(),
        );
        hires_flac.properties.sample_rate_hz = Some(48_000);
        hires_flac.properties.bit_depth = Some(24);

        let wav_16_44 = make_audio(
            "existing-1",
            "HiRes Album/01.wav",
            "crystal-wav-16-44",
            AudioFormat::Wav,
            Some(1411),
            hires_tags,
        );
        let hires_flac_hash = hires_flac.content_hash;
        catalog.audio_files.push(hires_flac);
        catalog.audio_files.push(wav_16_44);
        catalog.album_art.push(AlbumArtRecord {
            root_id: SourceRootId::new("existing-1").unwrap(),
            rel_path: RelativePath::new("HiRes Album/cover.jpg").unwrap(),
            album_folder_rel: Some(RelativePath::new("HiRes Album").unwrap()),
            size_bytes: 300,
            content_hash: hash_of("hires-cover"),
            extension: "jpg".into(),
        });

        // 3. Newline in source path must not break generated starter overrides.toml
        catalog.audio_files.push(make_audio(
            "takeout-1",
            "uploads/bad\nname.mp3",
            "newline-file",
            AudioFormat::Mp3,
            Some(128),
            AudioTags::default(),
        ));

        let plan = build_migration_plan(
            &catalog,
            &OverridesConfig::default(),
            default_test_options(),
        )
        .expect("build plan");

        // _Unsorted/foo.mp3 collision detected and target file won (no overwriting copy op)
        assert!(plan.collisions.iter().any(|c| {
            c.reason == CollisionReason::SamePath
                && c.target_rel_path.as_str() == "_Unsorted/foo.mp3"
        }));
        assert!(
            !plan
                .copy_operations
                .iter()
                .any(|op| op.target_rel_path.as_str() == "_Unsorted/foo.mp3")
        );

        // 24-bit/48kHz FLAC beat 16-bit/44.1kHz WAV despite lower bitrate
        let hires_col = plan
            .collisions
            .iter()
            .find(|c| c.reason == CollisionReason::CrossFormatTrack)
            .expect("cross-format collision");
        assert_eq!(hires_col.winner.content_hash, hires_flac_hash);

        // ExistingLibrary cover.jpg preserved in HiRes Band/HiRes Album/cover.jpg
        assert!(plan.copy_operations.iter().any(|op| {
            op.kind == CopyKind::AlbumArt
                && op.target_rel_path.as_str() == "HiRes Band/HiRes Album/cover.jpg"
        }));

        // Starter overrides TOML remains syntactically valid despite newline in filename
        let starter = render_starter_overrides(&plan);
        assert!(
            OverridesConfig::from_toml_str(&starter).is_ok(),
            "starter TOML must remain valid:\n{starter}"
        );
    }

    #[test]
    fn build_migration_plan_rejects_invalid_unsorted_dir() {
        let catalog = base_catalog();
        for bad in ["", "...", "a/b", "Playlists"] {
            assert!(
                matches!(
                    build_migration_plan(
                        &catalog,
                        &OverridesConfig::default(),
                        PlanOptions {
                            unsorted_dir: bad.to_string(),
                            ..default_test_options()
                        },
                    ),
                    Err(PlanError::InvalidUnsortedDir { .. })
                ),
                "expected InvalidUnsortedDir for {bad:?}"
            );
        }
    }

    #[test]
    fn use_takeout_csv_applies_companion_fallback_respects_precedence_and_boosts_playlists() {
        let mut catalog = base_catalog();

        // 1. Tagless upload whose artist/album/title exist in Takeout CSV
        let csv_only = make_audio(
            "takeout-1",
            "uploads/A Lot Of Nothing_ IX.mp3",
            "coheed-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags::default(),
        );
        let csv_only_hash = csv_only.content_hash;
        catalog.audio_files.push(csv_only);

        // 2. Partial embedded tags: embedded artist must win over distinct CSV primary artist;
        //    CSV fills only missing album
        let partial = make_audio(
            "takeout-1",
            "uploads/Partial Song.mp3",
            "partial-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags {
                artist: Some("Embedded & Artist".into()),
                title: Some("Partial Song".into()),
                ..AudioTags::default()
            },
        );
        let partial_hash = partial.content_hash;
        catalog.audio_files.push(partial);

        // 3. Overrides precedence: overrides.toml setting album_artist/album/title (omitting artist)
        //    must beat CSV without leaking CSV artist or inflating csv_assisted
        let overridden = make_audio(
            "takeout-1",
            "uploads/Override Me.mp3",
            "override-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags::default(),
        );
        let overridden_hash = overridden.content_hash;
        catalog.audio_files.push(overridden);

        // 4. Filename-guessed artist with CSV album/title only: must NOT apply FilenamePattern artist
        let filename_guess = make_audio(
            "takeout-1",
            "uploads/(Black_Sheep) - This Or That.MP3.mp3",
            "blacksheep-bytes",
            AudioFormat::Mp3,
            Some(192),
            AudioTags::default(),
        );
        let filename_guess_hash = filename_guess.content_hash;
        catalog.audio_files.push(filename_guess);

        // 5. Partial override + CSV: override sets album only, CSV supplies artist & title
        let hybrid = make_audio(
            "takeout-1",
            "uploads/Hybrid Song.mp3",
            "hybrid-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags::default(),
        );
        let hybrid_hash = hybrid.content_hash;
        catalog.audio_files.push(hybrid);

        // 6. Higher-quality tagged FLAC colliding with loser_csv must NOT inflate csv_assisted_count
        let loser_csv = make_audio(
            "takeout-1",
            "uploads/Lose Collision.mp3",
            "loser-csv-bytes",
            AudioFormat::Mp3,
            Some(128),
            AudioTags::default(),
        );
        catalog.audio_files.push(loser_csv);
        let winner_flac = make_audio(
            "existing-1",
            "Loser Album/Lose Collision.flac",
            "winner-flac-bytes",
            AudioFormat::Flac,
            Some(950),
            AudioTags {
                artist: Some("Loser Band".into()),
                album: Some("Loser Album".into()),
                title: Some("Lose Collision".into()),
                ..AudioTags::default()
            },
        );
        catalog.audio_files.push(winner_flac);

        // 7. ExistingLibrary-only track with ParentFolder suggestion + matching streaming CSV title:
        //    must NOT apply ParentFolder or CompanionCsv auto-placement
        let existing_only = make_audio(
            "existing-1",
            "Folder Artist - Folder Album/Intro.mp3",
            "existing-only-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags::default(),
        );
        let existing_only_hash = existing_only.content_hash;
        catalog.audio_files.push(existing_only);

        // 8. Exact duplicate present in both ExistingLibrary and TakeoutExport:
        //    ExistingLibrary wins canonical copy, AND Takeout CSV fallback still applies!
        let shared_dup_existing = make_audio(
            "existing-1",
            "Shared Folder/Shared Track.mp3",
            "shared-dup-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags::default(),
        );
        let shared_dup_takeout = make_audio(
            "takeout-1",
            "uploads/Shared Track.mp3",
            "shared-dup-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags::default(),
        );
        let shared_dup_hash = shared_dup_existing.content_hash;
        catalog.audio_files.push(shared_dup_existing);
        catalog.audio_files.push(shared_dup_takeout);

        // 9. Compilation with embedded is_compilation = true and missing artist/album:
        //    CSV fills artist & album, effective_artist stays "Various Artists"
        let comp_track = make_audio(
            "takeout-1",
            "uploads/Comp Track.mp3",
            "comp-track-bytes",
            AudioFormat::Mp3,
            Some(256),
            AudioTags {
                is_compilation: true,
                title: Some("Comp Track".into()),
                ..AudioTags::default()
            },
        );
        let comp_track_hash = comp_track.content_hash;
        catalog.audio_files.push(comp_track);

        catalog.takeout_metadata = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music library songs.csv").unwrap(),
                video_id: Some(VideoId::new("vidCoheed").unwrap()),
                title: Some("A Lot Of Nothing: IX".into()),
                album: Some("In Keeping Secrets Of Silent Earth: 3".into()),
                artists: vec!["Coheed & Cambria".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Partial Song".into()),
                album: Some("CSV Album".into()),
                // Distinct primary artist + normalized secondary artist matching embedded hint
                artists: vec!["Other Primary".into(), "Embedded and Artist".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: Some(VideoId::new("vidOverride").unwrap()),
                title: Some("Override Me".into()),
                album: Some("CSV Override Album".into()),
                artists: vec!["CSV Override Artist".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("(Black_Sheep) - This Or That.MP3".into()),
                album: Some("Dracula Dossier".into()),
                artists: Vec::new(),
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Hybrid Song".into()),
                album: Some("CSV Hybrid Album".into()),
                artists: vec!["CSV Hybrid Artist".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Lose Collision".into()),
                album: Some("Loser Album".into()),
                artists: vec!["Loser Band".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music library songs.csv").unwrap(),
                video_id: None,
                title: Some("Intro".into()),
                album: Some("Unrelated Streaming Album".into()),
                artists: vec!["Unrelated Streaming Artist".into()],
                duration: None,
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Shared Track".into()),
                album: Some("Shared Album".into()),
                artists: vec!["Shared Artist".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Comp Track".into()),
                album: Some("OST Compilation".into()),
                artists: vec!["Guest Singer".into()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
        ];

        catalog.playlists.push(PlaylistRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("playlists/Prog.csv").unwrap(),
            playlist_name: "Prog".into(),
            entries: vec![
                PlaylistEntry {
                    video_id: VideoId::new("vidCoheed").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vidOverride").unwrap(),
                    added_at: None,
                },
            ],
        });

        let overrides = OverridesConfig {
            metadata_overrides: vec![
                MetadataOverride {
                    content_hash: overridden_hash,
                    album_artist: Some("Manual Album Artist".into()),
                    artist: None,
                    album: Some("Manual Album".into()),
                    title: Some("Manual Title".into()),
                    track_number: None,
                    disc_number: None,
                    is_compilation: None,
                },
                MetadataOverride {
                    content_hash: hybrid_hash,
                    album_artist: None,
                    artist: None,
                    album: Some("Manual Hybrid Album".into()),
                    title: None,
                    track_number: None,
                    disc_number: None,
                    is_compilation: None,
                },
            ],
            ..OverridesConfig::default()
        };

        // Default (use_takeout_csv = false): 8 tracks remain unsorted; playlist entries unmatched
        let plan_off = build_migration_plan(&catalog, &overrides, default_test_options())
            .expect("plan without csv fallback");
        assert_eq!(plan_off.summary.csv_assisted_count, 0);
        assert_eq!(plan_off.summary.unsorted_count, 8);
        assert_eq!(plan_off.playlists[0].matched_entries.len(), 0);
        assert_eq!(plan_off.playlists[0].unmatched_entries.len(), 2);

        // Opt-in (use_takeout_csv = true):
        let plan_on = build_migration_plan(
            &catalog,
            &overrides,
            PlanOptions {
                use_takeout_csv: true,
                ..default_test_options()
            },
        )
        .expect("plan with csv fallback");

        let target_for = |hash: ContentHash| -> &str {
            plan_on
                .copy_operations
                .iter()
                .find(|op| op.source_hash == hash)
                .expect("copy op")
                .target_rel_path
                .as_str()
        };

        // 1. Tagless upload placed via CSV
        assert_eq!(
            target_for(csv_only_hash),
            "Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3"
        );
        // 2. Embedded artist preserved (NOT overwritten by "Other Primary"), CSV album applied
        assert_eq!(
            target_for(partial_hash),
            "Embedded & Artist/CSV Album/Partial Song.mp3"
        );
        // 3. overrides.toml album_artist/album/title beats CSV without leaking CSV artist
        assert_eq!(
            target_for(overridden_hash),
            "Manual Album Artist/Manual Album/Manual Title.mp3"
        );
        // 4. Filename-guessed artist NOT auto-applied -> stays in _Unsorted
        assert_eq!(
            target_for(filename_guess_hash),
            "_Unsorted/(Black_Sheep) - This Or That.MP3.mp3"
        );
        // 5. Partial override + CSV combines override album with CSV artist/title
        assert_eq!(
            target_for(hybrid_hash),
            "CSV Hybrid Artist/Manual Hybrid Album/Hybrid Song.mp3"
        );
        // 7. ExistingLibrary-only file does NOT auto-apply ParentFolder or streaming CSV
        assert_eq!(
            target_for(existing_only_hash),
            "_Unsorted/Folder Artist - Folder Album/Intro.mp3"
        );
        // 8. Shared ExistingLibrary + TakeoutExport duplicate IS eligible for Takeout CSV fallback
        assert_eq!(
            target_for(shared_dup_hash),
            "Shared Artist/Shared Album/Shared Track.mp3"
        );
        // 9. Compilation keeps "Various Artists" folder and gets CSV album
        assert_eq!(
            target_for(comp_track_hash),
            "Various Artists/OST Compilation/Comp Track.mp3"
        );

        // Summary counts: 5 surviving CSV-assisted placements
        // (csv_only + partial + hybrid + shared_dup + comp_track;
        // loser_csv lost collision, overridden used album_artist override, filename_guess & existing_only stayed unsorted)
        assert_eq!(plan_on.summary.csv_assisted_count, 5);
        assert_eq!(plan_on.summary.unsorted_count, 2);
        assert_eq!(plan_on.collisions.len(), 1);

        // MissingTagRecord csv_assisted flags
        let rec_for = |hash: ContentHash| {
            plan_on
                .missing_tag_records
                .iter()
                .find(|r| r.content_hash == hash)
                .expect("missing tag record")
        };
        assert!(rec_for(csv_only_hash).csv_assisted);
        assert!(!rec_for(csv_only_hash).routed_to_unsorted);
        assert!(rec_for(partial_hash).csv_assisted);
        assert!(!rec_for(partial_hash).routed_to_unsorted);
        assert!(!rec_for(overridden_hash).csv_assisted);
        assert!(rec_for(overridden_hash).override_applied);
        assert!(rec_for(hybrid_hash).csv_assisted);
        assert!(rec_for(hybrid_hash).override_applied);
        assert!(rec_for(filename_guess_hash).routed_to_unsorted);
        assert!(rec_for(existing_only_hash).routed_to_unsorted);
        assert!(!rec_for(existing_only_hash).csv_assisted);
        assert!(rec_for(shared_dup_hash).csv_assisted);
        assert!(rec_for(comp_track_hash).csv_assisted);

        // Playlist matching resolves vidCoheed via CSV-populated metadata, and vidOverride
        // remains unmatched (confirming CSV artist did NOT leak onto overridden_hash!)
        assert_eq!(plan_on.playlists[0].matched_entries.len(), 1);
        assert_eq!(
            plan_on.playlists[0].matched_entries[0]
                .target_rel_path
                .as_str(),
            "Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3"
        );
        assert_eq!(plan_on.playlists[0].unmatched_entries.len(), 1);
        assert_eq!(
            plan_on.playlists[0].unmatched_entries[0].video_id.as_str(),
            "vidOverride"
        );
    }

    #[test]
    fn render_starter_overrides_separates_unsorted_and_placed_missing_tag_sections() {
        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
        let h_unsorted = hash_of("starter-unsorted");
        let h_placed = hash_of("starter-placed");

        let unsorted_rec = MissingTagRecord {
            source_path: PathBuf::from("/src/unsorted.mp3"),
            content_hash: h_unsorted,
            missing_fields: vec![CoreTagField::Artist, CoreTagField::Album],
            existing_tags: AudioTags::default(),
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("_Unsorted/unsorted.mp3").unwrap(),
            routed_to_unsorted: true,
            override_applied: false,
            csv_assisted: false,
        };
        let placed_rec = MissingTagRecord {
            source_path: PathBuf::from("/src/placed_no_track.mp3"),
            content_hash: h_placed,
            missing_fields: vec![CoreTagField::TrackNumber],
            existing_tags: AudioTags {
                artist: Some("Band".into()),
                album: Some("Album".into()),
                title: Some("Song".into()),
                ..AudioTags::default()
            },
            inferred_suggestions: InferredSuggestions::default(),
            planned_target_rel: RelativePath::new("Band/Album/Song.mp3").unwrap(),
            routed_to_unsorted: false,
            override_applied: false,
            csv_assisted: true,
        };

        let mut plan_both = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_both.missing_tag_records = vec![placed_rec.clone(), unsorted_rec.clone()];

        let starter = render_starter_overrides(&plan_both);
        assert!(
            OverridesConfig::from_toml_str(&starter).is_ok(),
            "starter TOML must remain valid:\n{starter}"
        );

        let unsorted_hdr = "# Metadata Overrides — Unsorted Tracks (Missing Artist or Album)";
        let placed_hdr =
            "# Metadata Overrides — Placed Tracks (Optional Track Number / Title Refinements)";
        let col_hdr = "# Collision Overrides";
        let u_pos = starter.find(unsorted_hdr).expect("unsorted header");
        let p_pos = starter.find(placed_hdr).expect("placed header");
        let c_pos = starter.find(col_hdr).expect("collision header");
        assert!(u_pos < p_pos && p_pos < c_pos);

        let unsorted_block = &starter[u_pos..p_pos];
        let placed_block = &starter[p_pos..c_pos];
        assert!(unsorted_block.contains(&h_unsorted.to_string()));
        assert!(!unsorted_block.contains(&h_placed.to_string()));
        assert!(placed_block.contains(&h_placed.to_string()));
        assert!(!placed_block.contains(&h_unsorted.to_string()));

        // Only placed records (0 unsorted): Unsorted section reports none, Placed section has entry
        let mut plan_only_placed = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_only_placed.missing_tag_records = vec![placed_rec];
        let starter_placed = render_starter_overrides(&plan_only_placed);
        assert!(OverridesConfig::from_toml_str(&starter_placed).is_ok());
        let u_pos2 = starter_placed.find(unsorted_hdr).expect("unsorted header");
        let p_pos2 = starter_placed.find(placed_hdr).expect("placed header");
        let c_pos2 = starter_placed.find(col_hdr).expect("collision header");
        assert!(starter_placed[u_pos2..p_pos2].contains("# No tracks routed to unsorted."));
        assert!(starter_placed[p_pos2..c_pos2].contains(&h_placed.to_string()));

        // Only unsorted records (0 placed): Placed section reports none, Unsorted section has entry
        let mut plan_only_unsorted = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_only_unsorted.missing_tag_records = vec![unsorted_rec];
        let starter_unsorted = render_starter_overrides(&plan_only_unsorted);
        assert!(OverridesConfig::from_toml_str(&starter_unsorted).is_ok());
        let u_pos3 = starter_unsorted
            .find(unsorted_hdr)
            .expect("unsorted header");
        let p_pos3 = starter_unsorted.find(placed_hdr).expect("placed header");
        let c_pos3 = starter_unsorted.find(col_hdr).expect("collision header");
        assert!(starter_unsorted[u_pos3..p_pos3].contains(&h_unsorted.to_string()));
        assert!(
            starter_unsorted[p_pos3..c_pos3]
                .contains("# No placed tracks with incomplete embedded tags.")
        );
    }

    #[test]
    fn render_starter_overrides_emits_only_ambiguous_playlist_overrides_and_omits_unresolved_ids() {
        use crate::domain::plan::{AmbiguousPlaylistEntry, PlannedPlaylist};

        let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();

        // 1. Both ambiguous and unresolved IDs (including overlapping unresolved ID across playlists)
        let mut plan_mixed = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_mixed.playlists = vec![
            PlannedPlaylist {
                playlist_name: "Mix A".into(),
                target_rel_path: RelativePath::new("Playlists/Mix A.m3u8").unwrap(),
                matched_entries: Vec::new(),
                unmatched_entries: Vec::new(),
                unresolved_video_ids: vec![
                    VideoId::new("vidStreamA1").unwrap(),
                    VideoId::new("vidStreamDup").unwrap(),
                ],
                ambiguous_entries: vec![AmbiguousPlaylistEntry {
                    video_id: VideoId::new("vidAmbPick").unwrap(),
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
                playlist_name: "Mix B".into(),
                target_rel_path: RelativePath::new("Playlists/Mix B.m3u8").unwrap(),
                matched_entries: Vec::new(),
                unmatched_entries: Vec::new(),
                unresolved_video_ids: vec![VideoId::new("vidStreamDup").unwrap()],
                ambiguous_entries: Vec::new(),
            },
        ];

        let starter_mixed = render_starter_overrides(&plan_mixed);
        assert!(
            OverridesConfig::from_toml_str(&starter_mixed).is_ok(),
            "starter TOML must remain valid:\n{starter_mixed}"
        );
        let pl_pos = starter_mixed
            .find("# Playlist Overrides")
            .expect("playlist overrides header");
        let excl_pos = starter_mixed
            .find("[exclusions]")
            .expect("exclusions header");
        let pl_section = &starter_mixed[pl_pos..excl_pos];

        assert!(pl_section.contains("# [[playlist_overrides]]"));
        assert!(pl_section.contains("# video_id = \"vidAmbPick\""));
        assert!(pl_section.contains("Dave Hause/A/01 - C'mon Kid.mp3"));
        assert!(pl_section.contains("Various Artists/B/01 - C'mon Kid.mp3"));
        assert!(pl_section.contains("2 distinct unresolved Video ID(s)"));
        assert!(!pl_section.contains("vidStreamA1"));
        assert!(!pl_section.contains("vidStreamDup"));

        // 2. Only unresolved IDs (0 ambiguous): zero [[playlist_overrides]] blocks, concise note
        let mut plan_only_unres = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        plan_only_unres.playlists = vec![PlannedPlaylist {
            playlist_name: "Streaming Only".into(),
            target_rel_path: RelativePath::new("Playlists/Streaming Only.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: vec![VideoId::new("vidOnlyStream").unwrap()],
            ambiguous_entries: Vec::new(),
        }];
        let starter_unres = render_starter_overrides(&plan_only_unres);
        assert!(OverridesConfig::from_toml_str(&starter_unres).is_ok());
        let pl_pos2 = starter_unres.find("# Playlist Overrides").unwrap();
        let excl_pos2 = starter_unres.find("[exclusions]").unwrap();
        let pl_section2 = &starter_unres[pl_pos2..excl_pos2];
        assert!(pl_section2.contains("# No ambiguous playlist matches detected."));
        assert!(pl_section2.contains("1 distinct unresolved Video ID(s)"));
        assert!(!pl_section2.contains("# [[playlist_overrides]]"));
        assert!(!pl_section2.contains("vidOnlyStream"));

        // 3. No ambiguous and no unresolved: clean empty message, no omission note
        let plan_empty = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
        let starter_empty = render_starter_overrides(&plan_empty);
        assert!(OverridesConfig::from_toml_str(&starter_empty).is_ok());
        let pl_pos3 = starter_empty.find("# Playlist Overrides").unwrap();
        let excl_pos3 = starter_empty.find("[exclusions]").unwrap();
        let pl_section3 = &starter_empty[pl_pos3..excl_pos3];
        assert!(pl_section3.contains("# No ambiguous playlist matches detected."));
        assert!(!pl_section3.contains("distinct unresolved Video ID(s)"));
    }
}
