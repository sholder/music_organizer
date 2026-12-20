use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::domain::audio::{AudioProperties, QualityTier};
use crate::domain::ids::{CollisionId, ContentHash, RelativePath, SourceRootId};
use crate::domain::overrides::{CollisionOverride, CollisionResolution};
use crate::domain::plan::{CollisionCandidate, CollisionReason, CollisionRecord, ReplacedFile};
use crate::domain::source::SourceRole;
use crate::sanitize::{CaseFoldedPath, sanitize_filename, sanitize_filename_with_suffix};

use super::PlanError;
use super::dedup::{DeduplicatedAudio, is_album_directory_item};

pub(super) struct CollisionResolutionResult {
    pub(super) collisions: Vec<CollisionRecord>,
    pub(super) reserved_paths: BTreeSet<CaseFoldedPath>,
    pub(super) final_paths_by_idx: BTreeMap<usize, RelativePath>,
    /// Winning destination directory per item index (even for collision losers)
    /// so ExistingLibrary album art is preserved when a Takeout FLAC beats an ExistingLibrary MP3.
    pub(super) winning_dest_dir_by_idx: BTreeMap<usize, Option<RelativePath>>,
    /// Eligible quality-upgrade / override-selected replacements of ExistingUnifiedTarget files.
    pub(super) replace_targets_by_winner_idx: BTreeMap<usize, Vec<ReplacedFile>>,
    pub(super) superseded_target_indices: BTreeSet<usize>,
}

/// Phases 5 & 6: Group colliding items via Union-Find, rank candidates, apply collision overrides,
/// and perform two-pass path reservation (allocating `(2)`/`(3)` suffixes for `keep_both`).
pub(super) fn resolve_collisions(
    items: &[DeduplicatedAudio<'_>],
    collision_overrides: &BTreeMap<&CollisionId, &CollisionOverride>,
    unsorted_dir_folded: &CaseFoldedPath,
    playlists_dir_folded: &CaseFoldedPath,
    allow_quality_upgrades: bool,
) -> Result<CollisionResolutionResult, PlanError> {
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

        if is_album_directory_item(item, unsorted_dir_folded, playlists_dir_folded)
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
    for item in items {
        if item.already_in_target {
            let folded = CaseFoldedPath::from_relative_path(&item.target_rel_path);
            reserved_paths.insert(folded.clone());
            on_disk_target_paths.insert(folded);
        }
    }

    let mut collisions = Vec::new();
    let mut final_paths_by_idx: BTreeMap<usize, RelativePath> = BTreeMap::new();
    let mut deferred_keep_both: Vec<usize> = Vec::new();
    let mut winning_dest_dir_by_idx: BTreeMap<usize, Option<RelativePath>> = BTreeMap::new();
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

    Ok(CollisionResolutionResult {
        collisions,
        reserved_paths,
        final_paths_by_idx,
        winning_dest_dir_by_idx,
        replace_targets_by_winner_idx,
        superseded_target_indices,
    })
}

pub(super) fn allocate_unique_file_path(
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
