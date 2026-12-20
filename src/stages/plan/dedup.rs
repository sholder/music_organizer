use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::domain::analysis::AnalysisCatalog;
use crate::domain::audio::{AudioTags, CoreTagField};
use crate::domain::ids::{ContentHash, RelativePath, SourceRootId};
use crate::domain::overrides::MetadataOverride;
use crate::domain::plan::{
    AlreadyPresentRecord, InferenceSource, InferredSuggestions, SplitCompilationAdvisory,
};
use crate::domain::source::{AudioFileRecord, SourceRole, SourceRoot};
use crate::inference::{self, CompanionCsvIndex};
use crate::sanitize::{CaseFoldedPath, DirectoryCasingIndex, sanitize_filename, sanitize_segment};

use super::{PlanError, lookup_source_root};

pub(super) struct DeduplicatedAudio<'a> {
    pub(super) record: &'a AudioFileRecord,
    pub(super) role: SourceRole,
    pub(super) source_path: PathBuf,
    pub(super) duplicate_sources: Vec<PathBuf>,
    pub(super) already_in_target: bool,
    pub(super) effective_tags: AudioTags,
    pub(super) override_applied: bool,
    pub(super) csv_applied: bool,
    pub(super) embedded_missing: Vec<CoreTagField>,
    pub(super) inferred_suggestions: InferredSuggestions,
    pub(super) routed_to_unsorted: bool,
    pub(super) raw_dest_dir: Option<RelativePath>,
    pub(super) resolved_dest_dir: Option<RelativePath>,
    pub(super) target_rel_path: RelativePath,
    pub(super) target_stem: String,
    pub(super) target_ext: String,
}

pub(super) struct DeduplicatedBatch<'a> {
    pub(super) items: Vec<DeduplicatedAudio<'a>>,
    pub(super) already_in_target: Vec<AlreadyPresentRecord>,
    pub(super) existing_lib_folders_by_hash:
        BTreeMap<ContentHash, BTreeSet<(&'a SourceRootId, Option<RelativePath>)>>,
    pub(super) casing_index: DirectoryCasingIndex,
}

/// Phase 1: Exact content-hash deduplication, effective tag resolution, and initial
/// destination directory routing (including `ExistingLibrary` folder provenance).
pub(super) fn deduplicate_and_route<'a>(
    catalog: &'a AnalysisCatalog,
    roots_by_id: &BTreeMap<&SourceRootId, &'a SourceRoot>,
    excluded_hashes: &BTreeSet<ContentHash>,
    metadata_overrides: &BTreeMap<ContentHash, &MetadataOverride>,
    sanitized_unsorted_dir: &str,
    unsorted_dir_folded: &CaseFoldedPath,
    use_takeout_csv: bool,
) -> Result<DeduplicatedBatch<'a>, PlanError> {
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
        let root = lookup_source_root(roots_by_id, &record.root_id)?;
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
    let mut items: Vec<DeduplicatedAudio<'a>> = Vec::new();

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
                    CaseFoldedPath::from_str_segment(first) == *unsorted_dir_folded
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
                        sanitized_unsorted_dir.to_string(),
                        sanitize_segment(parent),
                    ])
                } else {
                    RelativePath::from_validated_segments(vec![sanitized_unsorted_dir.to_string()])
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

    Ok(DeduplicatedBatch {
        items,
        already_in_target,
        existing_lib_folders_by_hash,
        casing_index,
    })
}

/// Phases 2 & 3: Resolve canonical directory casing, compute album-level formatting stats
/// (including already-in-target tracks for incremental consistency), and format target filenames.
pub(super) fn resolve_casing_and_format_targets(
    items: &mut [DeduplicatedAudio<'_>],
    casing_index: &DirectoryCasingIndex,
    unsorted_dir_folded: &CaseFoldedPath,
    playlists_dir_folded: &CaseFoldedPath,
) {
    #[derive(Default)]
    struct AlbumFormatting {
        track_count: usize,
        max_track_number: u16,
        is_multi_disc: bool,
    }
    let mut album_stats: BTreeMap<CaseFoldedPath, AlbumFormatting> = BTreeMap::new();

    for item in items.iter_mut() {
        if !item.already_in_target
            && let Some(ref raw_dir) = item.raw_dest_dir
        {
            item.resolved_dest_dir = Some(casing_index.resolve_dir(raw_dir));
        }
        if is_album_directory_item(item, unsorted_dir_folded, playlists_dir_folded)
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

    for item in items.iter_mut() {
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
}

/// Phase 4: Detect `ExistingLibrary` `<Album>/` folders that would split across multiple artists.
pub(super) fn detect_split_compilations(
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

pub(super) fn is_unsorted_or_playlists_dir(
    dir: &RelativePath,
    unsorted_dir_folded: &CaseFoldedPath,
    playlists_dir_folded: &CaseFoldedPath,
) -> bool {
    dir.components().next().is_some_and(|first| {
        let folded = CaseFoldedPath::from_str_segment(first);
        folded == *unsorted_dir_folded || folded == *playlists_dir_folded
    })
}

pub(super) fn is_album_directory_item(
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

pub(super) fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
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
