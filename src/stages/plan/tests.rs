use std::collections::BTreeSet;
use std::path::PathBuf;

use super::{PlanError, PlanOptions, build_migration_plan, render_starter_overrides};
use crate::domain::analysis::AnalysisCatalog;
use crate::domain::audio::{
    AudioFormat, AudioProperties, AudioTags, CoreTagField, DiscNumber, TrackNumber,
};
use crate::domain::ids::{CollisionId, ContentHash, RelativePath, SourceRootId, VideoId};
use crate::domain::overrides::{
    CollisionOverride, CollisionResolution, ExclusionsConfig, MetadataOverride, OverridesConfig,
};
use crate::domain::plan::{
    CollisionReason, CopyKind, InferredSuggestions, MigrationPlan, MissingTagRecord,
};
use crate::domain::playlist::{PlaylistEntry, PlaylistRecord, TakeoutMetadataEntry};
use crate::domain::source::{AlbumArtRecord, AudioFileRecord, SourceRole, SourceRoot};
use crate::domain::time::{Timestamp, TrackDuration};
use crate::sanitize::CaseFoldedPath;

fn hash_of(seed: &str) -> ContentHash {
    ContentHash::from_blake3(blake3::hash(seed.as_bytes()))
}

fn base_catalog() -> AnalysisCatalog {
    let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
    let mut catalog = AnalysisCatalog::new(ts);
    catalog.roots = vec![
        SourceRoot {
            id: SourceRootId::new("takeout-1").unwrap(),
            role: SourceRole::TakeoutExport,
            root_path: PathBuf::from("/src/takeout1"),
        },
        SourceRoot {
            id: SourceRootId::new("existing-1").unwrap(),
            role: SourceRole::ExistingLibrary,
            root_path: PathBuf::from("/src/existing1"),
        },
        SourceRoot {
            id: SourceRootId::new("target").unwrap(),
            role: SourceRole::ExistingUnifiedTarget,
            root_path: PathBuf::from("/dst/unified"),
        },
    ];
    catalog
}

fn make_audio(
    root: &str,
    rel: &str,
    seed: &str,
    format: AudioFormat,
    bitrate_kbps: Option<u32>,
    tags: AudioTags,
) -> AudioFileRecord {
    let rel_path = RelativePath::new(rel).unwrap();
    let parent_folder_name = rel_path
        .parent()
        .and_then(|p| p.file_name().map(str::to_string));
    let original_filename = rel_path.file_name().unwrap().to_string();
    AudioFileRecord {
        root_id: SourceRootId::new(root).unwrap(),
        rel_path,
        size_bytes: 4096,
        content_hash: hash_of(seed),
        properties: AudioProperties {
            format,
            bitrate_kbps,
            sample_rate_hz: Some(44_100),
            bit_depth: if format == AudioFormat::Flac || format == AudioFormat::Wav {
                Some(16)
            } else {
                None
            },
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        tags,
        parent_folder_name,
        original_filename,
    }
}

fn default_test_options() -> PlanOptions {
    PlanOptions {
        target_root: PathBuf::from("/dst/unified"),
        unsorted_dir: "_Unsorted".to_string(),
        use_takeout_csv: false,
        allow_quality_upgrades: false,
        created_at: Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap(),
    }
}

#[test]
fn build_migration_plan_deduplicates_exact_hashes_and_skips_already_in_target() {
    let mut catalog = base_catalog();
    let tags = AudioTags {
        artist: Some("Pink Floyd".into()),
        album: Some("Animals".into()),
        title: Some("Dogs".into()),
        track_number: Some(TrackNumber::new(2).unwrap()),
        ..AudioTags::default()
    };

    catalog.audio_files.push(make_audio(
        "takeout-1",
        "uploads/dogs.mp3",
        "dogs-bytes",
        AudioFormat::Mp3,
        Some(320),
        tags.clone(),
    ));
    catalog.audio_files.push(make_audio(
        "existing-1",
        "Animals/02 - Dogs.mp3",
        "dogs-bytes",
        AudioFormat::Mp3,
        Some(320),
        tags,
    ));

    let pigs_tags = AudioTags {
        artist: Some("Pink Floyd".into()),
        album: Some("Animals".into()),
        title: Some("Pigs".into()),
        track_number: Some(TrackNumber::new(3).unwrap()),
        ..AudioTags::default()
    };
    catalog.audio_files.push(make_audio(
        "takeout-1",
        "uploads/pigs.mp3",
        "pigs-bytes",
        AudioFormat::Mp3,
        Some(320),
        pigs_tags.clone(),
    ));
    catalog.audio_files.push(make_audio(
        "target",
        "Pink Floyd/Animals/03 - Pigs.mp3",
        "pigs-bytes",
        AudioFormat::Mp3,
        Some(320),
        pigs_tags,
    ));

    let plan = build_migration_plan(
        &catalog,
        &OverridesConfig::default(),
        default_test_options(),
    )
    .expect("build plan");

    assert_eq!(plan.copy_operations.len(), 1);
    assert_eq!(
        plan.copy_operations[0].source_path,
        PathBuf::from("/src/existing1/Animals/02 - Dogs.mp3")
    );
    assert_eq!(
        plan.copy_operations[0].target_rel_path.as_str(),
        "Pink Floyd/Animals/02 - Dogs.mp3"
    );
    assert_eq!(plan.skipped_exact_duplicates.len(), 1);
    assert_eq!(plan.skipped_exact_duplicates[0].skipped_sources.len(), 1);
    assert_eq!(plan.already_in_target.len(), 1);
    assert_eq!(
        plan.already_in_target[0].target_rel_path.as_str(),
        "Pink Floyd/Animals/03 - Pigs.mp3"
    );
}

#[test]
fn build_migration_plan_ranks_cross_format_collisions_and_honors_overrides() {
    let mut catalog = base_catalog();
    let tags = AudioTags {
        artist: Some("Pink Floyd".into()),
        album: Some("Wish You Were Here".into()),
        title: Some("Shine On".into()),
        track_number: Some(TrackNumber::new(1).unwrap()),
        ..AudioTags::default()
    };
    let mp3 = make_audio(
        "existing-1",
        "WYWH/01.mp3",
        "mp3-bytes",
        AudioFormat::Mp3,
        Some(320),
        tags.clone(),
    );
    let flac = make_audio(
        "takeout-1",
        "uploads/01.flac",
        "flac-bytes",
        AudioFormat::Flac,
        Some(950),
        tags,
    );
    let mp3_hash = mp3.content_hash;
    let flac_hash = flac.content_hash;
    catalog.audio_files.push(mp3);
    catalog.audio_files.push(flac);

    let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();

    let plan_default = build_migration_plan(
        &catalog,
        &OverridesConfig::default(),
        PlanOptions {
            created_at: ts,
            ..default_test_options()
        },
    )
    .expect("default plan");
    assert_eq!(plan_default.collisions.len(), 1);
    assert_eq!(
        plan_default.collisions[0].reason,
        CollisionReason::CrossFormatTrack
    );
    assert_eq!(plan_default.collisions[0].winner.content_hash, flac_hash);
    assert_eq!(plan_default.copy_operations.len(), 1);
    assert_eq!(plan_default.copy_operations[0].source_hash, flac_hash);

    let col_id = plan_default.collisions[0].collision_id.clone();

    let mut ovr_select = OverridesConfig::default();
    ovr_select.collision_overrides.push(CollisionOverride {
        collision_id: col_id.clone(),
        resolution: CollisionResolution::SelectWinner,
        winner_hash: Some(mp3_hash),
    });
    let plan_select = build_migration_plan(
        &catalog,
        &ovr_select,
        PlanOptions {
            created_at: ts,
            ..default_test_options()
        },
    )
    .expect("select_winner plan");
    assert!(plan_select.collisions[0].overridden);
    assert_eq!(plan_select.collisions[0].winner.content_hash, mp3_hash);
    assert_eq!(plan_select.copy_operations.len(), 1);
    assert_eq!(plan_select.copy_operations[0].source_hash, mp3_hash);

    let mut ovr_keep = OverridesConfig::default();
    ovr_keep.collision_overrides.push(CollisionOverride {
        collision_id: col_id,
        resolution: CollisionResolution::KeepBoth,
        winner_hash: None,
    });
    let plan_keep = build_migration_plan(
        &catalog,
        &ovr_keep,
        PlanOptions {
            created_at: ts,
            ..default_test_options()
        },
    )
    .expect("keep_both plan");
    assert!(plan_keep.collisions[0].keep_both);
    assert_eq!(plan_keep.copy_operations.len(), 2);
}

#[test]
fn build_migration_plan_formats_multidisc_unsorted_overrides_art_and_advisories() {
    let mut catalog = base_catalog();

    catalog.audio_files.push(make_audio(
        "existing-1",
        "The Wall/d1t1.mp3",
        "wall-1-1",
        AudioFormat::Mp3,
        Some(320),
        AudioTags {
            album_artist: Some("Pink Floyd".into()),
            artist: Some("Pink Floyd".into()),
            album: Some("The Wall".into()),
            title: Some("In the Flesh?".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            disc_number: Some(DiscNumber::new(1).unwrap()),
            total_discs: Some(2),
            is_compilation: false,
        },
    ));
    catalog.audio_files.push(make_audio(
        "existing-1",
        "The Wall/d2t1.mp3",
        "wall-2-1",
        AudioFormat::Mp3,
        Some(320),
        AudioTags {
            album_artist: Some("Pink Floyd".into()),
            artist: Some("Pink Floyd".into()),
            album: Some("The Wall".into()),
            title: Some("Hey You".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            disc_number: Some(DiscNumber::new(2).unwrap()),
            total_discs: Some(2),
            is_compilation: false,
        },
    ));
    catalog.album_art.push(AlbumArtRecord {
        root_id: SourceRootId::new("existing-1").unwrap(),
        rel_path: RelativePath::new("The Wall/cover.jpg").unwrap(),
        album_folder_rel: Some(RelativePath::new("The Wall").unwrap()),
        size_bytes: 500,
        content_hash: hash_of("wall-cover"),
        extension: "jpg".into(),
    });
    // Stray image inside flat Takeout uploads folder must NOT be copied into albums
    catalog.album_art.push(AlbumArtRecord {
        root_id: SourceRootId::new("takeout-1").unwrap(),
        rel_path: RelativePath::new("uploads/stray.png").unwrap(),
        album_folder_rel: Some(RelativePath::new("uploads").unwrap()),
        size_bytes: 200,
        content_hash: hash_of("takeout-stray"),
        extension: "png".into(),
    });

    catalog.audio_files.push(make_audio(
        "existing-1",
        "Soundtrack/01.mp3",
        "ost-1",
        AudioFormat::Mp3,
        Some(256),
        AudioTags {
            artist: Some("Artist One".into()),
            album: Some("Movie OST".into()),
            title: Some("Opening".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            ..AudioTags::default()
        },
    ));
    catalog.audio_files.push(make_audio(
        "existing-1",
        "Soundtrack/02.mp3",
        "ost-2",
        AudioFormat::Mp3,
        Some(256),
        AudioTags {
            artist: Some("Artist Two".into()),
            album: Some("Movie OST".into()),
            title: Some("Credits".into()),
            track_number: Some(TrackNumber::new(2).unwrap()),
            ..AudioTags::default()
        },
    ));

    let untagged = make_audio(
        "takeout-1",
        "uploads/8th Notes.mp3",
        "untagged-1",
        AudioFormat::Mp3,
        Some(192),
        AudioTags::default(),
    );
    let overridden = make_audio(
        "takeout-1",
        "uploads/A Lot Of Nothing_ IX.mp3",
        "overridden-1",
        AudioFormat::Mp3,
        Some(192),
        AudioTags::default(),
    );
    let overridden_hash = overridden.content_hash;
    let excluded = make_audio(
        "takeout-1",
        "uploads/skip_me.mp3",
        "excluded-1",
        AudioFormat::Mp3,
        Some(192),
        AudioTags::default(),
    );
    let excluded_hash = excluded.content_hash;
    catalog.audio_files.push(untagged);
    catalog.audio_files.push(overridden);
    catalog.audio_files.push(excluded);

    catalog.takeout_metadata.push(TakeoutMetadataEntry {
        source_csv_rel: RelativePath::new("music uploads metadata.csv").unwrap(),
        video_id: None,
        title: Some("8th Notes".into()),
        album: Some("Harmonica 1 FastTrack".into()),
        artists: vec!["Blake Neely".into()],
        duration: Some(TrackDuration::from_millis(180_000)),
    });

    catalog.playlists.push(PlaylistRecord {
        root_id: SourceRootId::new("takeout-1").unwrap(),
        rel_path: RelativePath::new("playlists/Mix.csv").unwrap(),
        playlist_name: "Mix".into(),
        entries: vec![PlaylistEntry {
            video_id: VideoId::new("unknownVid").unwrap(),
            added_at: None,
        }],
    });

    let overrides = OverridesConfig {
        metadata_overrides: vec![MetadataOverride {
            content_hash: overridden_hash,
            album_artist: None,
            artist: Some("Coheed & Cambria".into()),
            album: Some("In Keeping Secrets: 3".into()),
            title: Some("A Lot Of Nothing: IX".into()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            disc_number: None,
            is_compilation: None,
        }],
        exclusions: ExclusionsConfig {
            content_hashes: vec![excluded_hash],
            playlist_names: Vec::new(),
        },
        ..OverridesConfig::default()
    };

    let plan =
        build_migration_plan(&catalog, &overrides, default_test_options()).expect("build plan");

    let targets: Vec<&str> = plan
        .copy_operations
        .iter()
        .map(|op| op.target_rel_path.as_str())
        .collect();

    assert!(targets.contains(&"Pink Floyd/The Wall/1-01 - In the Flesh_.mp3"));
    assert!(targets.contains(&"Pink Floyd/The Wall/2-01 - Hey You.mp3"));
    assert!(targets.contains(&"Pink Floyd/The Wall/cover.jpg"));
    assert!(!targets.iter().any(|t| t.contains("stray.png")));
    assert!(
        targets.contains(&"Coheed & Cambria/In Keeping Secrets_ 3/01 - A Lot Of Nothing_ IX.mp3")
    );
    assert!(targets.contains(&"_Unsorted/8th Notes.mp3"));
    assert!(!targets.iter().any(|t| t.contains("skip_me")));

    let cover_op = plan
        .copy_operations
        .iter()
        .find(|op| op.target_rel_path.as_str() == "Pink Floyd/The Wall/cover.jpg")
        .expect("cover art op");
    assert_eq!(cover_op.kind, CopyKind::AlbumArt);

    assert_eq!(plan.split_compilation_advisories.len(), 1);
    assert_eq!(
        plan.split_compilation_advisories[0].source_album_folder,
        "Soundtrack"
    );

    assert_eq!(plan.missing_tag_records.len(), 2);
    let starter_toml = render_starter_overrides(&plan);
    assert!(
        OverridesConfig::from_toml_str(&starter_toml).is_ok(),
        "generated starter overrides.toml must parse cleanly:\n{starter_toml}"
    );
    assert!(starter_toml.contains("Blake Neely"));
    assert_eq!(plan.playlists[0].unresolved_video_ids.len(), 1);
    assert_eq!(
        plan.playlists[0].unresolved_video_ids[0].as_str(),
        "unknownVid"
    );
    assert!(!starter_toml.contains("unknownVid"));
    assert!(starter_toml.contains("1 distinct unresolved Video ID(s)"));
}

#[test]
fn keep_both_avoids_overlong_loop_existing_target_overwrite_and_single_item_collision() {
    let mut catalog = base_catalog();
    let long_title = "S".repeat(220);
    let tags_a = AudioTags {
        artist: Some("Band".into()),
        album: Some("Album".into()),
        title: Some("Song".into()),
        track_number: Some(TrackNumber::new(1).unwrap()),
        ..AudioTags::default()
    };
    let tags_song2 = AudioTags {
        artist: Some("Band".into()),
        album: Some("Album".into()),
        title: Some("Song (2)".into()),
        track_number: Some(TrackNumber::new(1).unwrap()),
        ..AudioTags::default()
    };
    let tags_long = AudioTags {
        artist: Some("Band".into()),
        album: Some("Album".into()),
        title: Some(long_title),
        track_number: Some(TrackNumber::new(2).unwrap()),
        ..AudioTags::default()
    };

    // 1. Existing target file (128 kbps) colliding with higher-bitrate new file (320 kbps)
    //    + a separate track literally titled "Song (2)" -> keep_both must skip (2) and pick (3)!
    let target_song = make_audio(
        "target",
        "Band/Album/01 - Song.mp3",
        "song-target-128",
        AudioFormat::Mp3,
        Some(128),
        tags_a.clone(),
    );
    let new_song = make_audio(
        "takeout-1",
        "uploads/song.mp3",
        "song-new-320",
        AudioFormat::Mp3,
        Some(320),
        tags_a,
    );
    let literal_song_2 = make_audio(
        "takeout-1",
        "uploads/song2.mp3",
        "song-literal-2",
        AudioFormat::Mp3,
        Some(320),
        tags_song2,
    );
    // 2. Two colliding 220-byte titles under keep_both must terminate with distinct paths
    let long_1 = make_audio(
        "takeout-1",
        "uploads/long1.mp3",
        "long-1",
        AudioFormat::Mp3,
        Some(320),
        tags_long.clone(),
    );
    let long_2 = make_audio(
        "existing-1",
        "Album/long2.mp3",
        "long-2",
        AudioFormat::Mp3,
        Some(192),
        tags_long,
    );

    let col_song_id =
        CollisionId::from_hashes(&[target_song.content_hash, new_song.content_hash]).unwrap();
    let col_long_id =
        CollisionId::from_hashes(&[long_1.content_hash, long_2.content_hash]).unwrap();

    catalog.audio_files = vec![target_song, new_song, literal_song_2, long_1, long_2];

    let overrides = OverridesConfig {
        collision_overrides: vec![
            CollisionOverride {
                collision_id: col_song_id,
                resolution: CollisionResolution::KeepBoth,
                winner_hash: None,
            },
            CollisionOverride {
                collision_id: col_long_id,
                resolution: CollisionResolution::KeepBoth,
                winner_hash: None,
            },
        ],
        ..OverridesConfig::default()
    };

    let plan = build_migration_plan(&catalog, &overrides, default_test_options())
        .expect("plan with keep_both succeeds");

    // All copy_operations must have strictly unique case-folded target paths
    let folded_targets: BTreeSet<CaseFoldedPath> = plan
        .copy_operations
        .iter()
        .map(|op| CaseFoldedPath::from_relative_path(&op.target_rel_path))
        .collect();
    assert_eq!(folded_targets.len(), plan.copy_operations.len());

    // Must NOT overwrite on-disk Band/Album/01 - Song.mp3, and must NOT collide with literal Song (2)
    let targets: Vec<&str> = plan
        .copy_operations
        .iter()
        .map(|op| op.target_rel_path.as_str())
        .collect();
    assert!(!targets.contains(&"Band/Album/01 - Song.mp3"));
    assert!(targets.contains(&"Band/Album/01 - Song (2).mp3"));
    assert!(targets.contains(&"Band/Album/01 - Song (3).mp3"));
    assert!(
        targets
            .iter()
            .any(|t| t.ends_with(" (2).mp3") && t.contains("02 - SSS"))
    );
}

#[test]
fn incremental_unsorted_collision_lossless_ranking_art_preservation_and_newline_comments() {
    let mut catalog = base_catalog();

    // 1. Existing target file in _Unsorted collides SamePath with new untagged file
    catalog.audio_files.push(make_audio(
        "target",
        "_Unsorted/foo.mp3",
        "unsorted-existing",
        AudioFormat::Mp3,
        Some(192),
        AudioTags::default(),
    ));
    catalog.audio_files.push(make_audio(
        "takeout-1",
        "uploads/foo.mp3",
        "unsorted-new",
        AudioFormat::Mp3,
        Some(128),
        AudioTags::default(),
    ));

    // 2. Lossless ranking: 24-bit/48kHz FLAC (900 kbps) beats 16-bit/44.1kHz WAV (1411 kbps)
    //    AND ExistingLibrary cover.jpg is STILL copied even though Takeout FLAC won!
    let hires_tags = AudioTags {
        artist: Some("HiRes Band".into()),
        album: Some("HiRes Album".into()),
        title: Some("Crystal".into()),
        track_number: Some(TrackNumber::new(1).unwrap()),
        ..AudioTags::default()
    };
    let mut hires_flac = make_audio(
        "takeout-1",
        "uploads/crystal.flac",
        "crystal-flac-24-48",
        AudioFormat::Flac,
        Some(900),
        hires_tags.clone(),
    );
    hires_flac.properties.sample_rate_hz = Some(48_000);
    hires_flac.properties.bit_depth = Some(24);

    let wav_16_44 = make_audio(
        "existing-1",
        "HiRes Album/01.wav",
        "crystal-wav-16-44",
        AudioFormat::Wav,
        Some(1411),
        hires_tags,
    );
    let hires_flac_hash = hires_flac.content_hash;
    catalog.audio_files.push(hires_flac);
    catalog.audio_files.push(wav_16_44);
    catalog.album_art.push(AlbumArtRecord {
        root_id: SourceRootId::new("existing-1").unwrap(),
        rel_path: RelativePath::new("HiRes Album/cover.jpg").unwrap(),
        album_folder_rel: Some(RelativePath::new("HiRes Album").unwrap()),
        size_bytes: 300,
        content_hash: hash_of("hires-cover"),
        extension: "jpg".into(),
    });

    // 3. Newline in source path must not break generated starter overrides.toml
    catalog.audio_files.push(make_audio(
        "takeout-1",
        "uploads/bad\nname.mp3",
        "newline-file",
        AudioFormat::Mp3,
        Some(128),
        AudioTags::default(),
    ));

    let plan = build_migration_plan(
        &catalog,
        &OverridesConfig::default(),
        default_test_options(),
    )
    .expect("build plan");

    // _Unsorted/foo.mp3 collision detected and target file won (no overwriting copy op)
    assert!(plan.collisions.iter().any(|c| {
        c.reason == CollisionReason::SamePath && c.target_rel_path.as_str() == "_Unsorted/foo.mp3"
    }));
    assert!(
        !plan
            .copy_operations
            .iter()
            .any(|op| op.target_rel_path.as_str() == "_Unsorted/foo.mp3")
    );

    // 24-bit/48kHz FLAC beat 16-bit/44.1kHz WAV despite lower bitrate
    let hires_col = plan
        .collisions
        .iter()
        .find(|c| c.reason == CollisionReason::CrossFormatTrack)
        .expect("cross-format collision");
    assert_eq!(hires_col.winner.content_hash, hires_flac_hash);

    // ExistingLibrary cover.jpg preserved in HiRes Band/HiRes Album/cover.jpg
    assert!(plan.copy_operations.iter().any(|op| {
        op.kind == CopyKind::AlbumArt
            && op.target_rel_path.as_str() == "HiRes Band/HiRes Album/cover.jpg"
    }));

    // Starter overrides TOML remains syntactically valid despite newline in filename
    let starter = render_starter_overrides(&plan);
    assert!(
        OverridesConfig::from_toml_str(&starter).is_ok(),
        "starter TOML must remain valid:\n{starter}"
    );
}

#[test]
fn build_migration_plan_rejects_invalid_unsorted_dir() {
    let catalog = base_catalog();
    for bad in ["", "...", "a/b", "Playlists"] {
        assert!(
            matches!(
                build_migration_plan(
                    &catalog,
                    &OverridesConfig::default(),
                    PlanOptions {
                        unsorted_dir: bad.to_string(),
                        ..default_test_options()
                    },
                ),
                Err(PlanError::InvalidUnsortedDir { .. })
            ),
            "expected InvalidUnsortedDir for {bad:?}"
        );
    }
}

#[test]
fn use_takeout_csv_applies_companion_fallback_respects_precedence_and_boosts_playlists() {
    let mut catalog = base_catalog();

    // 1. Tagless upload whose artist/album/title exist in Takeout CSV
    let csv_only = make_audio(
        "takeout-1",
        "uploads/A Lot Of Nothing_ IX.mp3",
        "coheed-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags::default(),
    );
    let csv_only_hash = csv_only.content_hash;
    catalog.audio_files.push(csv_only);

    // 2. Partial embedded tags: embedded artist must win over distinct CSV primary artist;
    //    CSV fills only missing album
    let partial = make_audio(
        "takeout-1",
        "uploads/Partial Song.mp3",
        "partial-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags {
            artist: Some("Embedded & Artist".into()),
            title: Some("Partial Song".into()),
            ..AudioTags::default()
        },
    );
    let partial_hash = partial.content_hash;
    catalog.audio_files.push(partial);

    // 3. Overrides precedence: overrides.toml setting album_artist/album/title (omitting artist)
    //    must beat CSV without leaking CSV artist or inflating csv_assisted
    let overridden = make_audio(
        "takeout-1",
        "uploads/Override Me.mp3",
        "override-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags::default(),
    );
    let overridden_hash = overridden.content_hash;
    catalog.audio_files.push(overridden);

    // 4. Filename-guessed artist with CSV album/title only: must NOT apply FilenamePattern artist
    let filename_guess = make_audio(
        "takeout-1",
        "uploads/(Black_Sheep) - This Or That.MP3.mp3",
        "blacksheep-bytes",
        AudioFormat::Mp3,
        Some(192),
        AudioTags::default(),
    );
    let filename_guess_hash = filename_guess.content_hash;
    catalog.audio_files.push(filename_guess);

    // 5. Partial override + CSV: override sets album only, CSV supplies artist & title
    let hybrid = make_audio(
        "takeout-1",
        "uploads/Hybrid Song.mp3",
        "hybrid-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags::default(),
    );
    let hybrid_hash = hybrid.content_hash;
    catalog.audio_files.push(hybrid);

    // 6. Higher-quality tagged FLAC colliding with loser_csv must NOT inflate csv_assisted_count
    let loser_csv = make_audio(
        "takeout-1",
        "uploads/Lose Collision.mp3",
        "loser-csv-bytes",
        AudioFormat::Mp3,
        Some(128),
        AudioTags::default(),
    );
    catalog.audio_files.push(loser_csv);
    let winner_flac = make_audio(
        "existing-1",
        "Loser Album/Lose Collision.flac",
        "winner-flac-bytes",
        AudioFormat::Flac,
        Some(950),
        AudioTags {
            artist: Some("Loser Band".into()),
            album: Some("Loser Album".into()),
            title: Some("Lose Collision".into()),
            ..AudioTags::default()
        },
    );
    catalog.audio_files.push(winner_flac);

    // 7. ExistingLibrary-only track with ParentFolder suggestion + matching streaming CSV title:
    //    must NOT apply ParentFolder or CompanionCsv auto-placement
    let existing_only = make_audio(
        "existing-1",
        "Folder Artist - Folder Album/Intro.mp3",
        "existing-only-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags::default(),
    );
    let existing_only_hash = existing_only.content_hash;
    catalog.audio_files.push(existing_only);

    // 8. Exact duplicate present in both ExistingLibrary and TakeoutExport:
    //    ExistingLibrary wins canonical copy, AND Takeout CSV fallback still applies!
    let shared_dup_existing = make_audio(
        "existing-1",
        "Shared Folder/Shared Track.mp3",
        "shared-dup-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags::default(),
    );
    let shared_dup_takeout = make_audio(
        "takeout-1",
        "uploads/Shared Track.mp3",
        "shared-dup-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags::default(),
    );
    let shared_dup_hash = shared_dup_existing.content_hash;
    catalog.audio_files.push(shared_dup_existing);
    catalog.audio_files.push(shared_dup_takeout);

    // 9. Compilation with embedded is_compilation = true and missing artist/album:
    //    CSV fills artist & album, effective_artist stays "Various Artists"
    let comp_track = make_audio(
        "takeout-1",
        "uploads/Comp Track.mp3",
        "comp-track-bytes",
        AudioFormat::Mp3,
        Some(256),
        AudioTags {
            is_compilation: true,
            title: Some("Comp Track".into()),
            ..AudioTags::default()
        },
    );
    let comp_track_hash = comp_track.content_hash;
    catalog.audio_files.push(comp_track);

    catalog.takeout_metadata = vec![
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music library songs.csv").unwrap(),
            video_id: Some(VideoId::new("vidCoheed").unwrap()),
            title: Some("A Lot Of Nothing: IX".into()),
            album: Some("In Keeping Secrets Of Silent Earth: 3".into()),
            artists: vec!["Coheed & Cambria".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("Partial Song".into()),
            album: Some("CSV Album".into()),
            // Distinct primary artist + normalized secondary artist matching embedded hint
            artists: vec!["Other Primary".into(), "Embedded and Artist".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: Some(VideoId::new("vidOverride").unwrap()),
            title: Some("Override Me".into()),
            album: Some("CSV Override Album".into()),
            artists: vec!["CSV Override Artist".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("(Black_Sheep) - This Or That.MP3".into()),
            album: Some("Dracula Dossier".into()),
            artists: Vec::new(),
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("Hybrid Song".into()),
            album: Some("CSV Hybrid Album".into()),
            artists: vec!["CSV Hybrid Artist".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("Lose Collision".into()),
            album: Some("Loser Album".into()),
            artists: vec!["Loser Band".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music library songs.csv").unwrap(),
            video_id: None,
            title: Some("Intro".into()),
            album: Some("Unrelated Streaming Album".into()),
            artists: vec!["Unrelated Streaming Artist".into()],
            duration: None,
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("Shared Track".into()),
            album: Some("Shared Album".into()),
            artists: vec!["Shared Artist".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
        TakeoutMetadataEntry {
            source_csv_rel: RelativePath::new("uploads/music uploads metadata.csv").unwrap(),
            video_id: None,
            title: Some("Comp Track".into()),
            album: Some("OST Compilation".into()),
            artists: vec!["Guest Singer".into()],
            duration: Some(TrackDuration::from_millis(180_000)),
        },
    ];

    catalog.playlists.push(PlaylistRecord {
        root_id: SourceRootId::new("takeout-1").unwrap(),
        rel_path: RelativePath::new("playlists/Prog.csv").unwrap(),
        playlist_name: "Prog".into(),
        entries: vec![
            PlaylistEntry {
                video_id: VideoId::new("vidCoheed").unwrap(),
                added_at: None,
            },
            PlaylistEntry {
                video_id: VideoId::new("vidOverride").unwrap(),
                added_at: None,
            },
        ],
    });

    let overrides = OverridesConfig {
        metadata_overrides: vec![
            MetadataOverride {
                content_hash: overridden_hash,
                album_artist: Some("Manual Album Artist".into()),
                artist: None,
                album: Some("Manual Album".into()),
                title: Some("Manual Title".into()),
                track_number: None,
                disc_number: None,
                is_compilation: None,
            },
            MetadataOverride {
                content_hash: hybrid_hash,
                album_artist: None,
                artist: None,
                album: Some("Manual Hybrid Album".into()),
                title: None,
                track_number: None,
                disc_number: None,
                is_compilation: None,
            },
        ],
        ..OverridesConfig::default()
    };

    // Default (use_takeout_csv = false): 8 tracks remain unsorted; playlist entries unmatched
    let plan_off = build_migration_plan(&catalog, &overrides, default_test_options())
        .expect("plan without csv fallback");
    assert_eq!(plan_off.summary.csv_assisted_count, 0);
    assert_eq!(plan_off.summary.unsorted_count, 8);
    assert_eq!(plan_off.playlists[0].matched_entries.len(), 0);
    assert_eq!(plan_off.playlists[0].unmatched_entries.len(), 2);

    // Opt-in (use_takeout_csv = true):
    let plan_on = build_migration_plan(
        &catalog,
        &overrides,
        PlanOptions {
            use_takeout_csv: true,
            ..default_test_options()
        },
    )
    .expect("plan with csv fallback");

    let target_for = |hash: ContentHash| -> &str {
        plan_on
            .copy_operations
            .iter()
            .find(|op| op.source_hash == hash)
            .expect("copy op")
            .target_rel_path
            .as_str()
    };

    // 1. Tagless upload placed via CSV
    assert_eq!(
        target_for(csv_only_hash),
        "Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3"
    );
    // 2. Embedded artist preserved (NOT overwritten by "Other Primary"), CSV album applied
    assert_eq!(
        target_for(partial_hash),
        "Embedded & Artist/CSV Album/Partial Song.mp3"
    );
    // 3. overrides.toml album_artist/album/title beats CSV without leaking CSV artist
    assert_eq!(
        target_for(overridden_hash),
        "Manual Album Artist/Manual Album/Manual Title.mp3"
    );
    // 4. Filename-guessed artist NOT auto-applied -> stays in _Unsorted
    assert_eq!(
        target_for(filename_guess_hash),
        "_Unsorted/(Black_Sheep) - This Or That.MP3.mp3"
    );
    // 5. Partial override + CSV combines override album with CSV artist/title
    assert_eq!(
        target_for(hybrid_hash),
        "CSV Hybrid Artist/Manual Hybrid Album/Hybrid Song.mp3"
    );
    // 7. ExistingLibrary-only file does NOT auto-apply ParentFolder or streaming CSV
    assert_eq!(
        target_for(existing_only_hash),
        "_Unsorted/Folder Artist - Folder Album/Intro.mp3"
    );
    // 8. Shared ExistingLibrary + TakeoutExport duplicate IS eligible for Takeout CSV fallback
    assert_eq!(
        target_for(shared_dup_hash),
        "Shared Artist/Shared Album/Shared Track.mp3"
    );
    // 9. Compilation keeps "Various Artists" folder and gets CSV album
    assert_eq!(
        target_for(comp_track_hash),
        "Various Artists/OST Compilation/Comp Track.mp3"
    );

    // Summary counts: 5 surviving CSV-assisted placements
    // (csv_only + partial + hybrid + shared_dup + comp_track;
    // loser_csv lost collision, overridden used album_artist override, filename_guess & existing_only stayed unsorted)
    assert_eq!(plan_on.summary.csv_assisted_count, 5);
    assert_eq!(plan_on.summary.unsorted_count, 2);
    assert_eq!(plan_on.collisions.len(), 1);

    // MissingTagRecord csv_assisted flags
    let rec_for = |hash: ContentHash| {
        plan_on
            .missing_tag_records
            .iter()
            .find(|r| r.content_hash == hash)
            .expect("missing tag record")
    };
    assert!(rec_for(csv_only_hash).csv_assisted);
    assert!(!rec_for(csv_only_hash).routed_to_unsorted);
    assert!(rec_for(partial_hash).csv_assisted);
    assert!(!rec_for(partial_hash).routed_to_unsorted);
    assert!(!rec_for(overridden_hash).csv_assisted);
    assert!(rec_for(overridden_hash).override_applied);
    assert!(rec_for(hybrid_hash).csv_assisted);
    assert!(rec_for(hybrid_hash).override_applied);
    assert!(rec_for(filename_guess_hash).routed_to_unsorted);
    assert!(rec_for(existing_only_hash).routed_to_unsorted);
    assert!(!rec_for(existing_only_hash).csv_assisted);
    assert!(rec_for(shared_dup_hash).csv_assisted);
    assert!(rec_for(comp_track_hash).csv_assisted);

    // Playlist matching resolves vidCoheed via CSV-populated metadata, and vidOverride
    // remains unmatched (confirming CSV artist did NOT leak onto overridden_hash!)
    assert_eq!(plan_on.playlists[0].matched_entries.len(), 1);
    assert_eq!(
        plan_on.playlists[0].matched_entries[0]
            .target_rel_path
            .as_str(),
        "Coheed & Cambria/In Keeping Secrets Of Silent Earth_ 3/A Lot Of Nothing_ IX.mp3"
    );
    assert_eq!(plan_on.playlists[0].unmatched_entries.len(), 1);
    assert_eq!(
        plan_on.playlists[0].unmatched_entries[0].video_id.as_str(),
        "vidOverride"
    );
}

#[test]
fn render_starter_overrides_separates_unsorted_and_placed_missing_tag_sections() {
    let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();
    let h_unsorted = hash_of("starter-unsorted");
    let h_placed = hash_of("starter-placed");

    let unsorted_rec = MissingTagRecord {
        source_path: PathBuf::from("/src/unsorted.mp3"),
        content_hash: h_unsorted,
        missing_fields: vec![CoreTagField::Artist, CoreTagField::Album],
        existing_tags: AudioTags::default(),
        inferred_suggestions: InferredSuggestions::default(),
        planned_target_rel: RelativePath::new("_Unsorted/unsorted.mp3").unwrap(),
        routed_to_unsorted: true,
        override_applied: false,
        csv_assisted: false,
    };
    let placed_rec = MissingTagRecord {
        source_path: PathBuf::from("/src/placed_no_track.mp3"),
        content_hash: h_placed,
        missing_fields: vec![CoreTagField::TrackNumber],
        existing_tags: AudioTags {
            artist: Some("Band".into()),
            album: Some("Album".into()),
            title: Some("Song".into()),
            ..AudioTags::default()
        },
        inferred_suggestions: InferredSuggestions::default(),
        planned_target_rel: RelativePath::new("Band/Album/Song.mp3").unwrap(),
        routed_to_unsorted: false,
        override_applied: false,
        csv_assisted: true,
    };

    let mut plan_both = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
    plan_both.missing_tag_records = vec![placed_rec.clone(), unsorted_rec.clone()];

    let starter = render_starter_overrides(&plan_both);
    assert!(
        OverridesConfig::from_toml_str(&starter).is_ok(),
        "starter TOML must remain valid:\n{starter}"
    );

    let unsorted_hdr = "# Metadata Overrides — Unsorted Tracks (Missing Artist or Album)";
    let placed_hdr =
        "# Metadata Overrides — Placed Tracks (Optional Track Number / Title Refinements)";
    let col_hdr = "# Collision Overrides";
    let u_pos = starter.find(unsorted_hdr).expect("unsorted header");
    let p_pos = starter.find(placed_hdr).expect("placed header");
    let c_pos = starter.find(col_hdr).expect("collision header");
    assert!(u_pos < p_pos && p_pos < c_pos);

    let unsorted_block = &starter[u_pos..p_pos];
    let placed_block = &starter[p_pos..c_pos];
    assert!(unsorted_block.contains(&h_unsorted.to_string()));
    assert!(!unsorted_block.contains(&h_placed.to_string()));
    assert!(placed_block.contains(&h_placed.to_string()));
    assert!(!placed_block.contains(&h_unsorted.to_string()));

    // Only placed records (0 unsorted): Unsorted section reports none, Placed section has entry
    let mut plan_only_placed = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
    plan_only_placed.missing_tag_records = vec![placed_rec];
    let starter_placed = render_starter_overrides(&plan_only_placed);
    assert!(OverridesConfig::from_toml_str(&starter_placed).is_ok());
    let u_pos2 = starter_placed.find(unsorted_hdr).expect("unsorted header");
    let p_pos2 = starter_placed.find(placed_hdr).expect("placed header");
    let c_pos2 = starter_placed.find(col_hdr).expect("collision header");
    assert!(starter_placed[u_pos2..p_pos2].contains("# No tracks routed to unsorted."));
    assert!(starter_placed[p_pos2..c_pos2].contains(&h_placed.to_string()));

    // Only unsorted records (0 placed): Placed section reports none, Unsorted section has entry
    let mut plan_only_unsorted = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
    plan_only_unsorted.missing_tag_records = vec![unsorted_rec];
    let starter_unsorted = render_starter_overrides(&plan_only_unsorted);
    assert!(OverridesConfig::from_toml_str(&starter_unsorted).is_ok());
    let u_pos3 = starter_unsorted
        .find(unsorted_hdr)
        .expect("unsorted header");
    let p_pos3 = starter_unsorted.find(placed_hdr).expect("placed header");
    let c_pos3 = starter_unsorted.find(col_hdr).expect("collision header");
    assert!(starter_unsorted[u_pos3..p_pos3].contains(&h_unsorted.to_string()));
    assert!(
        starter_unsorted[p_pos3..c_pos3]
            .contains("# No placed tracks with incomplete embedded tags.")
    );
}

#[test]
fn render_starter_overrides_emits_only_ambiguous_playlist_overrides_and_omits_unresolved_ids() {
    use crate::domain::plan::{AmbiguousPlaylistEntry, PlannedPlaylist};

    let ts = Timestamp::parse_rfc3339("2026-06-02T12:00:00Z").unwrap();

    // 1. Both ambiguous and unresolved IDs (including overlapping unresolved ID across playlists)
    let mut plan_mixed = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
    plan_mixed.playlists = vec![
        PlannedPlaylist {
            playlist_name: "Mix A".into(),
            target_rel_path: RelativePath::new("Playlists/Mix A.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: vec![
                VideoId::new("vidStreamA1").unwrap(),
                VideoId::new("vidStreamDup").unwrap(),
            ],
            ambiguous_entries: vec![AmbiguousPlaylistEntry {
                video_id: VideoId::new("vidAmbPick").unwrap(),
                title: Some("C'mon Kid".into()),
                album: None,
                artists: vec!["Dave Hause".into()],
                candidate_targets: vec![
                    RelativePath::new("Dave Hause/A/01 - C'mon Kid.mp3").unwrap(),
                    RelativePath::new("Various Artists/B/01 - C'mon Kid.mp3").unwrap(),
                ],
            }],
        },
        PlannedPlaylist {
            playlist_name: "Mix B".into(),
            target_rel_path: RelativePath::new("Playlists/Mix B.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: vec![VideoId::new("vidStreamDup").unwrap()],
            ambiguous_entries: Vec::new(),
        },
    ];

    let starter_mixed = render_starter_overrides(&plan_mixed);
    assert!(
        OverridesConfig::from_toml_str(&starter_mixed).is_ok(),
        "starter TOML must remain valid:\n{starter_mixed}"
    );
    let pl_pos = starter_mixed
        .find("# Playlist Overrides")
        .expect("playlist overrides header");
    let excl_pos = starter_mixed
        .find("[exclusions]")
        .expect("exclusions header");
    let pl_section = &starter_mixed[pl_pos..excl_pos];

    assert!(pl_section.contains("# [[playlist_overrides]]"));
    assert!(pl_section.contains("# video_id = \"vidAmbPick\""));
    assert!(pl_section.contains("Dave Hause/A/01 - C'mon Kid.mp3"));
    assert!(pl_section.contains("Various Artists/B/01 - C'mon Kid.mp3"));
    assert!(pl_section.contains("2 distinct unresolved Video ID(s)"));
    assert!(!pl_section.contains("vidStreamA1"));
    assert!(!pl_section.contains("vidStreamDup"));

    // 2. Only unresolved IDs (0 ambiguous): zero [[playlist_overrides]] blocks, concise note
    let mut plan_only_unres = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
    plan_only_unres.playlists = vec![PlannedPlaylist {
        playlist_name: "Streaming Only".into(),
        target_rel_path: RelativePath::new("Playlists/Streaming Only.m3u8").unwrap(),
        matched_entries: Vec::new(),
        unmatched_entries: Vec::new(),
        unresolved_video_ids: vec![VideoId::new("vidOnlyStream").unwrap()],
        ambiguous_entries: Vec::new(),
    }];
    let starter_unres = render_starter_overrides(&plan_only_unres);
    assert!(OverridesConfig::from_toml_str(&starter_unres).is_ok());
    let pl_pos2 = starter_unres.find("# Playlist Overrides").unwrap();
    let excl_pos2 = starter_unres.find("[exclusions]").unwrap();
    let pl_section2 = &starter_unres[pl_pos2..excl_pos2];
    assert!(pl_section2.contains("# No ambiguous playlist matches detected."));
    assert!(pl_section2.contains("1 distinct unresolved Video ID(s)"));
    assert!(!pl_section2.contains("# [[playlist_overrides]]"));
    assert!(!pl_section2.contains("vidOnlyStream"));

    // 3. No ambiguous and no unresolved: clean empty message, no omission note
    let plan_empty = MigrationPlan::new(ts, ts, PathBuf::from("/dst/unified"));
    let starter_empty = render_starter_overrides(&plan_empty);
    assert!(OverridesConfig::from_toml_str(&starter_empty).is_ok());
    let pl_pos3 = starter_empty.find("# Playlist Overrides").unwrap();
    let excl_pos3 = starter_empty.find("[exclusions]").unwrap();
    let pl_section3 = &starter_empty[pl_pos3..excl_pos3];
    assert!(pl_section3.contains("# No ambiguous playlist matches detected."));
    assert!(!pl_section3.contains("distinct unresolved Video ID(s)"));
}
