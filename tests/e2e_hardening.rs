use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};
use walkdir::WalkDir;

use music_organizer::domain::ids::ContentHash;
use music_organizer::domain::plan::MigrationPlan;
use music_organizer::io::hasher;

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

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_music_organizer"))
}

fn run_ok(args: &[&str]) -> std::process::Output {
    let output = bin().args(args).output().expect("spawn music_organizer");
    assert!(
        output.status.success(),
        "command `music_organizer {}` failed (code {:?})\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

fn make_valid_mp3_bytes(frames: usize, seed: u8) -> Vec<u8> {
    let mut frame = vec![seed; 417];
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

fn write_tagged_audio(
    path: &Path,
    bytes: Vec<u8>,
    artist: &str,
    album: &str,
    title: &str,
    track: u32,
    disc: Option<u32>,
) {
    std::fs::write(path, bytes).expect("write audio fixture");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::AlbumArtist, artist.to_string());
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.set_track(track);
    if let Some(d) = disc {
        tag.set_disk(d);
    }
    tag.save_to_path(path, WriteOptions::default())
        .expect("write id3v2 fixture");
}

#[test]
fn e2e_incremental_two_wave_migration_preserves_target_casing_and_updates_playlists() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout1 = tmp.path().join("Takeout1");
    let takeout2 = tmp.path().join("Takeout2");
    let existing = tmp.path().join("ExistingLibrary");
    let target_root = tmp.path().join("UnifiedLibrary");
    let artifacts = tmp.path().join("artifacts");

    // Wave 1 fixtures
    let t1_uploads = takeout1.join("YouTube and YouTube Music/music (library and uploads)");
    let t1_playlists = takeout1.join("YouTube and YouTube Music/playlists");
    let ex_album = existing.join("Back In Black");
    std::fs::create_dir_all(&t1_uploads).unwrap();
    std::fs::create_dir_all(&t1_playlists).unwrap();
    std::fs::create_dir_all(&ex_album).unwrap();

    write_tagged_audio(
        &ex_album.join("01 - Hells Bells.mp3"),
        make_valid_mp3_bytes(32, 0x11),
        "AC/DC",
        "Back In Black",
        "Hells Bells",
        1,
        None,
    );
    std::fs::write(ex_album.join("cover.jpg"), b"\xFF\xD8\xFF\xE0wave1-cover").unwrap();

    std::fs::write(
        t1_uploads.join("music library songs.csv"),
        "Video ID,Song Title,Album Title,Artist Name 1\n\
         vid_t1,Hells Bells,Back In Black,AC/DC\n\
         vid_t2,Shoot to Thrill,Back In Black,AC/DC\n",
    )
    .unwrap();
    std::fs::write(
        t1_playlists.join("Rock.csv"),
        "Video ID,Playlist Video Creation Timestamp\n\
         vid_t1,2020-07-22T01:17:12+00:00\n\
         vid_t2,2020-07-22T01:17:13+00:00\n",
    )
    .unwrap();

    let t1_before = snapshot_tree(&takeout1);
    let ex_before = snapshot_tree(&existing);

    // Wave 1: analyze -> plan -> execute
    let a1 = artifacts.join("a1.json");
    let p1 = artifacts.join("p1.json");
    run_ok(&[
        "analyze",
        "--takeout",
        takeout1.to_str().unwrap(),
        "--existing-library",
        existing.to_str().unwrap(),
        "--output",
        a1.to_str().unwrap(),
        "--report",
        artifacts.join("a1.md").to_str().unwrap(),
    ]);
    run_ok(&[
        "plan",
        "--analysis",
        a1.to_str().unwrap(),
        "--target-root",
        target_root.to_str().unwrap(),
        "--use-takeout-csv",
        "--output",
        p1.to_str().unwrap(),
        "--report",
        artifacts.join("p1.md").to_str().unwrap(),
    ]);
    run_ok(&[
        "execute",
        "--plan",
        p1.to_str().unwrap(),
        "--space-margin-mb",
        "0",
        "--log",
        artifacts.join("e1.jsonl").to_str().unwrap(),
        "--report",
        artifacts.join("e1.md").to_str().unwrap(),
    ]);

    let wave1_m3u8 = std::fs::read_to_string(target_root.join("Playlists/Rock.m3u8")).unwrap();
    assert!(wave1_m3u8.contains("../AC_DC/Back In Black/01 - Hells Bells.mp3\n"));
    assert!(!wave1_m3u8.contains("Shoot to Thrill"));

    // Wave 2: add Takeout2 with Track 2 using lowercase album casing (`back in black`)
    //         AND a byte-identical copy of Track 1
    let t2_uploads = takeout2.join("YouTube and YouTube Music/music (library and uploads)");
    std::fs::create_dir_all(&t2_uploads).unwrap();
    std::fs::copy(
        ex_album.join("01 - Hells Bells.mp3"),
        t2_uploads.join("Hells Bells dup.mp3"),
    )
    .unwrap();
    write_tagged_audio(
        &t2_uploads.join("Shoot to Thrill.mp3"),
        make_valid_mp3_bytes(36, 0x22),
        "ac/dc",
        "back in black",
        "Shoot to Thrill",
        2,
        None,
    );
    let t2_before = snapshot_tree(&takeout2);

    // Wave 2: analyze (including --target-library) -> plan -> execute
    let a2 = artifacts.join("a2.json");
    let p2 = artifacts.join("p2.json");
    run_ok(&[
        "analyze",
        "--takeout",
        takeout1.to_str().unwrap(),
        "--takeout",
        takeout2.to_str().unwrap(),
        "--existing-library",
        existing.to_str().unwrap(),
        "--target-library",
        target_root.to_str().unwrap(),
        "--output",
        a2.to_str().unwrap(),
        "--report",
        artifacts.join("a2.md").to_str().unwrap(),
    ]);
    run_ok(&[
        "plan",
        "--analysis",
        a2.to_str().unwrap(),
        "--target-root",
        target_root.to_str().unwrap(),
        "--use-takeout-csv",
        "--output",
        p2.to_str().unwrap(),
        "--report",
        artifacts.join("p2.md").to_str().unwrap(),
    ]);

    let plan2 = MigrationPlan::from_json_str(&std::fs::read_to_string(&p2).unwrap()).unwrap();
    // Track 1 already present in UnifiedLibrary -> only Track 2 is scheduled to copy!
    assert_eq!(plan2.already_in_target.len(), 1);
    assert_eq!(plan2.copy_operations.len(), 1);
    // Casing inherited from ExistingUnifiedTarget (`AC_DC/Back In Black/`, NOT `ac_dc/back in black/`)
    assert_eq!(
        plan2.copy_operations[0].target_rel_path.as_str(),
        "AC_DC/Back In Black/02 - Shoot to Thrill.mp3"
    );

    run_ok(&[
        "execute",
        "--plan",
        p2.to_str().unwrap(),
        "--space-margin-mb",
        "0",
        "--log",
        artifacts.join("e2.jsonl").to_str().unwrap(),
        "--report",
        artifacts.join("e2.md").to_str().unwrap(),
    ]);

    assert!(
        target_root
            .join("AC_DC/Back In Black/02 - Shoot to Thrill.mp3")
            .is_file()
    );
    // Playlist updated atomically with both Wave 1 and Wave 2 tracks
    let wave2_m3u8 = std::fs::read_to_string(target_root.join("Playlists/Rock.m3u8")).unwrap();
    assert!(wave2_m3u8.contains("../AC_DC/Back In Black/01 - Hells Bells.mp3\n"));
    assert!(wave2_m3u8.contains("../AC_DC/Back In Black/02 - Shoot to Thrill.mp3\n"));

    // All three read-only source roots remain completely untouched
    assert_eq!(snapshot_tree(&takeout1), t1_before);
    assert_eq!(snapshot_tree(&takeout2), t2_before);
    assert_eq!(snapshot_tree(&existing), ex_before);
}

#[test]
fn e2e_unicode_reserved_names_multidisc_collisions_and_full_override_roundtrip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let existing = tmp.path().join("ExistingLibrary");
    let target_root = tmp.path().join("UnifiedLibrary");
    let artifacts = tmp.path().join("artifacts");

    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    let playlists = takeout.join("YouTube and YouTube Music/playlists");
    let multi_dir = existing.join("Double Album");
    std::fs::create_dir_all(&uploads).unwrap();
    std::fs::create_dir_all(&playlists).unwrap();
    std::fs::create_dir_all(&multi_dir).unwrap();

    // 1. NFD Unicode artist (`Cafe\u{0301}`) + Windows-reserved album (`CON`) + multi-disc
    write_tagged_audio(
        &multi_dir.join("d1t1.mp3"),
        make_valid_mp3_bytes(30, 0x31),
        "Cafe\u{0301}",
        "CON",
        "Opening?",
        1,
        Some(1),
    );
    write_tagged_audio(
        &multi_dir.join("d2t1.mp3"),
        make_valid_mp3_bytes(30, 0x32),
        "Caf\u{00e9}",
        "CON",
        "Part: Two",
        1,
        Some(2),
    );

    // 2. Cross-format collision: WAV vs MP3 of same track
    write_tagged_audio(
        &multi_dir.join("collide.wav"),
        make_valid_wav_bytes(44_100),
        "Band",
        "Album",
        "Collide",
        1,
        None,
    );
    write_tagged_audio(
        &uploads.join("collide.mp3"),
        make_valid_mp3_bytes(34, 0x44),
        "Band",
        "Album",
        "Collide",
        1,
        None,
    );

    // 3. Tagless file to override via overrides.toml + another file to exclude
    let manual_src = uploads.join("mystery.mp3");
    let excluded_src = uploads.join("skipme.mp3");
    std::fs::write(&manual_src, make_valid_mp3_bytes(28, 0x55)).unwrap();
    std::fs::write(&excluded_src, make_valid_mp3_bytes(26, 0x66)).unwrap();
    let (manual_hash, _) = hasher::hash_file(&manual_src).unwrap();
    let (excluded_hash, _) = hasher::hash_file(&excluded_src).unwrap();

    std::fs::write(
        playlists.join("Custom.csv"),
        "Video ID,Playlist Video Creation Timestamp\n\
         vid_manual,2020-07-22T01:17:12+00:00\n",
    )
    .unwrap();

    let takeout_before = snapshot_tree(&takeout);
    let existing_before = snapshot_tree(&existing);

    // Stage 1: analyze
    let analysis_json = artifacts.join("analysis.json");
    run_ok(&[
        "analyze",
        "--takeout",
        takeout.to_str().unwrap(),
        "--existing-library",
        existing.to_str().unwrap(),
        "--output",
        analysis_json.to_str().unwrap(),
        "--report",
        artifacts.join("analysis.md").to_str().unwrap(),
    ]);

    // Stage 2 pass 1: --init-overrides
    let plan1_json = artifacts.join("plan1.json");
    let overrides_toml = artifacts.join("overrides.toml");
    run_ok(&[
        "plan",
        "--analysis",
        analysis_json.to_str().unwrap(),
        "--target-root",
        target_root.to_str().unwrap(),
        "--init-overrides",
        overrides_toml.to_str().unwrap(),
        "--output",
        plan1_json.to_str().unwrap(),
        "--report",
        artifacts.join("plan1.md").to_str().unwrap(),
    ]);
    let plan1 =
        MigrationPlan::from_json_str(&std::fs::read_to_string(&plan1_json).unwrap()).unwrap();
    assert_eq!(plan1.collisions.len(), 1);
    let col_id = &plan1.collisions[0].collision_id;

    // Edit overrides.toml: metadata override + keep_both collision + playlist override + exclusion
    let edited = format!(
        r#"
schema_version = 1

[[metadata_overrides]]
content_hash = "{manual_hash}"
artist = "Manual Artist"
album = "Manual Album"
title = "Solved Track"
track_number = 7

[[collision_overrides]]
collision_id = "{col_id}"
resolution = "keep_both"

[[playlist_overrides]]
video_id = "vid_manual"
target_rel_path = "Manual Artist/Manual Album/07 - Solved Track.mp3"

[exclusions]
content_hashes = ["{excluded_hash}"]
playlist_names = []
"#
    );
    std::fs::write(&overrides_toml, edited).unwrap();

    // Stage 2 pass 2 -> Stage 3 execute
    let plan2_json = artifacts.join("plan2.json");
    run_ok(&[
        "plan",
        "--analysis",
        analysis_json.to_str().unwrap(),
        "--target-root",
        target_root.to_str().unwrap(),
        "--overrides",
        overrides_toml.to_str().unwrap(),
        "--output",
        plan2_json.to_str().unwrap(),
        "--report",
        artifacts.join("plan2.md").to_str().unwrap(),
    ]);
    run_ok(&[
        "execute",
        "--plan",
        plan2_json.to_str().unwrap(),
        "--space-margin-mb",
        "0",
        "--log",
        artifacts.join("exec.jsonl").to_str().unwrap(),
        "--report",
        artifacts.join("exec.md").to_str().unwrap(),
    ]);

    // Verify exact sanitized NFC + Windows-reserved + multi-disc + keep_both + override layout
    let expected_files = [
        "Caf\u{00e9}/_CON/1-01 - Opening_.mp3",
        "Caf\u{00e9}/_CON/2-01 - Part_ Two.mp3",
        "Band/Album/01 - Collide.wav",
        "Band/Album/01 - Collide.mp3",
        "Manual Artist/Manual Album/07 - Solved Track.mp3",
        "Playlists/Custom.m3u8",
    ];
    for rel in expected_files {
        assert!(
            target_root.join(rel).is_file(),
            "expected file missing at {rel}"
        );
    }
    assert!(!target_root.join("_Unsorted/skipme.mp3").exists());

    let custom_m3u8 = std::fs::read_to_string(target_root.join("Playlists/Custom.m3u8")).unwrap();
    assert!(custom_m3u8.contains("../Manual Artist/Manual Album/07 - Solved Track.mp3\n"));

    assert_eq!(snapshot_tree(&takeout), takeout_before);
    assert_eq!(snapshot_tree(&existing), existing_before);
}

#[test]
fn e2e_progress_and_timing_reported_across_all_three_stages() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    let target_root = tmp.path().join("Unified");
    let artifacts = tmp.path().join("artifacts");
    std::fs::create_dir_all(&uploads).unwrap();

    // 30 files (> PREFLIGHT_PROGRESS_INTERVAL = 25) to verify intermediate + final progress lines
    for i in 1..=30u32 {
        write_tagged_audio(
            &uploads.join(format!("track_{i:02}.mp3")),
            make_valid_mp3_bytes(20, i as u8),
            "Batch Artist",
            "Batch Album",
            &format!("Track {i:02}"),
            i,
            None,
        );
    }

    let analysis_json = artifacts.join("analysis.json");
    let analyze_out = run_ok(&[
        "analyze",
        "--takeout",
        takeout.to_str().unwrap(),
        "--output",
        analysis_json.to_str().unwrap(),
        "--report",
        artifacts.join("analysis.md").to_str().unwrap(),
    ]);
    let analyze_stdout = String::from_utf8_lossy(&analyze_out.stdout);
    assert!(analyze_stdout.contains("Scanning root 'takeout-1'"));
    assert!(analyze_stdout.contains("Analyzing 'takeout-1': 30/30 audio file(s)"));
    assert!(analyze_stdout.contains("Analyzed 1 root(s) in "));

    let plan_json = artifacts.join("plan.json");
    let plan_out = run_ok(&[
        "plan",
        "--analysis",
        analysis_json.to_str().unwrap(),
        "--target-root",
        target_root.to_str().unwrap(),
        "--output",
        plan_json.to_str().unwrap(),
        "--report",
        artifacts.join("plan.md").to_str().unwrap(),
    ]);
    assert!(String::from_utf8_lossy(&plan_out.stdout).contains("Planned in "));

    // Dry-run emits intermediate (25/30) and final (30/30) pre-flight progress + timing
    let dry_out = run_ok(&[
        "execute",
        "--plan",
        plan_json.to_str().unwrap(),
        "--dry-run",
        "--space-margin-mb",
        "0",
        "--log",
        artifacts.join("dry.jsonl").to_str().unwrap(),
        "--report",
        artifacts.join("dry.md").to_str().unwrap(),
    ]);
    let dry_stdout = String::from_utf8_lossy(&dry_out.stdout);
    assert!(dry_stdout.contains("Pre-flight: verifying 30 planned file(s)"));
    assert!(dry_stdout.contains("Pre-flight: verified 25/30 file(s)"));
    assert!(dry_stdout.contains("Pre-flight: verified 30/30 file(s)"));
    assert!(dry_stdout.contains("Pre-flight complete in "));
    assert!(dry_stdout.contains("Dry run passed in "));

    // Real execute reports phase timing breakdown in stdout and execution_report.md
    let exec_report = artifacts.join("exec.md");
    let exec_out = run_ok(&[
        "execute",
        "--plan",
        plan_json.to_str().unwrap(),
        "--space-margin-mb",
        "0",
        "--log",
        artifacts.join("exec.jsonl").to_str().unwrap(),
        "--report",
        exec_report.to_str().unwrap(),
    ]);
    let exec_stdout = String::from_utf8_lossy(&exec_out.stdout);
    assert!(exec_stdout.contains("Executed plan in "));
    assert!(exec_stdout.contains("(pre-flight "));
    assert!(exec_stdout.contains(", copy "));
    assert!(exec_stdout.contains(", playlists "));

    let report_md = std::fs::read_to_string(&exec_report).unwrap();
    assert!(report_md.contains("- **Total Elapsed**: "));
    assert!(report_md.contains("## Stage Timings"));
    assert!(report_md.contains("| Pre-Flight Verification |"));
    assert!(report_md.contains("| File Copies & Verification |"));
    assert!(report_md.contains("| Playlist Generation |"));
}
