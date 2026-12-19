use std::collections::BTreeMap;
use std::time::Duration;

use unicode_normalization::UnicodeNormalization;

use crate::domain::audio::{AudioFormat, DiscNumber, TrackNumber};
use crate::domain::plan::{InferenceSource, InferredField, InferredSuggestions};
use crate::domain::playlist::TakeoutMetadataEntry;
use crate::domain::source::{AudioFileRecord, SourceRole};
use crate::domain::time::TrackDuration;

/// Duration tolerance used to disambiguate playlist matches against planned tracks.
pub const DURATION_MATCH_TOLERANCE: Duration = Duration::from_secs(2);

/// Tight duration tolerance (`<= 1 s`) used by [`CompanionCsvIndex`] to
/// disambiguate companion CSV rows sharing a normalized title or matching a
/// Google Takeout `(N)` duplicate filename suffix.
pub const CSV_DISAMBIGUATION_TOLERANCE: Duration = Duration::from_secs(1);

/// Normalizes a title, artist, album, or filename stem into a canonical
/// comparison key (Unicode NFC, lowercase, `&` -> `and`, punctuation and `_`
/// collapsed to single spaces).
pub fn normalize_match_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;

    for ch in raw.nfc() {
        if ch == '&' {
            if !prev_space {
                out.push(' ');
            }
            out.push_str("and ");
            prev_space = true;
            continue;
        }

        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Strips a trailing supported audio extension (case-insensitive) from a filename.
pub fn strip_audio_extension(filename: &str) -> &str {
    let Some(dot_idx) = filename.rfind('.') else {
        return filename;
    };
    if dot_idx == 0 || dot_idx + 1 >= filename.len() {
        return filename;
    }
    let ext = &filename[dot_idx + 1..];
    if AudioFormat::from_extension(ext).is_some() {
        &filename[..dot_idx]
    } else {
        filename
    }
}

/// Strips up to two repeated audio extensions (handling Takeout exports like
/// `Song.MP3.mp3`).
fn strip_repeated_audio_extensions(filename: &str) -> &str {
    let first = strip_audio_extension(filename);
    strip_audio_extension(first)
}

/// Strips a trailing Google Takeout duplicate counter suffix such as `(1)` or
/// `(12)` from a filename stem, returning `None` if no valid suffix is present.
///
/// Matches positive integers `1..=999` without leading zeros so years like
/// `(1999)` or markers like `(00)` and `(Live)` are left intact.
pub fn strip_takeout_duplicate_suffix(stem: &str) -> Option<&str> {
    let trimmed = stem.trim_end();
    let without_close = trimmed.strip_suffix(')')?;
    let open_idx = without_close.rfind('(')?;
    let inner = &without_close[open_idx + 1..];
    if inner.is_empty()
        || inner.len() > 3
        || inner.starts_with('0')
        || !inner.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let prefix = without_close[..open_idx].trim_end();
    if prefix.is_empty() {
        None
    } else {
        Some(prefix)
    }
}

/// In-memory index over companion Takeout metadata CSV entries keyed by
/// normalized song title.
#[derive(Debug, Clone, Default)]
pub struct CompanionCsvIndex {
    by_title: BTreeMap<String, Vec<TakeoutMetadataEntry>>,
}

impl CompanionCsvIndex {
    /// Builds an index from Stage 1 `takeout_metadata` records.
    pub fn build(entries: &[TakeoutMetadataEntry]) -> Self {
        let mut by_title: BTreeMap<String, Vec<TakeoutMetadataEntry>> = BTreeMap::new();
        for entry in entries {
            let Some(title) = entry.title.as_deref() else {
                continue;
            };
            let key = normalize_match_key(title);
            if key.is_empty() {
                continue;
            }
            by_title.entry(key).or_default().push(entry.clone());
        }
        Self { by_title }
    }

    /// Finds an unambiguous companion metadata match for `candidate_title`, using
    /// optional embedded `artist_hint` and `duration_hint` to break ties.
    pub fn lookup(
        &self,
        candidate_title: &str,
        artist_hint: Option<&str>,
        duration_hint: Option<TrackDuration>,
    ) -> Option<&TakeoutMetadataEntry> {
        self.lookup_inner(candidate_title, artist_hint, duration_hint, false)
    }

    fn lookup_inner(
        &self,
        candidate_title: &str,
        artist_hint: Option<&str>,
        duration_hint: Option<TrackDuration>,
        require_duration_match: bool,
    ) -> Option<&TakeoutMetadataEntry> {
        let key = normalize_match_key(candidate_title);
        if key.is_empty() {
            return None;
        }
        let candidates = self.by_title.get(&key)?;
        let mut narrowed: Vec<&TakeoutMetadataEntry> = candidates.iter().collect();

        // 1. Filter by embedded artist hint when present: reject contradicting artists
        // while keeping matching artists or rows with empty artist metadata.
        if let Some(hint) = artist_hint {
            let norm_hint = normalize_match_key(hint);
            if !norm_hint.is_empty() {
                narrowed.retain(|e| {
                    e.artists.is_empty()
                        || e.artists
                            .iter()
                            .any(|a| normalize_match_key(a) == norm_hint)
                });
                if narrowed.is_empty() {
                    return None;
                }
            }
        }

        // 2. For duplicate-suffix fallback lookups (`Song (1).mp3`), require a probed
        // duration and a candidate within `CSV_DISAMBIGUATION_TOLERANCE`.
        if require_duration_match {
            let target_dur = duration_hint?;
            narrowed.retain(|e| {
                e.duration
                    .is_some_and(|d| d.within_tolerance(target_dur, CSV_DISAMBIGUATION_TOLERANCE))
            });
            if narrowed.is_empty() {
                return None;
            }
        } else if narrowed.len() > 1
            && let Some(target_dur) = duration_hint
        {
            // 3. Narrow by track duration (within +/- 1 second) when multiple candidates remain.
            // If no candidate matches and at least one carries a CSV duration, refuse to auto-match.
            let any_has_duration = narrowed.iter().any(|e| e.duration.is_some());
            let by_dur: Vec<&TakeoutMetadataEntry> = narrowed
                .iter()
                .copied()
                .filter(|e| {
                    e.duration.is_some_and(|d| {
                        d.within_tolerance(target_dur, CSV_DISAMBIGUATION_TOLERANCE)
                    })
                })
                .collect();
            if by_dur.is_empty() {
                if any_has_duration {
                    return None;
                }
            } else {
                narrowed = by_dur;
            }
        }

        if narrowed.len() == 1 {
            return Some(narrowed[0]);
        }

        // If multiple rows agree on primary artist + album + title, pick the richest one.
        let first = narrowed.first()?;
        let first_sig = entry_identity_signature(first);
        if narrowed
            .iter()
            .all(|e| entry_identity_signature(e) == first_sig)
        {
            return narrowed
                .into_iter()
                .max_by_key(|e| companion_entry_richness(e));
        }

        None
    }
}

fn companion_entry_richness(entry: &TakeoutMetadataEntry) -> (usize, usize, usize) {
    let populated = usize::from(entry.title.is_some())
        + usize::from(entry.album.is_some())
        + usize::from(!entry.artists.is_empty())
        + usize::from(entry.duration.is_some())
        + usize::from(entry.video_id.is_some());
    (
        populated,
        entry.artists.len(),
        usize::from(entry.duration.is_some()),
    )
}

fn entry_identity_signature(entry: &TakeoutMetadataEntry) -> (String, String, String) {
    let title = entry
        .title
        .as_deref()
        .map(normalize_match_key)
        .unwrap_or_default();
    let album = entry
        .album
        .as_deref()
        .map(normalize_match_key)
        .unwrap_or_default();
    let artist = entry
        .artists
        .first()
        .map(|a| normalize_match_key(a))
        .unwrap_or_default();
    (artist, album, title)
}

/// Parsed fields extracted from an audio filename stem.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedFilename {
    pub disc_number: Option<DiscNumber>,
    pub track_number: Option<TrackNumber>,
    pub artist: Option<String>,
    pub title: Option<String>,
}

/// Pure filename pattern parser ordered specific-to-general:
/// - `<Disc>-<Track> - <Title>` (e.g. `1-02 - Song.mp3`)
/// - `<Track> - <Artist> - <Title>`
/// - `<Track> - <Title>`, `<Track>. <Title>`, `<Track>_<Title>`, or `<0Track> <Title>`
/// - `<Artist> - <Title>`
pub fn parse_filename_pattern(original_filename: &str) -> ParsedFilename {
    let stem = strip_repeated_audio_extensions(original_filename).trim();
    if stem.is_empty() {
        return ParsedFilename::default();
    }

    // 1. `<Disc>-<Track> - <Title>`
    if let Some((left, right)) = stem.split_once(" - ") {
        let left = left.trim();
        let right = right.trim();
        if !right.is_empty()
            && let Some((disc_s, track_s)) = left.split_once('-')
            && let (Some(disc), Some(track)) =
                (parse_small_disc(disc_s), parse_small_track(track_s))
        {
            return ParsedFilename {
                disc_number: Some(disc),
                track_number: Some(track),
                artist: None,
                title: Some(right.to_string()),
            };
        }
    }

    // 2. `<Track> - <Artist> - <Title>` and `<Track> - <Title>`
    if let Some((first, rest)) = stem.split_once(" - ")
        && let Some(track) = parse_small_track(first.trim())
    {
        let rest = rest.trim();
        if let Some((artist, title)) = rest.split_once(" - ") {
            let artist = artist.trim();
            let title = title.trim();
            if !artist.is_empty() && !title.is_empty() {
                return ParsedFilename {
                    disc_number: None,
                    track_number: Some(track),
                    artist: Some(artist.to_string()),
                    title: Some(title.to_string()),
                };
            }
        }
        if !rest.is_empty() {
            return ParsedFilename {
                disc_number: None,
                track_number: Some(track),
                artist: None,
                title: Some(rest.to_string()),
            };
        }
    }

    // 3. `<Track>. <Title>`
    if let Some((prefix, title)) = stem.split_once(". ")
        && let Some(track) = parse_small_track(prefix.trim())
    {
        let title = title.trim();
        if !title.is_empty() {
            return ParsedFilename {
                disc_number: None,
                track_number: Some(track),
                artist: None,
                title: Some(title.to_string()),
            };
        }
    }

    // 4. `<Track>_<Title>` (e.g. `01_Away Rio.mp3`, `05_Interlude - The Ghost Ship.mp3`)
    if let Some((prefix, title)) = stem.split_once('_')
        && let Some(track) = parse_small_track(prefix.trim())
    {
        let title = title.trim();
        if !title.is_empty() {
            return ParsedFilename {
                disc_number: None,
                track_number: Some(track),
                artist: None,
                title: Some(title.to_string()),
            };
        }
    }

    // 5. `<0Track> <Title>` (requires leading-zero 2-digit track like `01 Song` so
    // numeric titles like `95 m.p.h.` are never misclassified as track numbers)
    if let Some((prefix, title)) = stem.split_once(' ')
        && prefix.len() == 2
        && prefix.starts_with('0')
        && let Some(track) = parse_small_track(prefix)
    {
        let title = title.trim();
        if !title.is_empty() {
            return ParsedFilename {
                disc_number: None,
                track_number: Some(track),
                artist: None,
                title: Some(title.to_string()),
            };
        }
    }

    // 6. `<Artist> - <Title>`
    if let Some((artist, title)) = stem.split_once(" - ") {
        let artist = artist.trim();
        let title = title.trim();
        if !artist.is_empty() && !title.is_empty() {
            return ParsedFilename {
                disc_number: None,
                track_number: None,
                artist: Some(artist.to_string()),
                title: Some(title.to_string()),
            };
        }
    }

    // 7. Fallback: bare stem as title
    ParsedFilename {
        disc_number: None,
        track_number: None,
        artist: None,
        title: Some(stem.to_string()),
    }
}

fn parse_small_track(raw: &str) -> Option<TrackNumber> {
    if raw.is_empty() || raw.len() > 3 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u16 = raw.parse().ok()?;
    TrackNumber::new(val).ok()
}

fn parse_small_disc(raw: &str) -> Option<DiscNumber> {
    if raw.is_empty() || raw.len() > 2 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u16 = raw.parse().ok()?;
    DiscNumber::new(val).ok()
}

/// Infers suggested metadata fields strictly for missing embedded tags in
/// priority order:
/// 1. Companion Takeout CSV correlation (`CompanionCsv`)
/// 2. Parent `<Album>/` folder context for `ExistingLibrary` (`ParentFolder`)
/// 3. Filename pattern parsing (`FilenamePattern`)
pub fn infer_suggestions(
    record: &AudioFileRecord,
    role: SourceRole,
    csv_index: &CompanionCsvIndex,
) -> InferredSuggestions {
    let mut suggestions = InferredSuggestions::default();
    let parsed_filename = parse_filename_pattern(&record.original_filename);

    let has_artist = record.tags.has_embedded_artist();
    let has_album = non_empty(record.tags.album.as_deref()).is_some();
    let has_title = non_empty(record.tags.title.as_deref()).is_some();
    let has_track = record.tags.track_number.is_some();
    let has_disc = record.tags.disc_number.is_some();

    // Priority 1: Companion Takeout CSV correlation
    let artist_hint = non_empty(record.tags.artist.as_deref())
        .or_else(|| non_empty(record.tags.album_artist.as_deref()));
    let mut title_candidates: Vec<(&str, bool)> = Vec::new();
    if let Some(t) = non_empty(record.tags.title.as_deref()) {
        title_candidates.push((t, false));
    }
    let primary_stem = strip_audio_extension(&record.original_filename).trim();
    if !primary_stem.is_empty() {
        title_candidates.push((primary_stem, false));
    }
    let repeated_stem = strip_repeated_audio_extensions(&record.original_filename).trim();
    if !repeated_stem.is_empty() && repeated_stem != primary_stem {
        title_candidates.push((repeated_stem, false));
    }
    if let Some(ref parsed_title) = parsed_filename.title {
        title_candidates.push((parsed_title.as_str(), false));
    }

    // Fallback candidates with Google Takeout duplicate `(N)` suffix stripped,
    // tried only after all exact candidates so literal titles like `Song (1)` win.
    let mut suffix_candidates: Vec<&str> = Vec::new();
    for &(candidate, _) in &title_candidates {
        if let Some(stripped) = strip_takeout_duplicate_suffix(candidate)
            && !suffix_candidates.contains(&stripped)
        {
            suffix_candidates.push(stripped);
        }
    }
    for stripped in suffix_candidates {
        title_candidates.push((stripped, true));
    }

    for (candidate, require_duration_match) in title_candidates {
        if let Some(matched) = csv_index.lookup_inner(
            candidate,
            artist_hint,
            record.properties.duration,
            require_duration_match,
        ) {
            if !has_artist
                && suggestions.artist.is_none()
                && let Some(primary_artist) = matched.artists.first().map(|s| s.trim())
                && !primary_artist.is_empty()
            {
                suggestions.artist = Some(InferredField {
                    value: primary_artist.to_string(),
                    source: InferenceSource::CompanionCsv,
                });
            }
            if !has_album
                && suggestions.album.is_none()
                && let Some(album) = non_empty(matched.album.as_deref())
            {
                suggestions.album = Some(InferredField {
                    value: album.to_string(),
                    source: InferenceSource::CompanionCsv,
                });
            }
            if !has_title
                && suggestions.title.is_none()
                && let Some(title) = non_empty(matched.title.as_deref())
            {
                suggestions.title = Some(InferredField {
                    value: title.to_string(),
                    source: InferenceSource::CompanionCsv,
                });
            }
            break;
        }
    }

    // Priority 2: Parent `<Album>/` folder context for ExistingLibrary sources
    if role == SourceRole::ExistingLibrary
        && let Some(folder) = non_empty(record.parent_folder_name.as_deref())
    {
        if let Some((folder_artist, folder_album)) = folder.split_once(" - ") {
            let folder_artist = folder_artist.trim();
            let folder_album = folder_album.trim();
            if !folder_artist.is_empty() && !folder_album.is_empty() {
                if !has_artist && suggestions.artist.is_none() {
                    suggestions.artist = Some(InferredField {
                        value: folder_artist.to_string(),
                        source: InferenceSource::ParentFolder,
                    });
                }
                if !has_album && suggestions.album.is_none() {
                    suggestions.album = Some(InferredField {
                        value: folder_album.to_string(),
                        source: InferenceSource::ParentFolder,
                    });
                }
            } else if !has_album && suggestions.album.is_none() {
                suggestions.album = Some(InferredField {
                    value: folder.to_string(),
                    source: InferenceSource::ParentFolder,
                });
            }
        } else if !has_album && suggestions.album.is_none() {
            suggestions.album = Some(InferredField {
                value: folder.to_string(),
                source: InferenceSource::ParentFolder,
            });
        }
    }

    // Priority 3: Filename pattern parser
    if !has_artist
        && suggestions.artist.is_none()
        && let Some(artist) = parsed_filename.artist
    {
        suggestions.artist = Some(InferredField {
            value: artist,
            source: InferenceSource::FilenamePattern,
        });
    }
    if !has_title
        && suggestions.title.is_none()
        && let Some(title) = parsed_filename.title
    {
        suggestions.title = Some(InferredField {
            value: title,
            source: InferenceSource::FilenamePattern,
        });
    }
    if !has_track
        && suggestions.track_number.is_none()
        && let Some(track) = parsed_filename.track_number
    {
        suggestions.track_number = Some(InferredField {
            value: track,
            source: InferenceSource::FilenamePattern,
        });
    }
    if !has_disc
        && suggestions.disc_number.is_none()
        && let Some(disc) = parsed_filename.disc_number
    {
        suggestions.disc_number = Some(InferredField {
            value: disc,
            source: InferenceSource::FilenamePattern,
        });
    }

    suggestions
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::audio::{AudioFormat, AudioProperties, AudioTags};
    use crate::domain::ids::{ContentHash, RelativePath, SourceRootId};
    use crate::domain::plan::InferenceSource;

    fn make_record(
        filename: &str,
        parent: Option<&str>,
        tags: AudioTags,
        duration_ms: Option<u64>,
    ) -> AudioFileRecord {
        let rel = match parent {
            Some(p) => RelativePath::new(format!("{p}/{filename}")).unwrap(),
            None => RelativePath::new(filename).unwrap(),
        };
        AudioFileRecord {
            root_id: SourceRootId::new("takeout-1").unwrap(),
            rel_path: rel,
            size_bytes: 1024,
            content_hash: ContentHash::from_blake3(blake3::hash(filename.as_bytes())),
            properties: AudioProperties {
                format: AudioFormat::Mp3,
                bitrate_kbps: Some(320),
                sample_rate_hz: Some(44_100),
                bit_depth: None,
                duration: duration_ms.map(TrackDuration::from_millis),
            },
            tags,
            parent_folder_name: parent.map(str::to_string),
            original_filename: filename.to_string(),
        }
    }

    #[test]
    fn normalize_match_key_unifies_takeout_underscores_punctuation_and_ampersands() {
        let pairs = [
            ("A Lot Of Nothing_ IX", "A Lot Of Nothing: IX"),
            (
                "Ain_t No Mountain High Enough",
                "Ain't No Mountain High Enough",
            ),
            ("Coheed & Cambria", "Coheed And Cambria"),
            ("\"45\"", "45"),
            (
                "¡Hasta Los Cobra Skulls Siempre!",
                "Hasta Los Cobra Skulls Siempre",
            ),
            ("Cafe\u{0301}", "caf\u{00e9}"),
        ];
        let mut failures = Vec::new();
        for (a, b) in pairs {
            let ka = normalize_match_key(a);
            let kb = normalize_match_key(b);
            if ka != kb || ka.is_empty() {
                failures.push(format!("{a:?} ({ka:?}) != {b:?} ({kb:?})"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn parse_filename_pattern_handles_all_supported_forms_and_avoids_false_tracks() {
        let multi = parse_filename_pattern("1-02 - Shine On.flac");
        assert_eq!(multi.disc_number, Some(DiscNumber::new(1).unwrap()));
        assert_eq!(multi.track_number, Some(TrackNumber::new(2).unwrap()));
        assert_eq!(multi.title.as_deref(), Some("Shine On"));

        let track_artist_title = parse_filename_pattern("03 - Pink Floyd - Time.mp3");
        assert_eq!(
            track_artist_title.track_number,
            Some(TrackNumber::new(3).unwrap())
        );
        assert_eq!(track_artist_title.artist.as_deref(), Some("Pink Floyd"));
        assert_eq!(track_artist_title.title.as_deref(), Some("Time"));

        let underscore = parse_filename_pattern("01_Away Rio.mp3");
        assert_eq!(underscore.track_number, Some(TrackNumber::new(1).unwrap()));
        assert_eq!(underscore.title.as_deref(), Some("Away Rio"));

        let underscore_dash = parse_filename_pattern("05_Interlude - The Ghost Ship.mp3");
        assert_eq!(
            underscore_dash.track_number,
            Some(TrackNumber::new(5).unwrap())
        );
        assert_eq!(
            underscore_dash.title.as_deref(),
            Some("Interlude - The Ghost Ship")
        );

        let double_ext = parse_filename_pattern("(Black_Sheep) - This Or That.MP3.mp3");
        assert_eq!(double_ext.track_number, None);
        assert_eq!(double_ext.artist.as_deref(), Some("(Black_Sheep)"));
        assert_eq!(double_ext.title.as_deref(), Some("This Or That"));

        // Numeric titles like "95 m.p.h..mp3" or "1,000,000.mp3" must NOT be parsed as track numbers
        let mph = parse_filename_pattern("95 m.p.h..mp3");
        assert_eq!(mph.track_number, None);
        assert_eq!(mph.title.as_deref(), Some("95 m.p.h."));

        let million = parse_filename_pattern("1,000,000.mp3");
        assert_eq!(million.track_number, None);
        assert_eq!(million.title.as_deref(), Some("1,000,000"));
    }

    #[test]
    fn infer_suggestions_correlates_takeout_csv_and_disambiguates_by_duration() {
        let entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("A Lot Of Nothing: IX".to_string()),
                album: Some("In Keeping Secrets Of Silent Earth: 3".to_string()),
                artists: vec![
                    "Coheed & Cambria".to_string(),
                    "Coheed And Cambria".to_string(),
                ],
                duration: Some(TrackDuration::from_millis(6_037)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Bad Luck".to_string()),
                album: Some("Album Short".to_string()),
                artists: vec!["Band A".to_string()],
                duration: Some(TrackDuration::from_millis(120_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Bad Luck".to_string()),
                album: Some("Album Long".to_string()),
                artists: vec!["Band B".to_string()],
                duration: Some(TrackDuration::from_millis(240_000)),
            },
        ];
        let index = CompanionCsvIndex::build(&entries);

        // Sanitized underscore filename matches colon title in CSV
        let rec1 = make_record(
            "A Lot Of Nothing_ IX.mp3",
            Some("music (library and uploads)"),
            AudioTags::default(),
            Some(6_100),
        );
        let sug1 = infer_suggestions(&rec1, SourceRole::TakeoutExport, &index);
        assert_eq!(
            sug1.artist.as_ref().map(|f| (f.value.as_str(), f.source)),
            Some(("Coheed & Cambria", InferenceSource::CompanionCsv))
        );
        assert_eq!(
            sug1.album.as_ref().map(|f| (f.value.as_str(), f.source)),
            Some((
                "In Keeping Secrets Of Silent Earth: 3",
                InferenceSource::CompanionCsv
            ))
        );
        assert_eq!(
            sug1.title.as_ref().map(|f| (f.value.as_str(), f.source)),
            Some(("A Lot Of Nothing: IX", InferenceSource::CompanionCsv))
        );

        // Duplicate song title disambiguated via TrackDuration (~240s matches Band B)
        let rec2 = make_record(
            "Bad Luck.mp3",
            Some("uploads"),
            AudioTags::default(),
            Some(240_500),
        );
        let sug2 = infer_suggestions(&rec2, SourceRole::TakeoutExport, &index);
        assert_eq!(
            sug2.artist.as_ref().map(|f| f.value.as_str()),
            Some("Band B")
        );
        assert_eq!(
            sug2.album.as_ref().map(|f| f.value.as_str()),
            Some("Album Long")
        );
    }

    #[test]
    fn companion_csv_lookup_rejects_contradicting_artist_hint_and_picks_richest_duplicate() {
        let entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music library songs.csv").unwrap(),
                video_id: None,
                title: Some("Common Song".to_string()),
                album: Some("Band A Album".to_string()),
                artists: vec!["Band A".to_string()],
                duration: None,
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: Some(crate::domain::ids::VideoId::new("vidRich").unwrap()),
                title: Some("Common Song".to_string()),
                album: Some("Band A Album".to_string()),
                artists: vec!["Band A".to_string(), "Member 1".to_string()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
        ];
        let index = CompanionCsvIndex::build(&entries);

        // Contradicting embedded artist must NOT return Band A's album
        assert!(index.lookup("Common Song", Some("Band B"), None).is_none());

        // Matching artist with identical-identity duplicates picks the richest row
        let best = index
            .lookup("Common Song", Some("Band A"), None)
            .expect("matching artist succeeds");
        assert_eq!(best.duration, Some(TrackDuration::from_millis(180_000)));
        assert_eq!(best.artists.len(), 2);
    }

    #[test]
    fn infer_suggestions_uses_existing_library_parent_folder_and_preserves_embedded_tags() {
        let index = CompanionCsvIndex::default();
        let rec = make_record(
            "04 - Time.mp3",
            Some("Pink Floyd - Dark Side of the Moon"),
            AudioTags {
                title: Some("Time (Remastered)".to_string()),
                ..AudioTags::default()
            },
            Some(420_000),
        );

        let sug = infer_suggestions(&rec, SourceRole::ExistingLibrary, &index);
        assert_eq!(
            sug.artist.as_ref().map(|f| (f.value.as_str(), f.source)),
            Some(("Pink Floyd", InferenceSource::ParentFolder))
        );
        assert_eq!(
            sug.album.as_ref().map(|f| (f.value.as_str(), f.source)),
            Some(("Dark Side of the Moon", InferenceSource::ParentFolder))
        );
        assert_eq!(
            sug.track_number.as_ref().map(|f| (f.value.get(), f.source)),
            Some((4, InferenceSource::FilenamePattern))
        );
        // Embedded title already exists -> no title suggestion emitted
        assert_eq!(sug.title, None);
    }

    #[test]
    fn strip_takeout_duplicate_suffix_handles_valid_and_invalid_forms() {
        let cases = [
            ("Track 01 (1)", Some("Track 01")),
            ("Track 01(2)", Some("Track 01")),
            ("My Song  (12)", Some("My Song")),
            ("Song (999)", Some("Song")),
            ("Song (0)", None),
            ("Song (01)", None),
            ("Song (1999)", None),
            ("Song (Live)", None),
            ("(1)", None),
            ("Track 01", None),
            ("", None),
        ];

        let mut failures = Vec::new();
        for (input, expected) in cases {
            let actual = strip_takeout_duplicate_suffix(input);
            if actual != expected {
                failures.push(format!("{input:?}: got {actual:?}, expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn csv_disambiguation_enforces_one_second_tolerance_and_rejects_ambiguity() {
        let entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Track 01".to_string()),
                album: Some("Release A".to_string()),
                artists: vec!["Artist A".to_string()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Track 01".to_string()),
                album: Some("Release B".to_string()),
                artists: vec!["Artist B".to_string()],
                duration: Some(TrackDuration::from_millis(210_000)),
            },
        ];
        let index = CompanionCsvIndex::build(&entries);

        // Exactly 1000ms difference -> matches Release A
        let matched = index
            .lookup("Track 01", None, Some(TrackDuration::from_millis(181_000)))
            .expect("1s diff matches");
        assert_eq!(matched.album.as_deref(), Some("Release A"));

        // 1500ms difference -> outside 1s tolerance, must NOT auto-match
        assert!(
            index
                .lookup("Track 01", None, Some(TrackDuration::from_millis(181_500)))
                .is_none()
        );

        // Two distinct releases both within 1s -> ambiguous, must return None
        let close_entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Cover Song".to_string()),
                album: Some("Original Album".to_string()),
                artists: vec!["Original Artist".to_string()],
                duration: Some(TrackDuration::from_millis(200_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Cover Song".to_string()),
                album: Some("Cover Album".to_string()),
                artists: vec!["Cover Artist".to_string()],
                duration: Some(TrackDuration::from_millis(200_800)),
            },
        ];
        let close_index = CompanionCsvIndex::build(&close_entries);
        assert!(
            close_index
                .lookup(
                    "Cover Song",
                    None,
                    Some(TrackDuration::from_millis(200_400))
                )
                .is_none()
        );

        // Embedded artist hint breaks tie even when durations are both within 1s
        let by_artist = close_index
            .lookup(
                "Cover Song",
                Some("Cover Artist"),
                Some(TrackDuration::from_millis(200_400)),
            )
            .expect("artist hint resolves close duration tie");
        assert_eq!(by_artist.album.as_deref(), Some("Cover Album"));
    }

    #[test]
    fn csv_disambiguation_rejects_same_identity_when_duration_is_out_of_tolerance() {
        let entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Live Song".to_string()),
                album: Some("Same Album".to_string()),
                artists: vec!["Same Band".to_string()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Live Song".to_string()),
                album: Some("Same Album".to_string()),
                artists: vec!["Same Band".to_string()],
                duration: Some(TrackDuration::from_millis(300_000)),
            },
        ];
        let index = CompanionCsvIndex::build(&entries);

        // Neither row is within 1s of 240s -> must NOT return an arbitrary row
        assert!(
            index
                .lookup("Live Song", None, Some(TrackDuration::from_millis(240_000)))
                .is_none()
        );

        // When no CSV rows have a duration, identical-identity duplicates still pick the richest row
        let no_dur_entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music library songs.csv").unwrap(),
                video_id: None,
                title: Some("No Duration".to_string()),
                album: Some("Same Album".to_string()),
                artists: vec!["Same Band".to_string()],
                duration: None,
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music library songs.csv").unwrap(),
                video_id: Some(crate::domain::ids::VideoId::new("vidNoDur").unwrap()),
                title: Some("No Duration".to_string()),
                album: Some("Same Album".to_string()),
                artists: vec!["Same Band".to_string()],
                duration: None,
            },
        ];
        let no_dur_index = CompanionCsvIndex::build(&no_dur_entries);
        let best = no_dur_index
            .lookup(
                "No Duration",
                None,
                Some(TrackDuration::from_millis(180_000)),
            )
            .expect("duration-less identical-identity rows still resolve");
        assert!(best.video_id.is_some());
    }

    #[test]
    fn infer_suggestions_strips_takeout_duplicate_suffix_with_duration_guard() {
        let entries = vec![
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Track 01".to_string()),
                album: Some("Studio Session".to_string()),
                artists: vec!["Alpha".to_string()],
                duration: Some(TrackDuration::from_millis(180_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Track 01".to_string()),
                album: Some("Live Session".to_string()),
                artists: vec!["Beta".to_string()],
                duration: Some(TrackDuration::from_millis(240_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Unique Song".to_string()),
                album: Some("First Album".to_string()),
                artists: vec!["Gamma".to_string()],
                duration: Some(TrackDuration::from_millis(150_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Literal (1)".to_string()),
                album: Some("Literal Album".to_string()),
                artists: vec!["Delta".to_string()],
                duration: Some(TrackDuration::from_millis(90_000)),
            },
            TakeoutMetadataEntry {
                source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
                video_id: None,
                title: Some("Literal".to_string()),
                album: Some("Wrong Album".to_string()),
                artists: vec!["Wrong".to_string()],
                duration: Some(TrackDuration::from_millis(90_000)),
            },
        ];
        let index = CompanionCsvIndex::build(&entries);

        // Duplicate-suffixed filename disambiguates via duration to Beta / Live Session
        let dup_rec = make_record(
            "Track 01 (1).mp3",
            Some("music (library and uploads)"),
            AudioTags::default(),
            Some(240_300),
        );
        let dup_sug = infer_suggestions(&dup_rec, SourceRole::TakeoutExport, &index);
        assert_eq!(
            dup_sug
                .artist
                .as_ref()
                .map(|f| (f.value.as_str(), f.source)),
            Some(("Beta", InferenceSource::CompanionCsv))
        );
        assert_eq!(
            dup_sug.album.as_ref().map(|f| f.value.as_str()),
            Some("Live Session")
        );

        // Duplicate-suffixed filename without space before `(N)` also matches
        let dup_nospace = make_record(
            "Track 01(2).mp3",
            Some("music (library and uploads)"),
            AudioTags::default(),
            Some(179_800),
        );
        let sug_nospace = infer_suggestions(&dup_nospace, SourceRole::TakeoutExport, &index);
        assert_eq!(
            sug_nospace.artist.as_ref().map(|f| f.value.as_str()),
            Some("Alpha")
        );

        // Single CSV row with mismatched duration must NOT auto-match a `(1)` file
        let mismatch = make_record(
            "Unique Song (1).mp3",
            Some("music (library and uploads)"),
            AudioTags::default(),
            Some(300_000),
        );
        let mismatch_sug = infer_suggestions(&mismatch, SourceRole::TakeoutExport, &index);
        assert_eq!(mismatch_sug.artist, None);
        assert_eq!(mismatch_sug.album, None);

        // Missing probed duration must NOT auto-match a `(1)` suffix-stripped file
        let no_dur = make_record(
            "Unique Song (1).mp3",
            Some("music (library and uploads)"),
            AudioTags::default(),
            None,
        );
        let no_dur_sug = infer_suggestions(&no_dur, SourceRole::TakeoutExport, &index);
        assert_eq!(no_dur_sug.artist, None);
        assert_eq!(no_dur_sug.album, None);

        // Exact CSV title `"Literal (1)"` takes priority over stripping `(1)`
        let literal = make_record(
            "Literal (1).mp3",
            Some("music (library and uploads)"),
            AudioTags::default(),
            Some(90_000),
        );
        let literal_sug = infer_suggestions(&literal, SourceRole::TakeoutExport, &index);
        assert_eq!(
            literal_sug.artist.as_ref().map(|f| f.value.as_str()),
            Some("Delta")
        );
        assert_eq!(
            literal_sug.album.as_ref().map(|f| f.value.as_str()),
            Some("Literal Album")
        );
    }
}
