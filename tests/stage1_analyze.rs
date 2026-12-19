use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};
use walkdir::WalkDir;

use music_organizer::domain::analysis::{AnalysisCatalog, AnalysisErrorKind};
use music_organizer::domain::audio::{AudioFormat, TrackNumber};
use music_organizer::domain::ids::ContentHash;
use music_organizer::domain::source::SourceRole;
use music_organizer::domain::time::TrackDuration;
use music_organizer::io::hasher;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_music_organizer"))
}

fn make_valid_mp3_bytes(frames: usize) -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    let mut bytes = Vec::with_capacity(frames * frame.len());
    for _ in 0..frames {
        bytes.extend_from_slice(&frame);
    }
    bytes
}

fn make_valid_wav_bytes(sample_frames: u32) -> Vec<u8> {
    let data_len = sample_frames * 4;
    let riff_size = 36 + data_len;
    let mut buf = Vec::with_capacity((44 + data_len) as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&44_100u32.to_le_bytes());
    buf.extend_from_slice(&176_400u32.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.resize(buf.len() + data_len as usize, 0);
    buf
}

fn write_tagged_mp3(path: &Path, artist: &str, album: &str, title: &str, track: u32) {
    std::fs::write(path, make_valid_mp3_bytes(8)).expect("write mp3");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::AlbumArtist, artist.to_string());
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.set_track(track);
    tag.save_to_path(path, WriteOptions::default())
        .expect("write id3v2 fixture");
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, (u64, ContentHash)> {
    let mut map = BTreeMap::new();
    for entry in WalkDir::new(root).sort_by_file_name() {
        let entry = entry.expect("walk snapshot");
        if entry.file_type().is_file() {
            let rel = entry.path().strip_prefix(root).unwrap().to_path_buf();
            let (hash, size) = hasher::hash_file(entry.path()).expect("hash snapshot file");
            map.insert(rel, (size, hash));
        }
    }
    map
}

#[test]
fn stage1_analyze_e2e_multi_root_read_only_and_deterministic() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout1 = tmp.path().join("Takeout");
    let takeout2 = tmp.path().join("Takeout 2");
    let existing = tmp.path().join("ExistingLibrary");
    let target = tmp.path().join("UnifiedTarget");
    let out_dir = tmp.path().join("artifacts");

    // 1. Populate Takeout 1
    let t1_uploads = takeout1.join("YouTube and YouTube Music/music-uploads");
    let t1_playlists = takeout1.join("YouTube and YouTube Music/playlists");
    let t1_meta = takeout1.join("YouTube and YouTube Music/music (library and uploads)");
    let t1_assets = takeout1.join("assets");
    std::fs::create_dir_all(&t1_uploads).unwrap();
    std::fs::create_dir_all(&t1_playlists).unwrap();
    std::fs::create_dir_all(&t1_meta).unwrap();
    std::fs::create_dir_all(&t1_assets).unwrap();

    let shine_on_path = t1_uploads.join("Shine On.mp3");
    write_tagged_mp3(
        &shine_on_path,
        "Pink Floyd",
        "Wish You Were Here",
        "Shine On You Crazy Diamond",
        1,
    );
    std::fs::write(
        t1_uploads.join("mystery_track.wav"),
        make_valid_wav_bytes(4_410),
    )
    .unwrap();
    // Extensionless Takeout audio export (detected via magic bytes)
    std::fs::write(
        t1_uploads.join("The Innsmouth Look"),
        make_valid_mp3_bytes(6),
    )
    .unwrap();

    // 2-section playlist with prelude Title
    std::fs::write(
        t1_playlists.join("PL01.csv"),
        "\
Playlist ID,Channel ID,Time Created,Time Updated,Title,Description,Visibility
PL01,UC01,2020-01-01T00:00:00+00:00,2021-01-01T00:00:00+00:00,Late Night Classics,Chill tracks,Private

Video ID,Playlist Video Creation Timestamp
zPUA2RB6EOg,2020-07-22T01:32:49+00:00
51x-MVIKrfc,2020-07-22T01:33:10+00:00
",
    )
    .unwrap();

    // Direct 1-section playlist with one malformed timestamp row
    std::fs::write(
        t1_playlists.join("Favorites.csv"),
        "\
Video ID,Playlist Video Creation Timestamp
unmappedVid9,2020-08-01T00:00:00+00:00
zPUA2RB6EOg,bad-timestamp
",
    )
    .unwrap();

    // Companion metadata CSVs
    std::fs::write(
        t1_meta.join("music library songs.csv"),
        "\
Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2
zPUA2RB6EOg,Shine On You Crazy Diamond,Wish You Were Here,Pink Floyd,
51x-MVIKrfc,Speak To Me,Dark Side of the Moon,Pink Floyd,
",
    )
    .unwrap();
    std::fs::write(
        t1_meta.join("music uploads metadata.csv"),
        "\
Song Title,Album Title,Artist Name 1,Artist Name 2,Duration
Mystery Track,Unknown Tapes,Anonymous,,1m59.536s
",
    )
    .unwrap();

    // Takeout boilerplate + stray non-album-art image
    std::fs::write(
        takeout1.join("archive_browser.html"),
        "<html>Takeout</html>",
    )
    .unwrap();
    std::fs::write(t1_assets.join("logo.png"), b"takeout-banner-png").unwrap();

    // 2. Populate Takeout 2 (exact duplicate + corrupt MP3)
    let t2_uploads = takeout2.join("uploads");
    std::fs::create_dir_all(&t2_uploads).unwrap();
    std::fs::copy(&shine_on_path, t2_uploads.join("Shine On Copy.mp3")).unwrap();
    std::fs::write(t2_uploads.join("corrupt_upload.mp3"), b"corrupt-mp3-data").unwrap();

    // 3. Populate Existing Library (<Album>/ with cover.jpg)
    let existing_album = existing.join("Dark Side of the Moon");
    std::fs::create_dir_all(&existing_album).unwrap();
    let speak_to_me_path = existing_album.join("01 - Speak To Me.mp3");
    write_tagged_mp3(
        &speak_to_me_path,
        "Pink Floyd",
        "Dark Side of the Moon",
        "Speak To Me",
        1,
    );
    std::fs::write(existing_album.join("cover.jpg"), b"album-cover-jpeg").unwrap();

    // 4. Populate Existing Unified Target (incremental run)
    let target_album = target.join("Pink Floyd/Dark Side of the Moon");
    std::fs::create_dir_all(&target_album).unwrap();
    std::fs::copy(&speak_to_me_path, target_album.join("01 - Speak To Me.mp3")).unwrap();

    // Snapshot all four roots BEFORE running Stage 1
    let before_t1 = snapshot_tree(&takeout1);
    let before_t2 = snapshot_tree(&takeout2);
    let before_existing = snapshot_tree(&existing);
    let before_target = snapshot_tree(&target);

    let out_json_1 = out_dir.join("analysis_1.json");
    let out_md_1 = out_dir.join("analysis_report_1.md");

    let run1 = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout1)
        .arg("--takeout")
        .arg(&takeout2)
        .arg("--existing-library")
        .arg(&existing)
        .arg("--target-library")
        .arg(&target)
        .arg("--output")
        .arg(&out_json_1)
        .arg("--report")
        .arg(&out_md_1)
        .output()
        .expect("run music_organizer analyze (1)");

    assert!(
        run1.status.success(),
        "analyze failed (code {:?}): stderr={}",
        run1.status.code(),
        String::from_utf8_lossy(&run1.stderr)
    );

    // Assert strict read-only invariant across all scanned roots
    assert_eq!(snapshot_tree(&takeout1), before_t1, "Takeout 1 modified!");
    assert_eq!(snapshot_tree(&takeout2), before_t2, "Takeout 2 modified!");
    assert_eq!(
        snapshot_tree(&existing),
        before_existing,
        "ExistingLibrary modified!"
    );
    assert_eq!(
        snapshot_tree(&target),
        before_target,
        "UnifiedTarget modified!"
    );

    // Inspect generated analysis.json
    let raw_json_1 = std::fs::read_to_string(&out_json_1).expect("read analysis_1.json");
    let catalog1 = AnalysisCatalog::from_json_str(&raw_json_1).expect("parse analysis_1.json");

    assert_eq!(catalog1.schema_version, 1);
    assert_eq!(catalog1.roots.len(), 4);
    assert_eq!(catalog1.roots[0].role, SourceRole::TakeoutExport);
    assert_eq!(catalog1.roots[1].role, SourceRole::TakeoutExport);
    assert_eq!(catalog1.roots[2].role, SourceRole::ExistingLibrary);
    assert_eq!(catalog1.roots[3].role, SourceRole::ExistingUnifiedTarget);

    // 6 valid audio files (Shine On x2, mystery_track.wav, The Innsmouth Look, Speak To Me x2)
    assert_eq!(catalog1.audio_files.len(), 6);
    assert!(catalog1.audio_files.iter().any(|f| {
        f.original_filename == "The Innsmouth Look" && f.properties.format == AudioFormat::Mp3
    }));
    let shine_entry = catalog1
        .audio_files
        .iter()
        .find(|f| f.original_filename == "Shine On.mp3")
        .expect("Shine On.mp3 cataloged");
    assert_eq!(shine_entry.properties.format, AudioFormat::Mp3);
    assert_eq!(shine_entry.tags.artist.as_deref(), Some("Pink Floyd"));
    assert_eq!(
        shine_entry.tags.album.as_deref(),
        Some("Wish You Were Here")
    );
    assert_eq!(
        shine_entry.tags.title.as_deref(),
        Some("Shine On You Crazy Diamond")
    );
    assert_eq!(
        shine_entry.tags.track_number,
        Some(TrackNumber::new(1).unwrap())
    );

    let shine_copy = catalog1
        .audio_files
        .iter()
        .find(|f| f.original_filename == "Shine On Copy.mp3")
        .expect("Shine On Copy.mp3 cataloged");
    assert_eq!(shine_copy.content_hash, shine_entry.content_hash);

    // Only cover.jpg inside audio folder is AlbumArt; stray logo.png is Ignored
    assert_eq!(catalog1.album_art.len(), 1);
    assert_eq!(
        catalog1.album_art[0].rel_path.as_str(),
        "Dark Side of the Moon/cover.jpg"
    );

    // Playlists
    assert_eq!(catalog1.playlists.len(), 2);
    let names: Vec<&str> = catalog1
        .playlists
        .iter()
        .map(|p| p.playlist_name.as_str())
        .collect();
    assert!(names.contains(&"Late Night Classics"));
    assert!(names.contains(&"Favorites"));

    // Companion metadata (including parsed Duration from music uploads metadata.csv)
    assert_eq!(catalog1.takeout_metadata.len(), 3);
    assert!(catalog1.takeout_metadata.iter().any(|m| {
        m.title.as_deref() == Some("Mystery Track")
            && m.duration == Some(TrackDuration::from_millis(119_536))
    }));

    // Ignored boilerplate (archive_browser.html + assets/logo.png)
    assert_eq!(catalog1.ignored_summary.total_files, 2);
    assert_eq!(
        catalog1
            .ignored_summary
            .by_extension
            .get("html")
            .map(|s| s.file_count),
        Some(1)
    );
    assert_eq!(
        catalog1
            .ignored_summary
            .by_extension
            .get("png")
            .map(|s| s.file_count),
        Some(1)
    );

    // Errors capture corrupt MP3 + malformed playlist timestamp without aborting
    assert_eq!(catalog1.errors.len(), 2);
    assert!(
        catalog1
            .errors
            .iter()
            .any(|e| e.kind == AnalysisErrorKind::AudioProbe
                && e.rel_path.as_str() == "uploads/corrupt_upload.mp3")
    );
    assert!(
        catalog1
            .errors
            .iter()
            .any(|e| e.kind == AnalysisErrorKind::CsvParse
                && e.rel_path.as_str().ends_with("Favorites.csv"))
    );

    // Report sanity checks
    let report_md = std::fs::read_to_string(&out_md_1).expect("read report");
    assert!(report_md.contains("# Stage 1 Analysis Report"));
    assert!(report_md.contains("takeout-1"));
    assert!(report_md.contains("existing-1"));
    assert!(report_md.contains("target"));
    assert!(report_md.contains("66.7%")); // 2 of 3 distinct playlist Video IDs covered
    assert!(report_md.contains("corrupt_upload.mp3"));

    // Determinism check: second run yields identical catalog (modulo created_at)
    let out_json_2 = out_dir.join("analysis_2.json");
    let out_md_2 = out_dir.join("analysis_report_2.md");
    let run2 = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout1)
        .arg("--takeout")
        .arg(&takeout2)
        .arg("--existing-library")
        .arg(&existing)
        .arg("--target-library")
        .arg(&target)
        .arg("--output")
        .arg(&out_json_2)
        .arg("--report")
        .arg(&out_md_2)
        .output()
        .expect("run music_organizer analyze (2)");
    assert!(run2.status.success());

    let mut catalog2 =
        AnalysisCatalog::from_json_str(&std::fs::read_to_string(&out_json_2).unwrap()).unwrap();
    catalog2.created_at = catalog1.created_at;
    assert_eq!(catalog1, catalog2);
}

#[test]
fn stage1_analyze_refuses_writing_artifacts_inside_source_roots() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    std::fs::create_dir_all(&takeout).unwrap();
    std::fs::write(takeout.join("song.wav"), make_valid_wav_bytes(4_410)).unwrap();

    let bad_output = takeout.join("analysis.json");
    let ok_report = tmp.path().join("report.md");

    let output = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--output")
        .arg(&bad_output)
        .arg("--report")
        .arg(&ok_report)
        .output()
        .expect("run analyze with output inside source");

    assert_eq!(output.status.code(), Some(2));
    assert!(!bad_output.exists());
}

#[test]
fn stage1_analyze_target_cache_reuses_unchanged_and_handles_changes_and_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let target = tmp.path().join("Unified");
    let target_album = target.join("Artist/Album");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&takeout).unwrap();
    std::fs::create_dir_all(&target_album).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    std::fs::write(takeout.join("new.wav"), make_valid_wav_bytes(4_410)).unwrap();
    let track1 = target_album.join("01 - First.wav");
    let track2 = target_album.join("02 - Second.wav");
    std::fs::write(&track1, make_valid_wav_bytes(4_410)).unwrap();
    std::fs::write(&track2, make_valid_wav_bytes(8_820)).unwrap();
    std::fs::write(target_album.join("cover.jpg"), b"cover-bytes").unwrap();

    let cache_path = work.join("target_cache.json");
    let analysis_json = work.join("analysis.json");
    let report_md = work.join("report.md");

    // 1. Refuse storing cache inside --target-library (exit code 2)
    let inside_cache = target.join("target_cache.json");
    let bad_loc = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--target-library")
        .arg(&target)
        .arg("--target-cache")
        .arg(&inside_cache)
        .arg("--output")
        .arg(&analysis_json)
        .arg("--report")
        .arg(&report_md)
        .output()
        .expect("run analyze with cache inside target");
    assert_eq!(bad_loc.status.code(), Some(2));
    assert!(!inside_cache.exists());

    // 2. First run builds cache (0 reused, 2 audio + 1 art hashed)
    let run1 = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--target-library")
        .arg(&target)
        .arg("--target-cache")
        .arg(&cache_path)
        .arg("--output")
        .arg(&analysis_json)
        .arg("--report")
        .arg(&report_md)
        .output()
        .expect("run analyze (1)");
    assert!(
        run1.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&run1.stderr)
    );
    let stdout1 = String::from_utf8_lossy(&run1.stdout);
    assert!(
        stdout1.contains("0 audio reused, 2 hashed/probed; 0 art reused, 1 hashed"),
        "unexpected stdout1: {stdout1}"
    );
    assert!(cache_path.is_file());

    // 3. Add a third track and remove the second; run2 reuses track1 + cover and hashes track3
    let track3 = target_album.join("03 - Third.wav");
    std::fs::remove_file(&track2).unwrap();
    std::fs::write(&track3, make_valid_wav_bytes(13_230)).unwrap();

    let run2 = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--target-library")
        .arg(&target)
        .arg("--target-cache")
        .arg(&cache_path)
        .arg("--output")
        .arg(&analysis_json)
        .arg("--report")
        .arg(&report_md)
        .output()
        .expect("run analyze (2)");
    assert!(
        run2.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&run2.stderr)
    );
    let stdout2 = String::from_utf8_lossy(&run2.stdout);
    assert!(
        stdout2.contains("1 audio reused, 1 hashed/probed; 1 art reused, 0 hashed"),
        "unexpected stdout2: {stdout2}"
    );
    let catalog2 =
        AnalysisCatalog::from_json_str(&std::fs::read_to_string(&analysis_json).unwrap()).unwrap();
    let target_files: Vec<&str> = catalog2
        .audio_files
        .iter()
        .filter(|f| f.root_id.as_str() == "target")
        .map(|f| f.rel_path.as_str())
        .collect();
    assert_eq!(
        target_files,
        vec!["Artist/Album/01 - First.wav", "Artist/Album/03 - Third.wav"]
    );

    // 4. --verify-target-hashes forces full re-hashing
    let run3 = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--target-library")
        .arg(&target)
        .arg("--target-cache")
        .arg(&cache_path)
        .arg("--verify-target-hashes")
        .arg("--output")
        .arg(&analysis_json)
        .arg("--report")
        .arg(&report_md)
        .output()
        .expect("run analyze (3)");
    assert!(run3.status.success());
    let stdout3 = String::from_utf8_lossy(&run3.stdout);
    assert!(
        stdout3.contains("0 audio reused, 2 hashed/probed; 0 art reused, 1 hashed"),
        "unexpected stdout3: {stdout3}"
    );

    // 5. Unsupported schema version in cache fails with exit code 2
    std::fs::write(&cache_path, r#"{"schema_version": 99}"#).unwrap();
    let bad_schema = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--target-library")
        .arg(&target)
        .arg("--target-cache")
        .arg(&cache_path)
        .arg("--output")
        .arg(&analysis_json)
        .arg("--report")
        .arg(&report_md)
        .output()
        .expect("run analyze with bad cache schema");
    assert_eq!(bad_schema.status.code(), Some(2));
}
