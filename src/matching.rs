use std::collections::{BTreeMap, BTreeSet};

use crate::domain::ids::{RelativePath, VideoId};
use crate::domain::overrides::PlaylistOverride;
use crate::domain::plan::{
    AmbiguousPlaylistEntry, MatchedPlaylistEntry, PlannedPlaylist, PlaylistMatchKind,
    UnmatchedPlaylistEntry,
};
use crate::domain::playlist::{PlaylistRecord, TakeoutMetadataEntry};
use crate::domain::time::TrackDuration;
use crate::inference::{DURATION_MATCH_TOLERANCE, normalize_match_key};
use crate::sanitize::{CaseFoldedPath, sanitize_filename, sanitize_filename_with_suffix};

/// Error returned when a `[[playlist_overrides]]` entry references a target path
/// that does not exist among planned or already-present tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPlaylistOverride {
    pub video_id: VideoId,
    pub target_rel_path: RelativePath,
}

/// Pure representation of a planned (or already-present) local audio track
/// eligible for offline playlist matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTrack {
    pub target_rel_path: RelativePath,
    pub title: Option<String>,
    pub album: Option<String>,
    pub artists: Vec<String>,
    pub display_artist: Option<String>,
    pub display_title: Option<String>,
    pub duration: Option<TrackDuration>,
}

/// Offline lookup index mapping YouTube [`VideoId`] to Takeout track metadata.
#[derive(Debug, Clone, Default)]
pub struct VideoMetadataIndex {
    by_video_id: BTreeMap<VideoId, TakeoutMetadataEntry>,
}

impl VideoMetadataIndex {
    /// Builds a deterministic index over all `TakeoutMetadataEntry` rows that
    /// carry a [`VideoId`].
    pub fn build(entries: &[TakeoutMetadataEntry]) -> Self {
        let mut by_video_id: BTreeMap<VideoId, TakeoutMetadataEntry> = BTreeMap::new();
        for entry in entries {
            let Some(ref vid) = entry.video_id else {
                continue;
            };
            by_video_id
                .entry(vid.clone())
                .and_modify(|existing| {
                    if metadata_richness(entry) > metadata_richness(existing) {
                        *existing = entry.clone();
                    }
                })
                .or_insert_with(|| entry.clone());
        }
        Self { by_video_id }
    }

    /// Looks up offline metadata for a [`VideoId`].
    pub fn get(&self, video_id: &VideoId) -> Option<&TakeoutMetadataEntry> {
        self.by_video_id.get(video_id)
    }
}

fn metadata_richness(entry: &TakeoutMetadataEntry) -> (usize, usize) {
    let populated = usize::from(entry.title.is_some())
        + usize::from(entry.album.is_some())
        + usize::from(!entry.artists.is_empty())
        + usize::from(entry.duration.is_some());
    (populated, entry.artists.len())
}

struct PlannedTrackIndex<'a> {
    tracks: &'a [PlannedTrack],
    by_target: BTreeMap<CaseFoldedPath, usize>,
    strict: BTreeMap<(String, String, String), Vec<usize>>,
    relaxed: BTreeMap<(String, String), Vec<usize>>,
}

impl<'a> PlannedTrackIndex<'a> {
    fn build(tracks: &'a [PlannedTrack]) -> Self {
        let mut by_target = BTreeMap::new();
        let mut strict: BTreeMap<(String, String, String), Vec<usize>> = BTreeMap::new();
        let mut relaxed: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();

        for (idx, track) in tracks.iter().enumerate() {
            by_target.insert(
                CaseFoldedPath::from_relative_path(&track.target_rel_path),
                idx,
            );

            let Some(title_raw) = track.title.as_deref() else {
                continue;
            };
            let norm_title = normalize_match_key(title_raw);
            if norm_title.is_empty() {
                continue;
            }
            let norm_album = track
                .album
                .as_deref()
                .map(normalize_match_key)
                .filter(|s| !s.is_empty());

            let unique_artists: BTreeSet<String> = track
                .artists
                .iter()
                .map(|a| normalize_match_key(a))
                .filter(|s| !s.is_empty())
                .collect();

            for norm_artist in unique_artists {
                relaxed
                    .entry((norm_title.clone(), norm_artist.clone()))
                    .or_default()
                    .push(idx);
                if let Some(ref album_key) = norm_album {
                    strict
                        .entry((norm_title.clone(), norm_artist, album_key.clone()))
                        .or_default()
                        .push(idx);
                }
            }
        }

        Self {
            tracks,
            by_target,
            strict,
            relaxed,
        }
    }

    fn get_by_target(&self, target: &RelativePath) -> Option<&'a PlannedTrack> {
        let key = CaseFoldedPath::from_relative_path(target);
        self.by_target.get(&key).map(|&idx| &self.tracks[idx])
    }

    fn find_strict(
        &self,
        norm_title: &str,
        norm_artist: &str,
        norm_album: &str,
    ) -> BTreeSet<usize> {
        self.strict
            .get(&(
                norm_title.to_string(),
                norm_artist.to_string(),
                norm_album.to_string(),
            ))
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default()
    }

    fn find_relaxed(&self, norm_title: &str, norm_artist: &str) -> BTreeSet<usize> {
        self.relaxed
            .get(&(norm_title.to_string(), norm_artist.to_string()))
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default()
    }
}

enum MatchAttempt {
    Matched(usize, PlaylistMatchKind),
    Ambiguous(Vec<usize>),
    Unmatched,
}

/// Resolves all non-excluded Takeout playlists offline against planned local
/// audio tracks and optional user `playlist_overrides`.
///
/// Validates that every configured `playlist_overrides` entry references an
/// existing planned or already-present track (case-insensitively), returning
/// [`InvalidPlaylistOverride`] on any dangling override target.
pub fn plan_playlists(
    playlists: &[PlaylistRecord],
    metadata: &[TakeoutMetadataEntry],
    tracks: &[PlannedTrack],
    playlist_overrides: &[PlaylistOverride],
    excluded_playlist_names: &[String],
) -> Result<Vec<PlannedPlaylist>, InvalidPlaylistOverride> {
    let video_index = VideoMetadataIndex::build(metadata);
    let track_index = PlannedTrackIndex::build(tracks);

    // Validate all playlist overrides upfront and normalize to canonical target casing.
    let mut override_map: BTreeMap<&VideoId, &PlannedTrack> = BTreeMap::new();
    for ovr in playlist_overrides {
        let Some(matched_track) = track_index.get_by_target(&ovr.target_rel_path) else {
            return Err(InvalidPlaylistOverride {
                video_id: ovr.video_id.clone(),
                target_rel_path: ovr.target_rel_path.clone(),
            });
        };
        override_map.insert(&ovr.video_id, matched_track);
    }

    let excluded: BTreeSet<CaseFoldedPath> = excluded_playlist_names
        .iter()
        .map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .map(CaseFoldedPath::from_str_segment)
        .collect();

    // Sort playlist references deterministically before allocating `(2)` suffixes
    // so disambiguation is independent of caller slice ordering.
    let mut sorted_playlists: Vec<&PlaylistRecord> = playlists.iter().collect();
    sorted_playlists.sort_by(|a, b| (&a.root_id, &a.rel_path).cmp(&(&b.root_id, &b.rel_path)));

    let mut used_targets: BTreeSet<CaseFoldedPath> = BTreeSet::new();
    let mut planned_playlists = Vec::new();

    for playlist in sorted_playlists {
        if excluded.contains(&CaseFoldedPath::from_str_segment(
            playlist.playlist_name.trim(),
        )) {
            continue;
        }

        let target_rel_path = allocate_playlist_target(&playlist.playlist_name, &mut used_targets);
        let mut matched_entries = Vec::new();
        let mut unmatched_entries = Vec::new();
        let mut unresolved_video_ids = Vec::new();
        let mut ambiguous_entries = Vec::new();

        for entry in &playlist.entries {
            // Step 1: Explicit user override by Video ID
            if let Some(&known_track) = override_map.get(&entry.video_id) {
                let meta_fallback = video_index.get(&entry.video_id);
                matched_entries.push(MatchedPlaylistEntry {
                    video_id: entry.video_id.clone(),
                    target_rel_path: known_track.target_rel_path.clone(),
                    display_artist: known_track
                        .display_artist
                        .clone()
                        .or_else(|| meta_fallback.and_then(|m| m.artists.first().cloned())),
                    display_title: known_track
                        .display_title
                        .clone()
                        .or_else(|| meta_fallback.and_then(|m| m.title.clone())),
                    duration: known_track
                        .duration
                        .or_else(|| meta_fallback.and_then(|m| m.duration)),
                    match_kind: PlaylistMatchKind::Override,
                });
                continue;
            }

            // Step 2: Offline Video ID lookup in Takeout companion metadata
            let Some(meta) = video_index.get(&entry.video_id) else {
                unresolved_video_ids.push(entry.video_id.clone());
                continue;
            };

            // Step 3: Match resolved metadata against planned local tracks
            match resolve_against_tracks(meta, &track_index) {
                MatchAttempt::Matched(track_idx, match_kind) => {
                    let t = &tracks[track_idx];
                    matched_entries.push(MatchedPlaylistEntry {
                        video_id: entry.video_id.clone(),
                        target_rel_path: t.target_rel_path.clone(),
                        display_artist: t
                            .display_artist
                            .clone()
                            .or_else(|| meta.artists.first().cloned()),
                        display_title: t.display_title.clone().or_else(|| meta.title.clone()),
                        duration: t.duration.or(meta.duration),
                        match_kind,
                    });
                }
                MatchAttempt::Ambiguous(indices) => {
                    let mut candidate_targets: Vec<RelativePath> = indices
                        .into_iter()
                        .map(|idx| tracks[idx].target_rel_path.clone())
                        .collect();
                    candidate_targets.sort();
                    ambiguous_entries.push(AmbiguousPlaylistEntry {
                        video_id: entry.video_id.clone(),
                        title: meta.title.clone(),
                        album: meta.album.clone(),
                        artists: meta.artists.clone(),
                        candidate_targets,
                    });
                }
                MatchAttempt::Unmatched => {
                    unmatched_entries.push(UnmatchedPlaylistEntry {
                        video_id: entry.video_id.clone(),
                        title: meta.title.clone(),
                        album: meta.album.clone(),
                        artists: meta.artists.clone(),
                    });
                }
            }
        }

        planned_playlists.push(PlannedPlaylist {
            playlist_name: playlist.playlist_name.clone(),
            target_rel_path,
            matched_entries,
            unmatched_entries,
            unresolved_video_ids,
            ambiguous_entries,
        });
    }

    planned_playlists.sort_by(|a, b| a.target_rel_path.cmp(&b.target_rel_path));
    Ok(planned_playlists)
}

fn allocate_playlist_target(
    playlist_name: &str,
    used_targets: &mut BTreeSet<CaseFoldedPath>,
) -> RelativePath {
    let base_name = if playlist_name.trim().is_empty() {
        "Untitled Playlist"
    } else {
        playlist_name.trim()
    };

    let first_file = sanitize_filename(base_name, "m3u8");
    let first_rel =
        RelativePath::from_validated_segments(vec!["Playlists".to_string(), first_file]);
    if used_targets.insert(CaseFoldedPath::from_relative_path(&first_rel)) {
        return first_rel;
    }

    let mut suffix = 2u32;
    loop {
        let candidate_file =
            sanitize_filename_with_suffix(base_name, &format!(" ({suffix})"), "m3u8");
        let candidate_rel =
            RelativePath::from_validated_segments(vec!["Playlists".to_string(), candidate_file]);
        if used_targets.insert(CaseFoldedPath::from_relative_path(&candidate_rel)) {
            return candidate_rel;
        }
        suffix += 1;
    }
}

fn resolve_against_tracks(
    meta: &TakeoutMetadataEntry,
    track_index: &PlannedTrackIndex<'_>,
) -> MatchAttempt {
    let Some(title_raw) = meta.title.as_deref() else {
        return MatchAttempt::Unmatched;
    };
    let norm_title = normalize_match_key(title_raw);
    if norm_title.is_empty() {
        return MatchAttempt::Unmatched;
    }
    let norm_album = meta
        .album
        .as_deref()
        .map(normalize_match_key)
        .filter(|s| !s.is_empty());

    let mut artist_keys: Vec<String> = Vec::new();
    for artist in &meta.artists {
        let key = normalize_match_key(artist);
        if !key.is_empty() && !artist_keys.contains(&key) {
            artist_keys.push(key);
        }
    }

    // Pass A: Strict (title, artist, album) across all artist entries first so a
    // relaxed or ambiguous match on artist[0] never shadows a strict match on artist[1..].
    if let Some(ref album_key) = norm_album {
        for norm_artist in &artist_keys {
            let strict_hits = track_index.find_strict(&norm_title, norm_artist, album_key);
            if !strict_hits.is_empty() {
                return evaluate_candidates(
                    strict_hits,
                    meta.duration,
                    track_index.tracks,
                    PlaylistMatchKind::Strict,
                );
            }
        }
    }

    // Pass B: Relaxed Album (title, artist) across all artist entries.
    for norm_artist in &artist_keys {
        let relaxed_hits = track_index.find_relaxed(&norm_title, norm_artist);
        if !relaxed_hits.is_empty() {
            return evaluate_candidates(
                relaxed_hits,
                meta.duration,
                track_index.tracks,
                PlaylistMatchKind::RelaxedAlbum,
            );
        }
    }

    MatchAttempt::Unmatched
}

fn evaluate_candidates(
    hits: BTreeSet<usize>,
    meta_duration: Option<TrackDuration>,
    tracks: &[PlannedTrack],
    kind: PlaylistMatchKind,
) -> MatchAttempt {
    if hits.len() == 1
        && let Some(&idx) = hits.iter().next()
    {
        return MatchAttempt::Matched(idx, kind);
    }

    if let Some(target_dur) = meta_duration {
        let narrowed: Vec<usize> = hits
            .iter()
            .copied()
            .filter(|&idx| {
                tracks[idx]
                    .duration
                    .is_some_and(|d| d.within_tolerance(target_dur, DURATION_MATCH_TOLERANCE))
            })
            .collect();
        if narrowed.len() == 1 {
            return MatchAttempt::Matched(narrowed[0], kind);
        }
    }

    MatchAttempt::Ambiguous(hits.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::SourceRootId;
    use crate::domain::plan::PlaylistMatchKind;
    use crate::domain::playlist::PlaylistEntry;

    fn meta(
        vid: &str,
        title: &str,
        album: &str,
        artists: &[&str],
        duration_ms: Option<u64>,
    ) -> TakeoutMetadataEntry {
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("music library songs.csv").unwrap(),
            video_id: Some(VideoId::new(vid).unwrap()),
            title: Some(title.to_string()),
            album: Some(album.to_string()),
            artists: artists.iter().map(|s| (*s).to_string()).collect(),
            duration: duration_ms.map(TrackDuration::from_millis),
        }
    }

    fn track(
        path: &str,
        title: &str,
        album: &str,
        artist: &str,
        duration_ms: Option<u64>,
    ) -> PlannedTrack {
        PlannedTrack {
            target_rel_path: RelativePath::new(path).unwrap(),
            title: Some(title.to_string()),
            album: Some(album.to_string()),
            artists: vec![artist.to_string()],
            display_artist: Some(artist.to_string()),
            display_title: Some(title.to_string()),
            duration: duration_ms.map(TrackDuration::from_millis),
        }
    }

    #[test]
    fn plan_playlists_handles_strict_relaxed_ambiguous_unmatched_unresolved_and_override() {
        let metadata = vec![
            meta(
                "vid_strict",
                "\"45\"",
                "Handwritten",
                &["The Gaslight Anthem", "Brendan O'Brien"],
                Some(202_000),
            ),
            meta(
                "vid_relaxed",
                "Time",
                "Dark Side (2011 Remaster)",
                &["Pink Floyd"],
                Some(413_000),
            ),
            meta(
                "vid_ambig",
                "Duplicate Song",
                "Other Album",
                &["Same Band"],
                None,
            ),
            meta(
                "vid_streaming_only",
                "Not Downloaded",
                "Cloud Album",
                &["Cloud Artist"],
                None,
            ),
        ];

        let tracks = vec![
            track(
                "The Gaslight Anthem/Handwritten/01 - _45_.mp3",
                "45",
                "Handwritten",
                "The Gaslight Anthem",
                Some(202_100),
            ),
            track(
                "Pink Floyd/Dark Side of the Moon/04 - Time.mp3",
                "Time",
                "Dark Side of the Moon",
                "Pink Floyd",
                Some(413_000),
            ),
            track(
                "Same Band/Album 1/01 - Duplicate Song.mp3",
                "Duplicate Song",
                "Album 1",
                "Same Band",
                Some(180_000),
            ),
            track(
                "Same Band/Album 2/01 - Duplicate Song.mp3",
                "Duplicate Song",
                "Album 2",
                "Same Band",
                Some(185_000),
            ),
        ];

        let playlists = vec![PlaylistRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("playlists/Road Trip: 2026.csv").unwrap(),
            playlist_name: "Road Trip: 2026".to_string(),
            entries: vec![
                PlaylistEntry {
                    video_id: VideoId::new("vid_strict").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vid_relaxed").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vid_ambig").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vid_streaming_only").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vid_unresolved").unwrap(),
                    added_at: None,
                },
                PlaylistEntry {
                    video_id: VideoId::new("vid_overridden").unwrap(),
                    added_at: None,
                },
            ],
        }];

        let overrides = vec![PlaylistOverride {
            video_id: VideoId::new("vid_overridden").unwrap(),
            target_rel_path: RelativePath::new("Pink Floyd/Dark Side of the Moon/04 - Time.mp3")
                .unwrap(),
        }];

        let planned = plan_playlists(&playlists, &metadata, &tracks, &overrides, &[])
            .expect("plan playlists");
        assert_eq!(planned.len(), 1);
        let pl = &planned[0];
        assert_eq!(
            pl.target_rel_path.as_str(),
            "Playlists/Road Trip_ 2026.m3u8"
        );

        assert_eq!(pl.matched_entries.len(), 3);
        assert_eq!(pl.matched_entries[0].match_kind, PlaylistMatchKind::Strict);
        assert_eq!(
            pl.matched_entries[0].target_rel_path.as_str(),
            "The Gaslight Anthem/Handwritten/01 - _45_.mp3"
        );
        assert_eq!(
            pl.matched_entries[1].match_kind,
            PlaylistMatchKind::RelaxedAlbum
        );
        assert_eq!(
            pl.matched_entries[2].match_kind,
            PlaylistMatchKind::Override
        );
        assert_eq!(
            pl.matched_entries[2].duration,
            Some(TrackDuration::from_millis(413_000))
        );

        assert_eq!(pl.ambiguous_entries.len(), 1);
        assert_eq!(pl.ambiguous_entries[0].candidate_targets.len(), 2);

        assert_eq!(pl.unmatched_entries.len(), 1);
        assert_eq!(
            pl.unmatched_entries[0].video_id.as_str(),
            "vid_streaming_only"
        );

        assert_eq!(
            pl.unresolved_video_ids,
            vec![VideoId::new("vid_unresolved").unwrap()]
        );
    }

    #[test]
    fn plan_playlists_respects_exclusions_and_disambiguates_case_colliding_names() {
        let playlists = vec![
            PlaylistRecord {
                root_id: SourceRootId::new("takeout-1").unwrap(),
                rel_path: RelativePath::new("playlists/Favorites.csv").unwrap(),
                playlist_name: "Favorites".to_string(),
                entries: Vec::new(),
            },
            PlaylistRecord {
                root_id: SourceRootId::new("takeout-2").unwrap(),
                rel_path: RelativePath::new("playlists/favorites.csv").unwrap(),
                playlist_name: "favorites".to_string(),
                entries: Vec::new(),
            },
            PlaylistRecord {
                root_id: SourceRootId::new("takeout-1").unwrap(),
                rel_path: RelativePath::new("playlists/Skip Me.csv").unwrap(),
                playlist_name: "Skip Me".to_string(),
                entries: Vec::new(),
            },
        ];

        let planned = plan_playlists(&playlists, &[], &[], &[], &["skip me".to_string()])
            .expect("plan playlists");
        assert_eq!(planned.len(), 2);
        let paths: Vec<&str> = planned.iter().map(|p| p.target_rel_path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["Playlists/Favorites.m3u8", "Playlists/favorites (2).m3u8"]
        );
    }

    #[test]
    fn plan_playlists_handles_overlong_names_nfd_exclusions_strict_secondary_artist_and_invalid_overrides()
     {
        // 1. Overlong (>200-byte) colliding playlist names terminate cleanly with (2) suffix
        let long_name = "L".repeat(220);
        let long_playlists = vec![
            PlaylistRecord {
                root_id: SourceRootId::new("takeout-1").unwrap(),
                rel_path: RelativePath::new("playlists/a.csv").unwrap(),
                playlist_name: long_name.clone(),
                entries: Vec::new(),
            },
            PlaylistRecord {
                root_id: SourceRootId::new("takeout-2").unwrap(),
                rel_path: RelativePath::new("playlists/b.csv").unwrap(),
                playlist_name: long_name,
                entries: Vec::new(),
            },
            PlaylistRecord {
                root_id: SourceRootId::new("takeout-1").unwrap(),
                rel_path: RelativePath::new("playlists/cafe.csv").unwrap(),
                playlist_name: "Cafe\u{0301}".to_string(), // NFD
                entries: Vec::new(),
            },
        ];
        let planned_long =
            plan_playlists(&long_playlists, &[], &[], &[], &["caf\u{00e9}".to_string()])
                .expect("overlong playlists disambiguate cleanly");
        assert_eq!(planned_long.len(), 2);
        let long_paths: Vec<&str> = planned_long
            .iter()
            .map(|p| p.target_rel_path.as_str())
            .collect();
        assert_ne!(long_paths[0], long_paths[1]);
        assert!(long_paths.iter().any(|p| p.ends_with(" (2).m3u8")));
        assert!(long_paths.iter().any(|p| !p.ends_with(" (2).m3u8")));

        // 2. Strict match on secondary artist beats relaxed match on primary artist
        let metadata = vec![meta(
            "vid_multi",
            "Collab Song",
            "Collab Album",
            &["Primary Artist", "Secondary Artist"],
            None,
        )];
        let tracks = vec![
            track(
                "Primary Artist/Different Album/01 - Collab Song.mp3",
                "Collab Song",
                "Different Album",
                "Primary Artist",
                None,
            ),
            track(
                "Secondary Artist/Collab Album/01 - Collab Song.mp3",
                "Collab Song",
                "Collab Album",
                "Secondary Artist",
                None,
            ),
        ];
        let pl = vec![PlaylistRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: RelativePath::new("playlists/Collab.csv").unwrap(),
            playlist_name: "Collab".to_string(),
            entries: vec![PlaylistEntry {
                video_id: VideoId::new("vid_multi").unwrap(),
                added_at: None,
            }],
        }];
        let planned_multi = plan_playlists(&pl, &metadata, &tracks, &[], &[]).unwrap();
        assert_eq!(
            planned_multi[0].matched_entries[0].match_kind,
            PlaylistMatchKind::Strict
        );
        assert_eq!(
            planned_multi[0].matched_entries[0].target_rel_path.as_str(),
            "Secondary Artist/Collab Album/01 - Collab Song.mp3"
        );

        // 3. Invalid playlist override target fails fast; case-insensitive override normalizes
        let bad_override = vec![PlaylistOverride {
            video_id: VideoId::new("vid_multi").unwrap(),
            target_rel_path: RelativePath::new("No Such Artist/Album/01.mp3").unwrap(),
        }];
        assert!(plan_playlists(&pl, &metadata, &tracks, &bad_override, &[]).is_err());

        let ci_override = vec![PlaylistOverride {
            video_id: VideoId::new("vid_multi").unwrap(),
            target_rel_path: RelativePath::new(
                "secondary artist/collab album/01 - collab song.mp3",
            )
            .unwrap(),
        }];
        let planned_ci = plan_playlists(&pl, &metadata, &tracks, &ci_override, &[]).unwrap();
        assert_eq!(
            planned_ci[0].matched_entries[0].target_rel_path.as_str(),
            "Secondary Artist/Collab Album/01 - Collab Song.mp3"
        );
    }
}
