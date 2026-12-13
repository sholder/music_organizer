use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use csv::StringRecord;
use thiserror::Error;

use crate::domain::ids::{RelativePath, SourceRootId, VideoId};
use crate::domain::playlist::{PlaylistEntry, PlaylistRecord, TakeoutMetadataEntry};
use crate::domain::time::Timestamp;

/// Structured error returned when reading or parsing Takeout CSV files.
#[derive(Debug, Error)]
pub enum CsvParseError {
    #[error("I/O error reading CSV file: {0}")]
    Io(#[from] io::Error),

    #[error("{0}")]
    Parse(String),
}

const KNOWN_COMPANION_METADATA_FILENAMES: &[&str] = &[
    "music library songs.csv",
    "music-library-songs.csv",
    "music uploads metadata.csv",
    "music-uploads-metadata.csv",
];

/// Classification of a discovered `.csv` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CsvKind {
    Playlist,
    CompanionMetadata,
    Ignored,
}

/// Result of parsing a Takeout playlist CSV, including non-fatal row errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPlaylistCsv {
    pub record: PlaylistRecord,
    pub row_errors: Vec<String>,
}

/// Result of parsing a companion Takeout metadata CSV, including non-fatal row errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMetadataCsv {
    pub entries: Vec<TakeoutMetadataEntry>,
    pub row_errors: Vec<String>,
}

/// Classifies a CSV file from its filename and raw UTF-8 content.
pub fn classify_csv_str(filename: &str, content: &str) -> CsvKind {
    let lower_name = filename.trim().to_ascii_lowercase();
    if KNOWN_COMPANION_METADATA_FILENAMES.contains(&lower_name.as_str()) {
        return CsvKind::CompanionMetadata;
    }

    let cleaned = strip_utf8_bom(content);
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(cleaned.as_bytes());

    // Inspect at most the first 5 records (row 1 + optional 2-row Takeout prelude).
    for (idx, result) in reader.records().take(5).enumerate() {
        let Ok(record) = result else {
            break;
        };
        if idx == 0 && is_companion_metadata_header(&record) {
            return CsvKind::CompanionMetadata;
        }
        if is_playlist_header(&record) {
            return CsvKind::Playlist;
        }
    }

    CsvKind::Ignored
}

/// Opens a CSV file read-only and classifies it as a playlist, companion metadata,
/// or ignored CSV by reading at most its first 64 KiB.
pub fn classify_csv_file(path: &Path) -> io::Result<CsvKind> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower_name = filename.trim().to_ascii_lowercase();
    if KNOWN_COMPANION_METADATA_FILENAMES.contains(&lower_name.as_str()) {
        return Ok(CsvKind::CompanionMetadata);
    }

    let file = File::open(path)?;
    let mut buf = Vec::new();
    file.take(64 * 1024).read_to_end(&mut buf)?;
    let prefix = String::from_utf8_lossy(&buf);
    Ok(classify_csv_str(filename, &prefix))
}

/// Parses a YouTube Music Takeout playlist CSV from string content.
///
/// Supports both direct 1-section CSVs (`Video ID,Playlist Video Creation Timestamp`)
/// and 2-section CSVs preceded by a playlist-metadata prelude containing a `Title` column.
pub fn parse_playlist_csv_str(
    root_id: SourceRootId,
    rel_path: RelativePath,
    default_name: &str,
    content: &str,
) -> Result<ParsedPlaylistCsv, CsvParseError> {
    let cleaned = strip_utf8_bom(content);
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(cleaned.as_bytes());

    let mut records = Vec::new();
    let mut row_errors = Vec::new();
    for (idx, result) in reader.records().enumerate() {
        match result {
            Ok(rec) => {
                if !record_is_blank(&rec) {
                    let line_num = rec.position().map(|p| p.line()).unwrap_or((idx + 1) as u64);
                    records.push((line_num, rec));
                }
            }
            Err(err) => {
                let line_num = err.position().map(|p| p.line()).unwrap_or((idx + 1) as u64);
                row_errors.push(format!("line {line_num}: {err}"));
            }
        }
    }

    let Some(header_pos) = records.iter().position(|(_, rec)| is_playlist_header(rec)) else {
        return Err(CsvParseError::Parse(
            "playlist CSV is missing 'Video ID' and 'Playlist Video Creation Timestamp' header"
                .to_string(),
        ));
    };

    let mut playlist_name = default_name.trim().to_string();
    if header_pos >= 2
        && let Some(title) = extract_prelude_title(&records[0].1, &records[1].1)
    {
        playlist_name = title;
    }
    if playlist_name.is_empty() {
        playlist_name = "Untitled Playlist".to_string();
    }

    let header = &records[header_pos].1;
    let video_id_idx = find_column_index(header, &["video id"])
        .ok_or_else(|| CsvParseError::Parse("playlist CSV is missing 'Video ID' column".into()))?;
    let ts_idx = find_column_index(header, &["playlist video creation timestamp"]);

    let mut entries = Vec::new();
    for (line_num, rec) in &records[header_pos + 1..] {
        let raw_vid = rec.get(video_id_idx).unwrap_or("").trim();
        let video_id = match VideoId::new(raw_vid) {
            Ok(id) => id,
            Err(err) => {
                row_errors.push(format!("line {line_num}: {err}"));
                continue;
            }
        };

        let added_at = match ts_idx.and_then(|idx| rec.get(idx)).map(str::trim) {
            Some(raw_ts) if !raw_ts.is_empty() => match Timestamp::parse_rfc3339(raw_ts) {
                Ok(ts) => Some(ts),
                Err(err) => {
                    row_errors.push(format!("line {line_num}: {err}"));
                    None
                }
            },
            _ => None,
        };

        entries.push(PlaylistEntry { video_id, added_at });
    }

    Ok(ParsedPlaylistCsv {
        record: PlaylistRecord {
            root_id,
            rel_path,
            playlist_name,
            entries,
        },
        row_errors,
    })
}

/// Parses a YouTube Music Takeout playlist CSV from a read-only file path.
pub fn parse_playlist_csv_file(
    root_id: SourceRootId,
    rel_path: RelativePath,
    path: &Path,
) -> Result<ParsedPlaylistCsv, CsvParseError> {
    let default_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled Playlist");
    let content = fs::read_to_string(path)?;
    parse_playlist_csv_str(root_id, rel_path, default_name, &content)
}

/// Parses a companion Takeout metadata CSV (`music library songs.csv` or
/// `music uploads metadata.csv`) from string content.
pub fn parse_companion_metadata_csv_str(
    source_csv_rel: RelativePath,
    content: &str,
) -> Result<ParsedMetadataCsv, CsvParseError> {
    let cleaned = strip_utf8_bom(content);
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(cleaned.as_bytes());

    let headers = reader
        .headers()
        .map_err(|err| CsvParseError::Parse(format!("failed to read CSV headers: {err}")))?
        .clone();

    let video_id_idx = find_column_index(&headers, &["video id"]);
    let title_idx = find_column_index(&headers, &["song title", "title"]);
    let album_idx = find_column_index(&headers, &["album title", "album"]);
    let artist_indices = find_artist_column_indices(&headers);
    let duration_idx = find_column_index(&headers, &["duration"]);

    if video_id_idx.is_none()
        && title_idx.is_none()
        && album_idx.is_none()
        && artist_indices.is_empty()
    {
        return Err(CsvParseError::Parse(
            "companion metadata CSV contains no recognized metadata columns".to_string(),
        ));
    }

    let mut entries = Vec::new();
    let mut row_errors = Vec::new();

    for (idx, result) in reader.records().enumerate() {
        let fallback_line = (idx + 2) as u64;
        let rec = match result {
            Ok(rec) => rec,
            Err(err) => {
                let line_num = err.position().map(|p| p.line()).unwrap_or(fallback_line);
                row_errors.push(format!("line {line_num}: {err}"));
                continue;
            }
        };

        if record_is_blank(&rec) {
            continue;
        }
        let line_num = rec.position().map(|p| p.line()).unwrap_or(fallback_line);

        let video_id = match video_id_idx.and_then(|i| rec.get(i)).map(str::trim) {
            Some(raw) if !raw.is_empty() => match VideoId::new(raw) {
                Ok(id) => Some(id),
                Err(err) => {
                    row_errors.push(format!("line {line_num}: {err}"));
                    None
                }
            },
            _ => None,
        };

        let title = title_idx
            .and_then(|i| rec.get(i))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let album = album_idx
            .and_then(|i| rec.get(i))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let artists: Vec<String> = artist_indices
            .iter()
            .filter_map(|&i| rec.get(i))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        let duration_ms = match duration_idx.and_then(|i| rec.get(i)).map(str::trim) {
            Some(raw) if !raw.is_empty() => match parse_takeout_duration_ms(raw) {
                Some(ms) => Some(ms),
                None => {
                    row_errors.push(format!("line {line_num}: invalid duration '{raw}'"));
                    None
                }
            },
            _ => None,
        };

        if video_id.is_none()
            && title.is_none()
            && album.is_none()
            && artists.is_empty()
            && duration_ms.is_none()
        {
            continue;
        }

        entries.push(TakeoutMetadataEntry {
            source_csv_rel: source_csv_rel.clone(),
            video_id,
            title,
            album,
            artists,
            duration_ms,
        });
    }

    Ok(ParsedMetadataCsv {
        entries,
        row_errors,
    })
}

/// Parses a companion Takeout metadata CSV from a read-only file path.
pub fn parse_companion_metadata_csv_file(
    source_csv_rel: RelativePath,
    path: &Path,
) -> Result<ParsedMetadataCsv, CsvParseError> {
    let content = fs::read_to_string(path)?;
    parse_companion_metadata_csv_str(source_csv_rel, &content)
}

/// Parses a Google Takeout duration string (such as `"16s"`, `"6.037s"`,
/// `"1m59.536s"`, or `"1h2m3.4s"`) into milliseconds.
pub fn parse_takeout_duration_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut total_ms: u128 = 0;
    let mut parsed_any = false;

    while i < len {
        let whole_start = i;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let whole_str = &s[whole_start..i];

        let mut frac_str = "";
        if i < len && bytes[i] == b'.' {
            i += 1;
            let frac_start = i;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            frac_str = &s[frac_start..i];
        }

        if whole_str.is_empty() && frac_str.is_empty() {
            return None;
        }

        let unit_start = i;
        while i < len && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &s[unit_start..i];
        let unit_ms: u128 = match unit {
            "h" => 3_600_000,
            "m" => 60_000,
            "s" => 1_000,
            "ms" => 1,
            _ => return None,
        };

        let whole: u128 = if whole_str.is_empty() {
            0
        } else {
            whole_str.parse().ok()?
        };
        let whole_ms = whole.checked_mul(unit_ms)?;

        let frac_ms: u128 = if frac_str.is_empty() {
            0
        } else {
            let trimmed_frac = &frac_str[..frac_str.len().min(9)];
            let scale = 10u128.pow(trimmed_frac.len() as u32);
            let frac_val: u128 = trimmed_frac.parse().ok()?;
            frac_val.checked_mul(unit_ms)?.checked_add(scale / 2)? / scale
        };

        total_ms = total_ms.checked_add(whole_ms)?.checked_add(frac_ms)?;
        parsed_any = true;
    }

    if !parsed_any {
        return None;
    }
    u64::try_from(total_ms).ok()
}

fn strip_utf8_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn record_is_blank(rec: &StringRecord) -> bool {
    rec.iter().all(|f| f.trim().is_empty())
}

fn normalized_headers(rec: &StringRecord) -> Vec<String> {
    rec.iter().map(|h| h.trim().to_ascii_lowercase()).collect()
}

fn is_playlist_header(rec: &StringRecord) -> bool {
    let headers = normalized_headers(rec);
    headers.iter().any(|h| h == "video id")
        && headers
            .iter()
            .any(|h| h == "playlist video creation timestamp")
}

fn is_companion_metadata_header(rec: &StringRecord) -> bool {
    let headers = normalized_headers(rec);
    let has_song_title = headers.iter().any(|h| h == "song title");
    let has_album_or_artist = headers.iter().any(|h| {
        h == "album title"
            || h == "artist name"
            || h == "artist name 1"
            || h.starts_with("artist name ")
    });
    has_song_title && has_album_or_artist
}

fn find_column_index(rec: &StringRecord, candidates: &[&str]) -> Option<usize> {
    rec.iter().enumerate().find_map(|(idx, raw)| {
        let lower = raw.trim().to_ascii_lowercase();
        candidates.contains(&lower.as_str()).then_some(idx)
    })
}

fn find_artist_column_indices(rec: &StringRecord) -> Vec<usize> {
    rec.iter()
        .enumerate()
        .filter_map(|(idx, raw)| {
            let lower = raw.trim().to_ascii_lowercase();
            let is_artist =
                lower == "artist name" || lower.starts_with("artist name ") || lower == "artist";
            is_artist.then_some(idx)
        })
        .collect()
}

fn extract_prelude_title(header: &StringRecord, row: &StringRecord) -> Option<String> {
    let title_idx = find_column_index(header, &["title", "playlist title"])?;
    row.get(title_idx)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::VideoId;
    use crate::domain::time::Timestamp;

    #[test]
    fn classify_csv_detects_companion_metadata_by_known_filenames_and_headers() {
        let filename_cases = [
            "music library songs.csv",
            "Music-Library-Songs.CSV",
            "music uploads metadata.csv",
            "music-uploads-metadata.csv",
        ];
        let mut failures = Vec::new();
        for name in filename_cases {
            if classify_csv_str(name, "ColA,ColB\n1,2\n") != CsvKind::CompanionMetadata {
                failures.push(format!("expected CompanionMetadata for filename {name:?}"));
            }
        }

        // Unknown filename detected by header columns
        let by_header = "Song Title,Album Title,Artist Name 1\nSong,Album,Artist\n";
        if classify_csv_str("custom_export.csv", by_header) != CsvKind::CompanionMetadata {
            failures.push("expected CompanionMetadata for Song Title + Album Title header".into());
        }

        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn classify_csv_detects_direct_and_prelude_playlist_csvs_and_ignores_others() {
        let direct = "\u{feff}Video ID,Playlist Video Creation Timestamp\nzPUA2RB6EOg,2020-07-22T01:32:49+00:00\n";
        assert_eq!(classify_csv_str("Favorites.csv", direct), CsvKind::Playlist);

        let with_prelude = "\
Playlist ID,Channel ID,Time Created,Time Updated,Title,Description,Visibility
PL123,UC456,2020-01-01T00:00:00+00:00,2021-01-01T00:00:00+00:00,Road Trip,\"Songs\nfor driving\",Private

Video ID,Playlist Video Creation Timestamp
zPUA2RB6EOg,2020-07-22T01:32:49+00:00
";
        assert_eq!(
            classify_csv_str("road_trip.csv", with_prelude),
            CsvKind::Playlist
        );

        let random_csv = "Date,Event,Value\n2020-01-01,Click,5\n";
        assert_eq!(
            classify_csv_str("activity.csv", random_csv),
            CsvKind::Ignored
        );
    }

    #[test]
    fn parse_playlist_csv_handles_direct_format_bom_and_malformed_rows() {
        let csv = "\u{feff}Video ID,Playlist Video Creation Timestamp
zPUA2RB6EOg,2020-07-22T01:32:49+00:00
51x-MVIKrfc,
   ,2020-07-22T01:32:49+00:00
goodId12345,not-a-timestamp
";
        let parsed = parse_playlist_csv_str(
            SourceRootId::new("takeout-1").unwrap(),
            RelativePath::new("playlists/Favorites.csv").unwrap(),
            "Favorites",
            csv,
        )
        .expect("parse playlist");

        assert_eq!(parsed.record.playlist_name, "Favorites");
        assert_eq!(parsed.record.entries.len(), 3);
        assert_eq!(
            parsed.record.entries[0].video_id,
            VideoId::new("zPUA2RB6EOg").unwrap()
        );
        assert_eq!(
            parsed.record.entries[0].added_at,
            Some(Timestamp::parse_rfc3339("2020-07-22T01:32:49Z").unwrap())
        );
        assert_eq!(
            parsed.record.entries[1].video_id,
            VideoId::new("51x-MVIKrfc").unwrap()
        );
        assert_eq!(parsed.record.entries[1].added_at, None);
        assert_eq!(
            parsed.record.entries[2].video_id,
            VideoId::new("goodId12345").unwrap()
        );
        assert_eq!(parsed.record.entries[2].added_at, None);
        // Empty Video ID row + malformed timestamp row = 2 row errors
        assert_eq!(parsed.row_errors.len(), 2);
    }

    #[test]
    fn parse_playlist_csv_extracts_title_from_takeout_prelude() {
        let csv = "\
Playlist ID,Channel ID,Time Created,Time Updated,Title,Description,Visibility
PL123,UC456,2020-01-01T00:00:00+00:00,2021-01-01T00:00:00+00:00,Road Trip 2026,\"Line 1\nLine 2\",Private

Video ID,Playlist Video Creation Timestamp
zPUA2RB6EOg,2020-07-22T01:32:49+00:00
51x-MVIKrfc,2020-07-22T01:33:00+00:00
";
        let parsed = parse_playlist_csv_str(
            SourceRootId::new("takeout-1").unwrap(),
            RelativePath::new("playlists/PL123.csv").unwrap(),
            "PL123",
            csv,
        )
        .expect("parse prelude playlist");

        assert_eq!(parsed.record.playlist_name, "Road Trip 2026");
        assert_eq!(parsed.record.entries.len(), 2);
        assert!(parsed.row_errors.is_empty());
    }

    #[test]
    fn parse_companion_metadata_csv_supports_multiple_artist_columns_and_optional_video_id() {
        let csv = "\u{feff}Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2
zPUA2RB6EOg,Shine On You Crazy Diamond,Wish You Were Here,Pink Floyd,
,Track Without Video ID,Some Album,Artist A,Artist B
bad id with spaces,Still Keep Metadata,Album X,Artist C,
";
        let parsed = parse_companion_metadata_csv_str(
            RelativePath::new("music library songs.csv").unwrap(),
            csv,
        )
        .expect("parse companion metadata");

        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(
            parsed.entries[0].video_id,
            Some(VideoId::new("zPUA2RB6EOg").unwrap())
        );
        assert_eq!(
            parsed.entries[0].title.as_deref(),
            Some("Shine On You Crazy Diamond")
        );
        assert_eq!(
            parsed.entries[0].album.as_deref(),
            Some("Wish You Were Here")
        );
        assert_eq!(parsed.entries[0].artists, vec!["Pink Floyd"]);

        assert_eq!(parsed.entries[1].video_id, None);
        assert_eq!(parsed.entries[1].artists, vec!["Artist A", "Artist B"]);

        assert_eq!(parsed.entries[2].video_id, None);
        assert_eq!(parsed.row_errors.len(), 1);
    }

    #[test]
    fn parse_playlist_csv_falls_back_to_untitled_and_reports_accurate_line_numbers() {
        let csv = "\
Playlist ID,Title,Description
PL1,,\"Line 2
Line 3\"

Video ID,Playlist Video Creation Timestamp
goodVid,bad-ts
";
        let parsed = parse_playlist_csv_str(
            SourceRootId::new("takeout-1").unwrap(),
            RelativePath::new("playlists/empty.csv").unwrap(),
            "   ",
            csv,
        )
        .expect("parse playlist");

        assert_eq!(parsed.record.playlist_name, "Untitled Playlist");
        assert_eq!(parsed.row_errors.len(), 1);
        assert!(
            parsed.row_errors[0].starts_with("line 6:"),
            "expected line 6, got {:?}",
            parsed.row_errors[0]
        );
    }

    #[test]
    fn csv_file_helpers_classify_parse_and_report_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pl_path = dir.path().join("Workout.csv");
        std::fs::write(
            &pl_path,
            "Video ID,Playlist Video Creation Timestamp\nvid1,2020-07-22T01:32:49+00:00\n",
        )
        .unwrap();
        assert_eq!(classify_csv_file(&pl_path).unwrap(), CsvKind::Playlist);
        let parsed_pl = parse_playlist_csv_file(
            SourceRootId::new("takeout-1").unwrap(),
            RelativePath::new("Workout.csv").unwrap(),
            &pl_path,
        )
        .expect("parse playlist file");
        assert_eq!(parsed_pl.record.playlist_name, "Workout");
        assert_eq!(parsed_pl.record.entries.len(), 1);

        let meta_path = dir.path().join("music library songs.csv");
        std::fs::write(&meta_path, "Video ID,Song Title\nvid1,Track\n").unwrap();
        assert_eq!(
            classify_csv_file(&meta_path).unwrap(),
            CsvKind::CompanionMetadata
        );
        let parsed_meta = parse_companion_metadata_csv_file(
            RelativePath::new("music library songs.csv").unwrap(),
            &meta_path,
        )
        .expect("parse meta file");
        assert_eq!(parsed_meta.entries.len(), 1);

        // Unrecognized headers return Parse error
        assert!(matches!(
            parse_playlist_csv_str(
                SourceRootId::new("takeout-1").unwrap(),
                RelativePath::new("bad.csv").unwrap(),
                "bad",
                "Foo,Bar\n1,2\n"
            ),
            Err(CsvParseError::Parse(_))
        ));
        assert!(matches!(
            parse_companion_metadata_csv_str(
                RelativePath::new("bad.csv").unwrap(),
                "Foo,Bar\n1,2\n"
            ),
            Err(CsvParseError::Parse(_))
        ));
        // Missing file returns Io error
        assert!(matches!(
            parse_playlist_csv_file(
                SourceRootId::new("takeout-1").unwrap(),
                RelativePath::new("missing.csv").unwrap(),
                &dir.path().join("missing.csv")
            ),
            Err(CsvParseError::Io(_))
        ));
    }

    #[test]
    fn parse_takeout_duration_ms_handles_google_takeout_formats() {
        let cases = [
            ("16s", Some(16_000)),
            ("6.037s", Some(6_037)),
            ("12.399s", Some(12_399)),
            ("1m59.536s", Some(119_536)),
            ("2m", Some(120_000)),
            ("2m0s", Some(120_000)),
            ("1h2m3.45s", Some(3_723_450)),
            ("500ms", Some(500)),
            ("1.5s", Some(1_500)),
            ("", None),
            ("   ", None),
            ("invalid", None),
            ("-5s", None),
            ("10x", None),
        ];

        let mut failures = Vec::new();
        for (input, expected) in cases {
            let actual = parse_takeout_duration_ms(input);
            if actual != expected {
                failures.push(format!("{input:?}: got {actual:?}, expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn parse_companion_metadata_csv_extracts_uploads_duration_and_quoted_titles() {
        let csv = "\
Song Title,Album Title,Artist Name 1,Artist Name 2,Duration
\"\"\"45\"\"\",Handwritten,The Gaslight Anthem,,3m22.5s
A Lot Of Nothing: IX,In Keeping Secrets Of Silent Earth: 3,Coheed & Cambria,Coheed And Cambria,6.037s
Bad Duration Song,Album,Artist,,not-a-duration
";
        let parsed = parse_companion_metadata_csv_str(
            RelativePath::new("music uploads metadata.csv").unwrap(),
            csv,
        )
        .expect("parse uploads metadata");

        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.entries[0].title.as_deref(), Some("\"45\""));
        assert_eq!(parsed.entries[0].duration_ms, Some(202_500));
        assert_eq!(parsed.entries[1].duration_ms, Some(6_037));
        assert_eq!(
            parsed.entries[1].artists,
            vec!["Coheed & Cambria", "Coheed And Cambria"]
        );
        assert_eq!(parsed.entries[2].duration_ms, None);
        assert_eq!(parsed.row_errors.len(), 1);
    }
}
