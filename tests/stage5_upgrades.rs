use std::path::Path;
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};

use music_organizer::domain::plan::MigrationPlan;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_music_organizer"))
}

/// Generates valid MPEG-1 Layer III frames with the given bitrate index byte (`b2`).
/// - `0x90` = 128 kbps, 44.1 kHz (417 bytes/frame)
/// - `0xE0` = 320 kbps, 44.1 kHz (1044 bytes/frame)
fn make_valid_mp3_bytes(bitrate_byte: u8, frame_len: usize, frames: usize) -> Vec<u8> {
    let mut frame = vec![0u8; frame_len];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = bitrate_byte;
    frame[3] = 0x00;
    let mut bytes = Vec::with_capacity(frames * frame.len());
    for _ in 0..frames {
        bytes.extend_from_slice(&frame);
    }
    bytes
}

fn write_tagged_mp3(
    path: &Path,
    title: &str,
    track: u32,
    bitrate_byte: u8,
    frame_len: usize,
    frames: usize,
) {
    std::fs::write(path, make_valid_mp3_bytes(bitrate_byte, frame_len, frames)).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackArtist, "Band".to_string());
    tag.insert_text(ItemKey::AlbumTitle, "Album".to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.insert_text(ItemKey::TrackNumber, track.to_string());
    tag.save_to_path(path, WriteOptions::default())
        .expect("write id3v2 tag");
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

fn write_tagged_wav(path: &Path, artist: &str, album: &str, title: &str, track: u32) {
    std::fs::write(path, make_valid_wav_bytes(4_410)).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.insert_text(ItemKey::TrackNumber, track.to_string());
    tag.save_to_path(path, WriteOptions::default())
        .expect("write wav id3v2 tag");
}

#[test]
fn quality_upgrades_same_and_cross_format_archive_superseded_files_safely() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("Unified");
    let incoming = tmp.path().join("Incoming");
    let archive = tmp.path().join("Archive");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(target.join("Band/Album")).unwrap();
    std::fs::create_dir_all(&incoming).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    // Track 1: same-format upgrade (128 kbps MP3 -> 320 kbps MP3)
    let old_t1 = target.join("Band/Album/01 - One.mp3");
    write_tagged_mp3(&old_t1, "One", 1, 0x90, 417, 10);
    let old_t1_bytes = std::fs::read(&old_t1).unwrap();

    let new_t1 = incoming.join("01 - One.mp3");
    write_tagged_mp3(&new_t1, "One", 1, 0xE0, 1044, 10);
    let new_t1_bytes = std::fs::read(&new_t1).unwrap();

    // Track 2: cross-format upgrade (lossy 128 kbps MP3 -> lossless WAV)
    let old_t2 = target.join("Band/Album/02 - Two.mp3");
    write_tagged_mp3(&old_t2, "Two", 2, 0x90, 417, 10);
    let old_t2_bytes = std::fs::read(&old_t2).unwrap();

    let new_t2 = incoming.join("02 - Two.wav");
    write_tagged_wav(&new_t2, "Band", "Album", "Two", 2);
    let new_t2_bytes = std::fs::read(&new_t2).unwrap();

    // Stage 1: analyze
    let analysis_json = work.join("analysis.json");
    let analysis_md = work.join("analysis_report.md");
    assert!(
        bin()
            .arg("analyze")
            .arg("--existing-library")
            .arg(&incoming)
            .arg("--target-library")
            .arg(&target)
            .arg("--output")
            .arg(&analysis_json)
            .arg("--report")
            .arg(&analysis_md)
            .output()
            .unwrap()
            .status
            .success()
    );

    // Stage 2 (without --allow-quality-upgrades): emits copy_operations, zero replace_operations
    let plan_no_upgrade = work.join("plan_default.json");
    assert!(
        bin()
            .arg("plan")
            .arg("--analysis")
            .arg(&analysis_json)
            .arg("--target-root")
            .arg(&target)
            .arg("--output")
            .arg(&plan_no_upgrade)
            .arg("--report")
            .arg(work.join("plan_default.md"))
            .output()
            .unwrap()
            .status
            .success()
    );
    let default_plan =
        MigrationPlan::from_json_str(&std::fs::read_to_string(&plan_no_upgrade).unwrap()).unwrap();
    assert_eq!(default_plan.replace_operations.len(), 0);
    assert_eq!(default_plan.copy_operations.len(), 2);

    // Stage 2 (with --allow-quality-upgrades): plans 2 explicit replacements
    let plan_json = work.join("plan.json");
    let plan_md = work.join("plan_report.md");
    assert!(
        bin()
            .arg("plan")
            .arg("--analysis")
            .arg(&analysis_json)
            .arg("--target-root")
            .arg(&target)
            .arg("--allow-quality-upgrades")
            .arg("--output")
            .arg(&plan_json)
            .arg("--report")
            .arg(&plan_md)
            .output()
            .unwrap()
            .status
            .success()
    );
    let upgrade_plan =
        MigrationPlan::from_json_str(&std::fs::read_to_string(&plan_json).unwrap()).unwrap();
    assert_eq!(upgrade_plan.summary.quality_upgrades_count, 2);
    assert_eq!(upgrade_plan.replace_operations.len(), 2);
    assert_eq!(upgrade_plan.copy_operations.len(), 0);

    let plan_report = std::fs::read_to_string(&plan_md).unwrap();
    assert!(plan_report.contains("Quality Upgrades (Archive-Backed Replacements)"));

    // Stage 3 without --archive-replaced: must fail pre-flight (exit code 1)
    let missing_archive = bin()
        .arg("execute")
        .arg("--plan")
        .arg(&plan_json)
        .arg("--log")
        .arg(work.join("log_fail.jsonl"))
        .arg("--report")
        .arg(work.join("report_fail.md"))
        .output()
        .unwrap();
    assert_eq!(missing_archive.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing_archive.stderr).contains("--archive-replaced"),
        "stderr={}",
        String::from_utf8_lossy(&missing_archive.stderr)
    );
    assert_eq!(std::fs::read(&old_t1).unwrap(), old_t1_bytes);

    // Stage 3 with --archive-replaced inside --target-root: must fail pre-flight (exit code 1)
    let overlapping_archive = bin()
        .arg("execute")
        .arg("--plan")
        .arg(&plan_json)
        .arg("--archive-replaced")
        .arg(target.join("_Archive"))
        .arg("--log")
        .arg(work.join("log_overlap.jsonl"))
        .arg("--report")
        .arg(work.join("report_overlap.md"))
        .output()
        .unwrap();
    assert_eq!(overlapping_archive.status.code(), Some(1));

    // Stage 3 dry-run: passes and writes nothing to target or archive
    let dry_run = bin()
        .arg("execute")
        .arg("--plan")
        .arg(&plan_json)
        .arg("--archive-replaced")
        .arg(&archive)
        .arg("--dry-run")
        .arg("--log")
        .arg(work.join("log_dry.jsonl"))
        .arg("--report")
        .arg(work.join("report_dry.md"))
        .output()
        .unwrap();
    assert!(
        dry_run.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&dry_run.stderr)
    );
    assert!(!archive.exists());
    assert_eq!(std::fs::read(&old_t1).unwrap(), old_t1_bytes);
    assert_eq!(std::fs::read(&old_t2).unwrap(), old_t2_bytes);

    // Stage 3 with --archive-replaced pointing to a regular file: must fail pre-flight (exit code 1)
    let file_archive = tmp.path().join("not_a_dir");
    std::fs::write(&file_archive, b"block").unwrap();
    let file_archive_out = bin()
        .arg("execute")
        .arg("--plan")
        .arg(&plan_json)
        .arg("--archive-replaced")
        .arg(&file_archive)
        .arg("--log")
        .arg(work.join("log_file_archive.jsonl"))
        .arg("--report")
        .arg(work.join("report_file_archive.md"))
        .output()
        .unwrap();
    assert_eq!(file_archive_out.status.code(), Some(1));

    // Pre-seed a distinct-hash file at Archive/Band/Album/01 - One.mp3 so we verify `(2)` suffixing
    std::fs::create_dir_all(archive.join("Band/Album")).unwrap();
    std::fs::write(archive.join("Band/Album/01 - One.mp3"), b"prior-archive").unwrap();

    // Stage 3 execute with --archive-replaced: upgrades both tracks and archives superseded originals
    let exec = bin()
        .arg("execute")
        .arg("--plan")
        .arg(&plan_json)
        .arg("--archive-replaced")
        .arg(&archive)
        .arg("--log")
        .arg(work.join("execution_log.jsonl"))
        .arg("--report")
        .arg(work.join("execution_report.md"))
        .output()
        .unwrap();
    assert!(
        exec.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&exec.stderr)
    );
    let stdout = String::from_utf8_lossy(&exec.stdout);
    assert!(stdout.contains("2 replaced"));

    // New higher-quality tracks are in target with exact bytes
    assert_eq!(std::fs::read(&old_t1).unwrap(), new_t1_bytes);
    assert!(!old_t2.exists(), "superseded MP3 should be moved away");
    assert_eq!(
        std::fs::read(target.join("Band/Album/02 - Two.wav")).unwrap(),
        new_t2_bytes
    );

    // Prior distinct archive file is preserved and superseded track 1 is saved as `01 - One (2).mp3`
    assert_eq!(
        std::fs::read(archive.join("Band/Album/01 - One.mp3")).unwrap(),
        b"prior-archive"
    );
    assert_eq!(
        std::fs::read(archive.join("Band/Album/01 - One (2).mp3")).unwrap(),
        old_t1_bytes
    );
    assert_eq!(
        std::fs::read(archive.join("Band/Album/02 - Two.mp3")).unwrap(),
        old_t2_bytes
    );

    let exec_report = std::fs::read_to_string(work.join("execution_report.md")).unwrap();
    assert!(exec_report.contains("Quality Upgrades Replaced (Old Archived)"));

    // Re-running execute on the same plan is idempotent: skips both already-applied upgrades
    let rerun = bin()
        .arg("execute")
        .arg("--plan")
        .arg(&plan_json)
        .arg("--archive-replaced")
        .arg(&archive)
        .arg("--log")
        .arg(work.join("execution_log_rerun.jsonl"))
        .arg("--report")
        .arg(work.join("execution_report_rerun.md"))
        .output()
        .unwrap();
    assert!(
        rerun.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rerun.stderr)
    );
    let rerun_stdout = String::from_utf8_lossy(&rerun.stdout);
    assert!(
        rerun_stdout.contains("0 replaced"),
        "expected 0 replaced on rerun, got: {rerun_stdout}"
    );
    assert!(
        rerun_stdout.contains("2 skipped (already verified)"),
        "expected 2 skipped on rerun, got: {rerun_stdout}"
    );
}
