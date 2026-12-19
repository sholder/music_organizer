use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};
use walkdir::WalkDir;

use music_organizer::domain::ids::ContentHash;
use music_organizer::domain::overrides::OverridesConfig;
use music_organizer::domain::plan::{
    CollisionReason, CopyKind, InferenceSource, MigrationPlan, PlaylistMatchKind,
};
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
fn stage2_plan_e2e_analyze_init_overrides_replan_and_read_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let existing = tmp.path().join("ExistingLibrary");
    let target_root = tmp.path().join("UnifiedLibrary");
    let artifacts = tmp.path().join("artifacts");

    // 1. Setup Takeout fixtures
    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    let playlists = takeout.join("YouTube and YouTube Music/playlists");
    std::fs::create_dir_all(&uploads).unwrap();
    std::fs::create_dir_all(&playlists).unwrap();

    // Lossy MP3 that will collide with ExistingLibrary lossless WAV
    write_tagged_audio(
        &uploads.join("Shine On.mp3"),
        make_valid_mp3_bytes(8),
        "Pink Floyd",
        "Wish You Were Here",
        "Shine On",
        1,
    );
    // Untagged MP3 correlated via music uploads metadata.csv
    std::fs::write(
        uploads.join("A Lot Of Nothing_ IX.mp3"),
        make_valid_mp3_bytes(10),
    )
    .unwrap();
    // Extensionless untagged MP3 -> should receive `.mp3` extension in plan
    std::fs::write(uploads.join("The Innsmouth Look"), make_valid_mp3_bytes(6)).unwrap();

    std::fs::write(
        uploads.join("music library songs.csv"),
        "\
Video ID,Song Title,Album Title,Artist Name 1
vid_shine,Shine On,Wish You Were Here,Pink Floyd
vid_stream,Streaming Only Track,Cloud Album,Cloud Band
",
    )
    .unwrap();
    std::fs::write(
        uploads.join("music uploads metadata.csv"),
        "\
Song Title,Album Title,Artist Name 1,Artist Name 2,Duration
A Lot Of Nothing: IX,In Keeping Secrets Of Silent Earth: 3,Coheed & Cambria,Coheed And Cambria,0.26s
",
    )
    .unwrap();
    std::fs::write(
        playlists.join("Mix.csv"),
        "\
Video ID,Playlist Video Creation Timestamp
vid_shine,2020-07-22T01:17:12+00:00
vid_stream,2020-07-22T01:17:12+00:00
vid_unknown,2020-07-22T01:17:12+00:00
",
    )
    .unwrap();

    // 2. Setup ExistingLibrary fixtures (lossless WAV + album art)
    let wywh_dir = existing.join("Wish You Were Here");
    std::fs::create_dir_all(&wywh_dir).unwrap();
    write_tagged_audio(
        &wywh_dir.join("01 - Shine On.wav"),
        make_valid_wav_bytes(4_410),
        "Pink Floyd",
        "Wish You Were Here",
        "Shine On",
        1,
    );
    std::fs::write(wywh_dir.join("cover.jpg"), b"album-art-bytes").unwrap();

    // Snapshot source roots before Stage 1 and Stage 2
    let before_takeout = snapshot_tree(&takeout);
    let before_existing = snapshot_tree(&existing);

    // Stage 1: analyze
    let analysis_json = artifacts.join("analysis.json");
    let analysis_md = artifacts.join("analysis_report.md");
    let analyze_out = bin()
        .arg("analyze")
        .arg("--takeout")
        .arg(&takeout)
        .arg("--existing-library")
        .arg(&existing)
        .arg("--output")
        .arg(&analysis_json)
        .arg("--report")
        .arg(&analysis_md)
        .output()
        .expect("run analyze");
    assert!(
        analyze_out.status.success(),
        "analyze failed: {}",
        String::from_utf8_lossy(&analyze_out.stderr)
    );

    // Stage 2 (pass 1): plan + --init-overrides
    let plan1_json = artifacts.join("plan1.json");
    let plan1_md = artifacts.join("plan1_report.md");
    let overrides_toml = artifacts.join("overrides.toml");
    let plan1_out = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&analysis_json)
        .arg("--target-root")
        .arg(&target_root)
        .arg("--init-overrides")
        .arg(&overrides_toml)
        .arg("--output")
        .arg(&plan1_json)
        .arg("--report")
        .arg(&plan1_md)
        .output()
        .expect("run plan pass 1");
    assert!(
        plan1_out.status.success(),
        "plan pass 1 failed: {}",
        String::from_utf8_lossy(&plan1_out.stderr)
    );

    // Target root must NOT be created by Stage 2
    assert!(!target_root.exists());

    let plan1 = MigrationPlan::from_json_str(&std::fs::read_to_string(&plan1_json).unwrap())
        .expect("parse plan1.json");

    // Cross-format collision: lossless WAV beats lossy MP3
    assert_eq!(plan1.collisions.len(), 1);
    assert_eq!(
        plan1.collisions[0].reason,
        CollisionReason::CrossFormatTrack
    );
    assert_eq!(
        plan1.collisions[0].target_rel_path.as_str(),
        "Pink Floyd/Wish You Were Here/01 - Shine On.wav"
    );

    // Album art mapped to Pink Floyd/Wish You Were Here/cover.jpg
    assert!(plan1.copy_operations.iter().any(|op| {
        op.kind == CopyKind::AlbumArt
            && op.target_rel_path.as_str() == "Pink Floyd/Wish You Were Here/cover.jpg"
    }));

    // Extensionless MP3 gets `.mp3` in `_Unsorted`
    assert!(
        plan1
            .copy_operations
            .iter()
            .any(|op| { op.target_rel_path.as_str() == "_Unsorted/The Innsmouth Look.mp3" })
    );

    // Untagged Coheed track inferred from companion CSV
    let coheed_missing = plan1
        .missing_tag_records
        .iter()
        .find(|m| m.source_path.ends_with("A Lot Of Nothing_ IX.mp3"))
        .expect("missing tag record for A Lot Of Nothing_ IX.mp3");
    assert!(coheed_missing.routed_to_unsorted);
    assert_eq!(
        coheed_missing
            .inferred_suggestions
            .artist
            .as_ref()
            .map(|f| (f.value.as_str(), f.source)),
        Some(("Coheed & Cambria", InferenceSource::CompanionCsv))
    );

    // Pass 1 playlist: vid_shine matches strictly against winning WAV, vid_stream unmatched, vid_unknown unresolved
    assert_eq!(plan1.playlists.len(), 1);
    assert_eq!(plan1.playlists[0].matched_entries.len(), 1);
    assert_eq!(
        plan1.playlists[0].matched_entries[0].match_kind,
        PlaylistMatchKind::Strict
    );
    assert_eq!(
        plan1.playlists[0].matched_entries[0]
            .target_rel_path
            .as_str(),
        "Pink Floyd/Wish You Were Here/01 - Shine On.wav"
    );
    assert_eq!(plan1.playlists[0].unmatched_entries.len(), 1);
    assert_eq!(plan1.playlists[0].unresolved_video_ids.len(), 1);
    assert_eq!(
        plan1.playlists[0].unresolved_video_ids[0].as_str(),
        "vid_unknown"
    );

    // FR-03: plan_report.md summarizes unresolved IDs as counts without dumping raw IDs,
    // while plan.json preserves them
    let plan1_report = std::fs::read_to_string(&plan1_md).expect("read plan1 report");
    assert!(
        plan1_report.contains("- **Distinct Unresolved Video IDs**: `1` across `1` playlist(s)")
    );
    assert!(!plan1_report.contains("vid_unknown"));

    // Starter overrides.toml parses cleanly, omits streaming-only unresolved IDs, and refuses overwrite
    let starter_raw = std::fs::read_to_string(&overrides_toml).expect("read starter overrides");
    assert!(OverridesConfig::from_toml_str(&starter_raw).is_ok());
    assert!(!starter_raw.contains("vid_unknown"));
    assert!(starter_raw.contains("1 distinct unresolved Video ID(s)"));

    let overwrite_attempt = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&analysis_json)
        .arg("--target-root")
        .arg(&target_root)
        .arg("--init-overrides")
        .arg(&overrides_toml)
        .arg("--output")
        .arg(artifacts.join("plan_fail.json"))
        .arg("--report")
        .arg(artifacts.join("plan_fail.md"))
        .output()
        .expect("run init-overrides overwrite test");
    assert_eq!(overwrite_attempt.status.code(), Some(2));
    assert!(!artifacts.join("plan_fail.json").exists());

    // Stage 2 (pass 2): edit overrides.toml and re-plan
    let col_id = &plan1.collisions[0].collision_id;
    let coheed_hash = coheed_missing.content_hash;
    let custom_overrides = format!(
        r#"
schema_version = 1

[[metadata_overrides]]
content_hash = "{coheed_hash}"
artist = "Coheed & Cambria"
album = "In Keeping Secrets Of Silent Earth: 3"
title = "A Lot Of Nothing: IX"
track_number = 1

[[collision_overrides]]
collision_id = "{col_id}"
resolution = "keep_both"

[[playlist_overrides]]
video_id = "vid_unknown"
target_rel_path = "Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/01 - A Lot Of Nothing_ IX.mp3"
"#
    );
    std::fs::write(&overrides_toml, custom_overrides).unwrap();

    let plan2_json = artifacts.join("plan2.json");
    let plan2_md = artifacts.join("plan2_report.md");
    let plan2_out = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&analysis_json)
        .arg("--target-root")
        .arg(&target_root)
        .arg("--overrides")
        .arg(&overrides_toml)
        .arg("--output")
        .arg(&plan2_json)
        .arg("--report")
        .arg(&plan2_md)
        .output()
        .expect("run plan pass 2");
    assert!(
        plan2_out.status.success(),
        "plan pass 2 failed: {}",
        String::from_utf8_lossy(&plan2_out.stderr)
    );

    let plan2 = MigrationPlan::from_json_str(&std::fs::read_to_string(&plan2_json).unwrap())
        .expect("parse plan2.json");

    let targets2: Vec<&str> = plan2
        .copy_operations
        .iter()
        .map(|op| op.target_rel_path.as_str())
        .collect();
    // Both WAV and MP3 retained due to keep_both
    assert!(targets2.contains(&"Pink Floyd/Wish You Were Here/01 - Shine On.wav"));
    assert!(targets2.contains(&"Pink Floyd/Wish You Were Here/01 - Shine On.mp3"));
    // Coheed track moved out of _Unsorted via metadata_overrides
    assert!(targets2.contains(
        &"Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/01 - A Lot Of Nothing_ IX.mp3"
    ));

    // Playlist in pass 2: vid_unknown is now matched via Override; vid_shine is
    // flagged as Ambiguous with both keep_both encodings (.wav and .mp3) as candidates
    assert_eq!(plan2.playlists.len(), 1);
    let mix = &plan2.playlists[0];
    assert_eq!(mix.matched_entries.len(), 1);
    assert_eq!(
        mix.matched_entries[0].match_kind,
        PlaylistMatchKind::Override
    );
    assert_eq!(mix.ambiguous_entries.len(), 1);
    assert_eq!(mix.ambiguous_entries[0].candidate_targets.len(), 2);
    assert_eq!(mix.unmatched_entries.len(), 1);
    assert!(mix.unresolved_video_ids.is_empty());

    // Report generated, target_root still untouched, and source roots strictly read-only
    let report2 = std::fs::read_to_string(&plan2_md).unwrap();
    assert!(report2.contains("# Stage 2 Migration Plan Report"));
    assert!(report2.contains("overridden (keep_both)"));
    assert!(!target_root.exists());
    assert_eq!(
        snapshot_tree(&takeout),
        before_takeout,
        "Takeout root was modified!"
    );
    assert_eq!(
        snapshot_tree(&existing),
        before_existing,
        "ExistingLibrary root was modified!"
    );

    // Determinism check: repeating plan pass 2 produces identical MigrationPlan (modulo created_at)
    let plan2_repeat_json = artifacts.join("plan2_repeat.json");
    let plan2_repeat_md = artifacts.join("plan2_repeat_report.md");
    let repeat_out = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&analysis_json)
        .arg("--target-root")
        .arg(&target_root)
        .arg("--overrides")
        .arg(&overrides_toml)
        .arg("--output")
        .arg(&plan2_repeat_json)
        .arg("--report")
        .arg(&plan2_repeat_md)
        .output()
        .expect("run plan determinism repeat");
    assert!(repeat_out.status.success());

    let mut plan2_repeat =
        MigrationPlan::from_json_str(&std::fs::read_to_string(&plan2_repeat_json).unwrap())
            .expect("parse plan2_repeat.json");
    plan2_repeat.created_at = plan2.created_at;
    assert_eq!(plan2, plan2_repeat);
}

#[test]
fn stage2_plan_rejects_target_inside_source_and_invalid_overrides() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    std::fs::create_dir_all(&takeout).unwrap();
    std::fs::write(takeout.join("song.wav"), make_valid_wav_bytes(4_410)).unwrap();

    let analysis_json = tmp.path().join("analysis.json");
    let analysis_md = tmp.path().join("analysis.md");
    assert!(
        bin()
            .arg("analyze")
            .arg("--takeout")
            .arg(&takeout)
            .arg("--output")
            .arg(&analysis_json)
            .arg("--report")
            .arg(&analysis_md)
            .output()
            .unwrap()
            .status
            .success()
    );

    // 1. Target root nested inside source root -> exit code 2
    let overlap = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&analysis_json)
        .arg("--target-root")
        .arg(takeout.join("unified"))
        .arg("--output")
        .arg(tmp.path().join("plan.json"))
        .arg("--report")
        .arg(tmp.path().join("plan.md"))
        .output()
        .unwrap();
    assert_eq!(overlap.status.code(), Some(2));

    // 2. Invalid overrides.toml (unknown key) -> exit code 2
    let bad_overrides = tmp.path().join("bad_overrides.toml");
    std::fs::write(&bad_overrides, "schema_version = 1\nunknown_key = true\n").unwrap();
    let bad_ovr_out = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&analysis_json)
        .arg("--target-root")
        .arg(tmp.path().join("Unified"))
        .arg("--overrides")
        .arg(&bad_overrides)
        .arg("--output")
        .arg(tmp.path().join("plan.json"))
        .arg("--report")
        .arg(tmp.path().join("plan.md"))
        .output()
        .unwrap();
    assert_eq!(bad_ovr_out.status.code(), Some(2));

    // 3. Target root mismatch against cataloged --target-library -> exit code 2
    let existing_target = tmp.path().join("ExistingTarget");
    std::fs::create_dir_all(&existing_target).unwrap();
    let inc_analysis = tmp.path().join("inc_analysis.json");
    let inc_md = tmp.path().join("inc_analysis.md");
    assert!(
        bin()
            .arg("analyze")
            .arg("--takeout")
            .arg(&takeout)
            .arg("--target-library")
            .arg(&existing_target)
            .arg("--output")
            .arg(&inc_analysis)
            .arg("--report")
            .arg(&inc_md)
            .output()
            .unwrap()
            .status
            .success()
    );
    let mismatch_out = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(&inc_analysis)
        .arg("--target-root")
        .arg(tmp.path().join("DifferentTarget"))
        .arg("--output")
        .arg(tmp.path().join("mismatch_plan.json"))
        .arg("--report")
        .arg(tmp.path().join("mismatch_plan.md"))
        .output()
        .unwrap();
    assert_eq!(mismatch_out.status.code(), Some(2));
}

#[test]
fn stage2_plan_use_takeout_csv_flag_places_tagless_uploads_and_matches_playlists() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    let playlists = takeout.join("YouTube and YouTube Music/playlists");
    std::fs::create_dir_all(&uploads).unwrap();
    std::fs::create_dir_all(&playlists).unwrap();

    // Tagless Takeout MP3 whose metadata lives in companion CSVs
    std::fs::write(
        uploads.join("A Lot Of Nothing_ IX.mp3"),
        make_valid_mp3_bytes(40),
    )
    .unwrap();
    std::fs::write(
        uploads.join("music uploads metadata.csv"),
        "Song Title,Album Title,Artist Name 1,Artist Name 2,Duration\n\
         A Lot Of Nothing: IX,In Keeping Secrets Of Silent Earth: 3,Coheed & Cambria,,1.04s\n",
    )
    .unwrap();
    std::fs::write(
        uploads.join("music library songs.csv"),
        "Video ID,Song Title,Album Title,Artist Name 1\n\
         vid_coheed9,A Lot Of Nothing: IX,In Keeping Secrets Of Silent Earth: 3,Coheed & Cambria\n",
    )
    .unwrap();
    std::fs::write(
        playlists.join("Prog.csv"),
        "Video ID,Playlist Video Creation Timestamp\n\
         vid_coheed9,2020-07-22T01:17:12+00:00\n",
    )
    .unwrap();

    let before = snapshot_tree(&takeout);
    let analysis_json = tmp.path().join("analysis.json");
    let analysis_md = tmp.path().join("analysis.md");
    assert!(
        bin()
            .arg("analyze")
            .arg("--takeout")
            .arg(&takeout)
            .arg("--output")
            .arg(&analysis_json)
            .arg("--report")
            .arg(&analysis_md)
            .output()
            .unwrap()
            .status
            .success()
    );

    // Without --use-takeout-csv: routed to _Unsorted and playlist entry unmatched
    let plan_off_json = tmp.path().join("plan_off.json");
    let plan_off_md = tmp.path().join("plan_off.md");
    let target_root = tmp.path().join("Unified");
    assert!(
        bin()
            .arg("plan")
            .arg("--analysis")
            .arg(&analysis_json)
            .arg("--target-root")
            .arg(&target_root)
            .arg("--output")
            .arg(&plan_off_json)
            .arg("--report")
            .arg(&plan_off_md)
            .output()
            .unwrap()
            .status
            .success()
    );
    let plan_off =
        MigrationPlan::from_json_str(&std::fs::read_to_string(&plan_off_json).unwrap()).unwrap();
    assert_eq!(plan_off.summary.unsorted_count, 1);
    assert_eq!(plan_off.summary.csv_assisted_count, 0);
    assert_eq!(plan_off.playlists[0].matched_entries.len(), 0);

    // With --use-takeout-csv: placed into <Artist>/<Album>/ and playlist matches Strict
    let plan_on_json = tmp.path().join("plan_on.json");
    let plan_on_md = tmp.path().join("plan_on.md");
    assert!(
        bin()
            .arg("plan")
            .arg("--analysis")
            .arg(&analysis_json)
            .arg("--target-root")
            .arg(&target_root)
            .arg("--use-takeout-csv")
            .arg("--output")
            .arg(&plan_on_json)
            .arg("--report")
            .arg(&plan_on_md)
            .output()
            .unwrap()
            .status
            .success()
    );
    let plan_on =
        MigrationPlan::from_json_str(&std::fs::read_to_string(&plan_on_json).unwrap()).unwrap();
    assert_eq!(plan_on.summary.unsorted_count, 0);
    assert_eq!(plan_on.summary.csv_assisted_count, 1);
    assert_eq!(
        plan_on.copy_operations[0].target_rel_path.as_str(),
        "Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3"
    );
    assert_eq!(plan_on.playlists[0].matched_entries.len(), 1);
    assert_eq!(
        plan_on.playlists[0].matched_entries[0].match_kind,
        PlaylistMatchKind::Strict
    );

    let report_on = std::fs::read_to_string(&plan_on_md).unwrap();
    assert!(report_on.contains("`1` placed via Takeout CSV"));
    assert!(report_on.contains("| placed (csv) |"));
    let u_pos = report_on
        .find("### Routed to Unsorted (Missing Artist or Album)")
        .expect("unsorted subsection");
    let p_pos = report_on
        .find("### Placed Tracks with Incomplete Embedded Tags")
        .expect("placed subsection");
    let pl_pos = report_on.find("## Playlists").expect("playlists heading");
    assert!(report_on[u_pos..p_pos].contains("None."));
    assert!(report_on[p_pos..pl_pos].contains("A Lot Of Nothing_ IX.mp3"));

    // Source tree remained completely untouched and target root was never created
    assert_eq!(snapshot_tree(&takeout), before);
    assert!(!target_root.exists());
}

#[test]
fn stage2_plan_disambiguates_duplicate_titles_and_takeout_suffixes_by_duration() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let takeout = tmp.path().join("Takeout");
    let uploads = takeout.join("YouTube and YouTube Music/music (library and uploads)");
    std::fs::create_dir_all(&uploads).unwrap();

    // 40 frames ≈ 1.04s -> Alpha / Studio Tape
    std::fs::write(uploads.join("Track 01.mp3"), make_valid_mp3_bytes(40)).unwrap();
    // 80 frames ≈ 2.09s with Google Takeout duplicate `(1)` suffix -> Beta / Live Tape
    std::fs::write(uploads.join("Track 01 (1).mp3"), make_valid_mp3_bytes(80)).unwrap();
    // 200 frames ≈ 5.22s with duplicate `(2)` suffix -> no CSV row within 1s, stays _Unsorted
    std::fs::write(uploads.join("Track 01 (2).mp3"), make_valid_mp3_bytes(200)).unwrap();

    std::fs::write(
        uploads.join("music uploads metadata.csv"),
        "Song Title,Album Title,Artist Name 1,Duration\n\
         Track 01,Studio Tape,Alpha,1.04s\n\
         Track 01,Live Tape,Beta,2.09s\n",
    )
    .unwrap();

    let analysis_json = tmp.path().join("analysis.json");
    let analysis_md = tmp.path().join("analysis.md");
    assert!(
        bin()
            .arg("analyze")
            .arg("--takeout")
            .arg(&takeout)
            .arg("--output")
            .arg(&analysis_json)
            .arg("--report")
            .arg(&analysis_md)
            .output()
            .unwrap()
            .status
            .success()
    );

    let plan_json = tmp.path().join("plan.json");
    let plan_md = tmp.path().join("plan.md");
    let target_root = tmp.path().join("Unified");
    assert!(
        bin()
            .arg("plan")
            .arg("--analysis")
            .arg(&analysis_json)
            .arg("--target-root")
            .arg(&target_root)
            .arg("--use-takeout-csv")
            .arg("--output")
            .arg(&plan_json)
            .arg("--report")
            .arg(&plan_md)
            .output()
            .unwrap()
            .status
            .success()
    );

    let plan = MigrationPlan::from_json_str(&std::fs::read_to_string(&plan_json).unwrap()).unwrap();
    assert_eq!(plan.summary.csv_assisted_count, 2);
    assert_eq!(plan.summary.unsorted_count, 1);

    let targets: Vec<&str> = plan
        .copy_operations
        .iter()
        .map(|op| op.target_rel_path.as_str())
        .collect();
    assert!(
        targets.contains(&"Alpha/Studio Tape/Track 01.mp3"),
        "expected Alpha placement, got {targets:?}"
    );
    assert!(
        targets.contains(&"Beta/Live Tape/Track 01.mp3"),
        "expected Beta placement, got {targets:?}"
    );
    assert!(
        targets.contains(&"_Unsorted/Track 01 (2).mp3"),
        "expected out-of-tolerance track in _Unsorted, got {targets:?}"
    );
}
