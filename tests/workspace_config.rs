use std::path::Path;
use std::process::Command;

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};

use music_organizer::domain::config::WorkspaceConfig;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_music_organizer"))
}

fn write_tagged_mp3(path: &Path, artist: &str, album: &str, title: &str, track: u32) {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    let mut bytes = Vec::with_capacity(10 * frame.len());
    for _ in 0..10 {
        bytes.extend_from_slice(&frame);
    }
    std::fs::write(path, bytes).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.insert_text(ItemKey::TrackNumber, track.to_string());
    tag.save_to_path(path, WriteOptions::default())
        .expect("write id3v2 tag");
}

#[test]
fn config_file_provides_defaults_and_cli_flags_override() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = tmp.path().join("Purchase");
    let cfg_target = tmp.path().join("CfgTarget");
    let cli_target = tmp.path().join("CliTarget");
    let cfg_work = tmp.path().join("CfgWork");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&cfg_target).unwrap();
    std::fs::create_dir_all(&cli_target).unwrap();
    std::fs::create_dir_all(&cfg_work).unwrap();

    write_tagged_mp3(&source.join("01 - Song.mp3"), "Band", "Album", "Song", 1);

    let config_path = tmp.path().join("config.toml");
    let config_toml = WorkspaceConfig {
        schema_version: 1,
        target_root: Some(cfg_target.clone()),
        work_dir: Some(cfg_work.clone()),
        space_margin_mb: Some(0),
    }
    .to_toml_pretty()
    .expect("serialize config");
    std::fs::write(&config_path, config_toml).unwrap();

    // 1. import uses target_root, work_dir, and space_margin_mb from --config
    let run1 = bin()
        .arg("--config")
        .arg(&config_path)
        .arg("import")
        .arg("--source")
        .arg(&source)
        .arg("--apply")
        .output()
        .expect("run import with config");
    assert!(
        run1.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&run1.stderr)
    );
    assert!(cfg_target.join("Band/Album/01 - Song.mp3").is_file());
    assert!(cfg_work.join("target_cache.json").is_file());

    // 2. Explicit --target-root overrides config target_root
    let run2 = bin()
        .arg("import")
        .arg("--config")
        .arg(&config_path)
        .arg("--source")
        .arg(&source)
        .arg("--target-root")
        .arg(&cli_target)
        .arg("--apply")
        .output()
        .expect("run import with CLI override");
    assert!(
        run2.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&run2.stderr)
    );
    assert!(cli_target.join("Band/Album/01 - Song.mp3").is_file());
}

#[test]
fn config_file_errors_exit_with_code_2() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Missing config file
    let missing = bin()
        .arg("--config")
        .arg(tmp.path().join("missing.toml"))
        .arg("import")
        .arg("--source")
        .arg(tmp.path())
        .output()
        .expect("run with missing config");
    assert_eq!(missing.status.code(), Some(2));

    // 2. Unknown field in config file
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(&bad_cfg, "schema_version = 1\nunknown_key = true\n").unwrap();
    let unknown = bin()
        .arg("--config")
        .arg(&bad_cfg)
        .arg("import")
        .arg("--source")
        .arg(tmp.path())
        .output()
        .expect("run with unknown config field");
    assert_eq!(unknown.status.code(), Some(2));

    // 3. Missing required target_root when neither CLI nor config supplies it
    let missing_target = bin()
        .arg("plan")
        .arg("--analysis")
        .arg(tmp.path().join("analysis.json"))
        .output()
        .expect("run plan without target-root");
    assert_eq!(missing_target.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&missing_target.stderr).contains("--target-root"),
        "stderr={}",
        String::from_utf8_lossy(&missing_target.stderr)
    );
}
