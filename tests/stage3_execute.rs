use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};
use walkdir::WalkDir;

use music_organizer::domain::execution::{ExecutionEvent, ExecutionOutcome};
use music_organizer::domain::ids::ContentHash;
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

fn write_tagged_audio(
    path: &Path,
    bytes: Vec<u8>,
    artist: &str,
    album: &str,
    title: &str,
    track: u32,
) {
    std::fs::write(path, bytes).expect("write audio fixture");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::AlbumArtist, artist.to_string());
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.set_track(track);
    tag.save_to_path(path, WriteOptions::default())
        .expect("write id3v2 fixture");
}

#[test]
fn stage3_execute_full_pipeline_dry_run_execute_and_idempotent_resume() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let existing = tmp.path().join("ExistingLibrary");
    let target_root = tmp.path().join("UnifiedLibrary");
    let artifacts = tmp.path().join("artifacts");

    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    let playlists = takeout.join("YouTube and YouTube Music/playlists");
    let album_dir = existing.join("Wish You Were Here");
    std::fs::create_dir_all(&uploads).unwrap();
    std::fs::create_dir_all(&playlists).unwrap();
    std::fs::create_dir_all(&album_dir).unwrap();

    // 1. ExistingLibrary tagged MP3 + album art
    let shine_src = album_dir.join("01 - Shine On.mp3");
    write_tagged_audio(
        &shine_src,
        make_valid_mp3_bytes(48),
        "Pink Floyd",
        "Wish You Were Here",
        "Shine On",
        1,
    );
    let cover_src = album_dir.join("cover.jpg");
    std::fs::write(&cover_src, b"\xFF\xD8\xFF\xE0fake-jpeg-art").unwrap();

    // 2. Tagless Takeout MP3 resolved via --use-takeout-csv
    let coheed_src = uploads.join("A Lot Of Nothing_ IX.mp3");
    std::fs::write(&coheed_src, make_valid_mp3_bytes(40)).unwrap();
    std::fs::write(
        uploads.join("music uploads metadata.csv"),
        "Song Title,Album Title,Artist Name 1,Artist Name 2,Duration\n\
         A Lot Of Nothing: IX,In Keeping Secrets Of Silent Earth: 3,Coheed & Cambria,,1.04s\n",
    )
    .unwrap();
    std::fs::write(
        uploads.join("music library songs.csv"),
        "Video ID,Song Title,Album Title,Artist Name 1\n\
         vid_shine,Shine On,Wish You Were Here,Pink Floyd\n\
         vid_coheed,A Lot Of Nothing: IX,In Keeping Secrets Of Silent Earth: 3,Coheed & Cambria\n",
    )
    .unwrap();
    std::fs::write(
        playlists.join("Favorites.csv"),
        "Video ID,Playlist Video Creation Timestamp\n\
         vid_shine,2020-07-22T01:17:12+00:00\n\
         vid_coheed,2020-07-22T01:17:12+00:00\n",
    )
    .unwrap();

    let takeout_before = snapshot_tree(&takeout);
    let existing_before = snapshot_tree(&existing);

    // Stage 1: analyze
    let analysis_json = artifacts.join("analysis.json");
    let analysis_md = artifacts.join("analysis_report.md");
    assert!(
        bin()
            .args([
                "analyze",
                "--takeout",
                takeout.to_str().unwrap(),
                "--existing-library",
                existing.to_str().unwrap(),
                "--output",
                analysis_json.to_str().unwrap(),
                "--report",
                analysis_md.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .success()
    );

    // Stage 2: plan --use-takeout-csv
    let plan_json = artifacts.join("plan.json");
    let plan_md = artifacts.join("plan_report.md");
    assert!(
        bin()
            .args([
                "plan",
                "--analysis",
                analysis_json.to_str().unwrap(),
                "--target-root",
                target_root.to_str().unwrap(),
                "--use-takeout-csv",
                "--output",
                plan_json.to_str().unwrap(),
                "--report",
                plan_md.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .success()
    );

    // Stage 3a: execute --dry-run (exit 0, zero writes to target/log/report)
    let log_path = artifacts.join("execution_log.jsonl");
    let report_path = artifacts.join("execution_report.md");
    let dry_out = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--dry-run",
            "--space-margin-mb",
            "0",
            "--log",
            log_path.to_str().unwrap(),
            "--report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dry_out.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    assert!(String::from_utf8_lossy(&dry_out.stdout).contains("Dry run passed"));
    assert!(!target_root.exists());
    assert!(!log_path.exists());
    assert!(!report_path.exists());

    // Stage 3b: real execute (exit 0, verified copies + .m3u8 + real-time stdout)
    let exec_out = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--space-margin-mb",
            "0",
            "--log",
            log_path.to_str().unwrap(),
            "--report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        exec_out.status.success(),
        "execute failed: {}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&exec_out.stdout);
    assert!(stdout.contains("[SUCCESS] Pink Floyd/Wish You Were Here/01 - Shine On.mp3"));
    assert!(stdout.contains("[SUCCESS] Pink Floyd/Wish You Were Here/cover.jpg"));
    assert!(stdout.contains(
        "[SUCCESS] Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3"
    ));
    assert!(stdout.contains("[SUCCESS] Playlists/Favorites.m3u8"));

    // Verify bit-for-bit identical BLAKE3 hashes on target
    let shine_dst = target_root.join("Pink Floyd/Wish You Were Here/01 - Shine On.mp3");
    let cover_dst = target_root.join("Pink Floyd/Wish You Were Here/cover.jpg");
    let coheed_dst = target_root
        .join("Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3");
    assert_eq!(
        hasher::hash_file(&shine_dst).unwrap(),
        hasher::hash_file(&shine_src).unwrap()
    );
    assert_eq!(
        hasher::hash_file(&cover_dst).unwrap(),
        hasher::hash_file(&cover_src).unwrap()
    );
    assert_eq!(
        hasher::hash_file(&coheed_dst).unwrap(),
        hasher::hash_file(&coheed_src).unwrap()
    );

    // Verify .m3u8 playlist format (UTF-8 no BOM, #EXTM3U, #EXTINF, ../ relative paths)
    let m3u8 = std::fs::read_to_string(target_root.join("Playlists/Favorites.m3u8")).unwrap();
    assert!(!m3u8.starts_with('\u{FEFF}'));
    assert!(m3u8.starts_with("#EXTM3U\n"));
    assert!(m3u8.contains("../Pink Floyd/Wish You Were Here/01 - Shine On.mp3\n"));
    assert!(m3u8.contains(
        "../Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3\n"
    ));

    // Verify zero leftover .part temp files anywhere in target_root
    for entry in WalkDir::new(&target_root) {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy();
        assert!(
            !name.ends_with(".part"),
            "unexpected leftover temp file: {}",
            entry.path().display()
        );
    }

    // Verify JSONL log and Markdown execution report
    let log_events: Vec<ExecutionEvent> = std::fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(|l| ExecutionEvent::from_jsonl_line(l).unwrap())
        .collect();
    assert_eq!(log_events.len(), 4);
    assert!(
        log_events
            .iter()
            .all(|e| e.outcome != ExecutionOutcome::Failed)
    );

    let report_md = std::fs::read_to_string(&report_path).unwrap();
    assert!(report_md.contains("# Stage 3 Execution Report"));
    assert!(report_md.contains("- **Files Copied & Verified**: `3` (`2` audio, `1` album art)"));
    assert!(report_md.contains("- **Playlists Written**: `1`"));
    assert!(report_md.contains("- **Failed Operations**: `0`"));

    // Stage 3c: idempotent resume — re-running execute skips all 3 already-verified files
    let resume_log = artifacts.join("resume_log.jsonl");
    let resume_report = artifacts.join("resume_report.md");
    let resume_out = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--space-margin-mb",
            "0",
            "--log",
            resume_log.to_str().unwrap(),
            "--report",
            resume_report.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(resume_out.status.success());
    let resume_md = std::fs::read_to_string(&resume_report).unwrap();
    assert!(resume_md.contains("- **Files Copied & Verified**: `0` (`0` audio, `0` album art)"));
    assert!(resume_md.contains("- **Skipped (Already Verified)**: `3`"));
    assert!(resume_md.contains("- **Playlists Written**: `1`"));

    // Read-only sources remained completely unmodified
    assert_eq!(snapshot_tree(&takeout), takeout_before);
    assert_eq!(snapshot_tree(&existing), existing_before);
}

#[test]
fn stage3_execute_preflight_blocks_source_drift_dest_conflict_and_artifact_in_source() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    std::fs::create_dir_all(&uploads).unwrap();

    let song_src = uploads.join("01 - Track.mp3");
    write_tagged_audio(
        &song_src,
        make_valid_mp3_bytes(30),
        "Band",
        "Album",
        "Track",
        1,
    );

    let artifacts = tmp.path().join("artifacts");
    let target_root = tmp.path().join("Unified");
    let analysis_json = artifacts.join("analysis.json");
    let analysis_md = artifacts.join("analysis.md");
    let plan_json = artifacts.join("plan.json");
    let plan_md = artifacts.join("plan.md");

    assert!(
        bin()
            .args([
                "analyze",
                "--takeout",
                takeout.to_str().unwrap(),
                "--output",
                analysis_json.to_str().unwrap(),
                "--report",
                analysis_md.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        bin()
            .args([
                "plan",
                "--analysis",
                analysis_json.to_str().unwrap(),
                "--target-root",
                target_root.to_str().unwrap(),
                "--output",
                plan_json.to_str().unwrap(),
                "--report",
                plan_md.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .success()
    );

    // 1. Artifact (--log) inside protected source root -> exit code 2
    let bad_log = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--log",
            takeout.join("execution_log.jsonl").to_str().unwrap(),
            "--report",
            artifacts.join("exec.md").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_log.status.code(), Some(2));
    assert!(!target_root.exists());

    // 1b. Artifact (--log or --report) inside target_root -> exit code 2
    let log_in_target = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--log",
            target_root.join("execution_log.jsonl").to_str().unwrap(),
            "--report",
            artifacts.join("exec.md").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(log_in_target.status.code(), Some(2));
    let report_in_target = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--log",
            artifacts.join("exec.jsonl").to_str().unwrap(),
            "--report",
            target_root.join("execution_report.md").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(report_in_target.status.code(), Some(2));

    // 1c. Invalid JSON / unsupported schema_version in plan.json -> exit code 2
    let bad_schema_plan = artifacts.join("bad_schema_plan.json");
    std::fs::write(&bad_schema_plan, r#"{"schema_version": 99}"#).unwrap();
    let bad_schema_out = bin()
        .args(["execute", "--plan", bad_schema_plan.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(bad_schema_out.status.code(), Some(2));

    let corrupt_json_plan = artifacts.join("corrupt_plan.json");
    std::fs::write(&corrupt_json_plan, "{ not json").unwrap();
    let corrupt_out = bin()
        .args(["execute", "--plan", corrupt_json_plan.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(corrupt_out.status.code(), Some(2));

    // 2. Foreign file at destination path -> preflight fails with exit code 1, foreign untouched
    let dest = target_root.join("Band/Album/01 - Track.mp3");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, b"foreign-file-do-not-overwrite").unwrap();

    let conflict_out = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--space-margin-mb",
            "0",
            "--log",
            artifacts.join("conflict.jsonl").to_str().unwrap(),
            "--report",
            artifacts.join("conflict.md").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(conflict_out.status.code(), Some(1));
    assert_eq!(
        std::fs::read(&dest).unwrap(),
        b"foreign-file-do-not-overwrite"
    );

    // Remove foreign file and drift source file instead -> preflight fails with exit code 1
    std::fs::remove_file(&dest).unwrap();
    std::fs::write(&song_src, b"drifted-bytes-after-planning").unwrap();

    let drift_out = bin()
        .args([
            "execute",
            "--plan",
            plan_json.to_str().unwrap(),
            "--space-margin-mb",
            "0",
            "--log",
            artifacts.join("drift.jsonl").to_str().unwrap(),
            "--report",
            artifacts.join("drift.md").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(drift_out.status.code(), Some(1));
    assert!(!dest.exists());
}
