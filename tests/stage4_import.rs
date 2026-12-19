use std::path::{Path, PathBuf};
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};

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

fn write_tagged_mp3(
    path: &Path,
    artist: &str,
    album: &str,
    title: &str,
    track: u32,
    frames: usize,
) {
    std::fs::write(path, make_valid_mp3_bytes(frames)).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.insert_text(ItemKey::TrackNumber, track.to_string());
    tag.save_to_path(path, WriteOptions::default())
        .expect("write id3v2 tag");
}

fn list_run_dirs(work_dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(work_dir)
        .expect("read work_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

#[test]
fn import_defaults_to_dry_run_then_applies_and_reuses_target_cache() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = tmp.path().join("Purchase");
    let target = tmp.path().join("Unified");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();

    write_tagged_mp3(
        &source.join("01 - Arrival.mp3"),
        "Test Artist",
        "Test Album",
        "Arrival",
        1,
        12,
    );

    // 1. Default (no --apply): dry-run preview leaves target untouched and writes artifacts
    let dry = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(&work)
        .output()
        .expect("run import dry-run");
    assert!(
        dry.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_stdout.contains("Import dry-run preview completed"));
    assert!(dry_stdout.contains("--apply"));
    assert!(
        !target
            .join("Test Artist/Test Album/01 - Arrival.mp3")
            .exists()
    );
    assert!(work.join("target_cache.json").is_file());

    let dirs_after_dry = list_run_dirs(&work);
    assert_eq!(dirs_after_dry.len(), 1);
    let run1 = &dirs_after_dry[0];
    assert!(run1.join("analysis.json").is_file());
    assert!(run1.join("analysis_report.md").is_file());
    assert!(run1.join("plan.json").is_file());
    assert!(run1.join("plan_report.md").is_file());
    assert!(!run1.join("execution_report.md").exists());
    assert!(!run1.join("overrides.toml").exists());

    // 2. With --apply: copies and verifies file into target library
    let apply1 = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(&work)
        .arg("--apply")
        .output()
        .expect("run import --apply (1)");
    assert!(
        apply1.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&apply1.stderr)
    );
    let apply1_stdout = String::from_utf8_lossy(&apply1.stdout);
    assert!(apply1_stdout.contains("Import applied"));
    assert!(
        target
            .join("Test Artist/Test Album/01 - Arrival.mp3")
            .is_file()
    );

    let dirs_after_apply1 = list_run_dirs(&work);
    assert_eq!(dirs_after_apply1.len(), 2);
    assert!(
        dirs_after_apply1
            .iter()
            .any(|d| d.join("execution_report.md").is_file())
    );

    // 3. Second --apply wave sees the newly imported file (not yet in cache), hashes it,
    //    and records it in work/target_cache.json; copies nothing new.
    let apply2 = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(&work)
        .arg("--apply")
        .output()
        .expect("run import --apply (2)");
    assert!(apply2.status.success());
    let apply2_stdout = String::from_utf8_lossy(&apply2.stdout);
    assert!(
        apply2_stdout.contains("0 audio reused, 1 hashed/probed"),
        "expected apply2 to hash newly copied track, got: {apply2_stdout}"
    );
    assert!(apply2_stdout.contains("0 copied"));

    // 4. Third --apply wave reuses the cached track from work/target_cache.json
    let apply3 = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(&work)
        .arg("--apply")
        .output()
        .expect("run import --apply (3)");
    assert!(apply3.status.success());
    let apply3_stdout = String::from_utf8_lossy(&apply3.stdout);
    assert!(
        apply3_stdout.contains("1 audio reused, 0 hashed/probed"),
        "expected cache hit on third import wave, got: {apply3_stdout}"
    );
    assert!(apply3_stdout.contains("0 copied"));
}

#[test]
fn import_stops_cleanly_for_review_on_unsorted_tracks_even_with_apply() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = tmp.path().join("Untagged");
    let target = tmp.path().join("Unified");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();

    // Tagless MP3 -> routes to _Unsorted/
    std::fs::write(source.join("mystery.mp3"), make_valid_mp3_bytes(10)).unwrap();

    let out = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(&work)
        .arg("--apply")
        .output()
        .expect("run import with unsorted track");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Import stopped for review"));
    assert!(stdout.contains("1 unsorted track(s)"));
    assert!(!target.join("_Unsorted").exists());

    let dirs = list_run_dirs(&work);
    assert_eq!(dirs.len(), 1);
    assert!(dirs[0].join("overrides.toml").is_file());
    assert!(dirs[0].join("plan_report.md").is_file());
    assert!(!dirs[0].join("execution_report.md").exists());
}

#[test]
fn import_stops_cleanly_for_review_on_collisions_even_with_apply() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = tmp.path().join("New");
    let target = tmp.path().join("Unified");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(target.join("Band/Album")).unwrap();

    // Same destination path, different frame counts (distinct hashes) -> SamePath collision
    let existing_track = target.join("Band/Album/01 - Track.mp3");
    write_tagged_mp3(&existing_track, "Band", "Album", "Track", 1, 10);
    let original_bytes = std::fs::read(&existing_track).unwrap();
    write_tagged_mp3(
        &source.join("01 - Track.mp3"),
        "Band",
        "Album",
        "Track",
        1,
        14,
    );

    let out = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(&work)
        .arg("--apply")
        .output()
        .expect("run import with collision");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Import stopped for review"));
    assert!(stdout.contains("1 collision(s)"));
    assert_eq!(std::fs::read(&existing_track).unwrap(), original_bytes);

    let dirs = list_run_dirs(&work);
    assert_eq!(dirs.len(), 1);
    assert!(dirs[0].join("overrides.toml").is_file());
    assert!(!dirs[0].join("execution_report.md").exists());
}

#[test]
fn import_rejects_work_dir_inside_source_or_target() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = tmp.path().join("Purchase");
    let target = tmp.path().join("Unified");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();

    let inside_source = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(source.join("work"))
        .output()
        .expect("run import with work-dir inside source");
    assert_eq!(inside_source.status.code(), Some(2));

    let inside_target = bin()
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&target)
        .arg("--work-dir")
        .arg(target.join("work"))
        .output()
        .expect("run import with work-dir inside target");
    assert_eq!(inside_target.status.code(), Some(2));
}
