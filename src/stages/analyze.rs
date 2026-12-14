use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::cli::{AnalyzeArgs, EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR};
use crate::domain::analysis::{AnalysisCatalog, AnalysisError, AnalysisErrorKind, IgnoredSummary};
use crate::domain::ids::SourceRootId;
use crate::domain::source::{AlbumArtRecord, AudioFileRecord, SourceRole, SourceRoot};
use crate::domain::time::Timestamp;
use crate::io::artifact_writer::{self, ArtifactWriter};
use crate::io::audio_probe::AudioProbeError;
use crate::io::csv_parser::CsvParseError;
use crate::io::{IoError, audio_probe, csv_parser, hasher, scanner};
use crate::report;

/// Errors returned by Stage 1 (`analyze`) execution.
#[derive(Debug, Error)]
pub enum AnalyzeError {
    #[error("source directory does not exist: '{path}'")]
    SourceRootNotFound { path: PathBuf },

    #[error("configured root is not a directory: '{path}'")]
    SourceRootNotDirectory { path: PathBuf },

    #[error("configured roots overlap or duplicate each other: '{first}' and '{second}'")]
    OverlappingRoots { first: PathBuf, second: PathBuf },

    #[error("I/O error accessing root '{path}': {source}")]
    RootIo {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error(transparent)]
    ArtifactWrite(#[from] IoError),
}

impl AnalyzeError {
    /// Maps this error to the CLI exit code defined in `docs/design_doc.md` §3.3.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::SourceRootNotFound { .. }
            | Self::SourceRootNotDirectory { .. }
            | Self::OverlappingRoots { .. } => EXIT_USAGE_OR_INPUT_ERROR,
            Self::RootIo { .. } => EXIT_RUNTIME_ERROR,
            Self::ArtifactWrite(
                IoError::InvalidArtifactExtension { .. }
                | IoError::ArtifactInsideSourceRoot { .. }
                | IoError::OverridesAlreadyExists { .. }
                | IoError::Domain(_),
            ) => EXIT_USAGE_OR_INPUT_ERROR,
            Self::ArtifactWrite(IoError::Fs { .. }) => EXIT_RUNTIME_ERROR,
        }
    }
}

const ANALYZE_PROGRESS_INTERVAL: usize = 50;
const PROGRESS_TIME_INTERVAL: Duration = Duration::from_secs(2);

/// Performs read-only Stage 1 analysis across `roots` and builds a deterministic
/// [`AnalysisCatalog`].
pub fn build_analysis_catalog(roots: &[SourceRoot], created_at: Timestamp) -> AnalysisCatalog {
    let mut sink = io::sink();
    build_analysis_catalog_with_progress(roots, created_at, &mut sink)
}

/// Performs read-only Stage 1 analysis across `roots`, streaming periodic progress
/// updates to `progress` so large libraries never appear hung.
pub fn build_analysis_catalog_with_progress(
    roots: &[SourceRoot],
    created_at: Timestamp,
    progress: &mut dyn Write,
) -> AnalysisCatalog {
    let mut catalog = AnalysisCatalog::new(created_at);
    catalog.roots = roots.to_vec();

    for root in roots {
        let root_start = Instant::now();
        let _ = writeln!(
            progress,
            "Scanning root '{}' ({})...",
            root.id,
            root.root_path.display()
        );
        let _ = progress.flush();

        let scanned = scanner::scan_root(&root.id, &root.root_path);
        merge_ignored_summary(&mut catalog.ignored_summary, &scanned.ignored_summary);
        catalog.errors.extend(scanned.errors);

        let total_audio = scanned.audio_files.len();
        let mut last_progress_at = Instant::now();

        for (idx, audio) in scanned.audio_files.into_iter().enumerate() {
            match analyze_audio_file(&root.id, audio) {
                Ok(record) => catalog.audio_files.push(record),
                Err(err) => catalog.errors.push(err),
            }

            let done = idx + 1;
            if done == total_audio
                || done.is_multiple_of(ANALYZE_PROGRESS_INTERVAL)
                || last_progress_at.elapsed() >= PROGRESS_TIME_INTERVAL
            {
                let _ = writeln!(
                    progress,
                    "Analyzing '{}': {done}/{total_audio} audio file(s) [{}]",
                    root.id,
                    report::format_duration(root_start.elapsed())
                );
                let _ = progress.flush();
                last_progress_at = Instant::now();
            }
        }

        for art in scanned.album_art {
            let (content_hash, size_bytes) = match hasher::hash_file(&art.abs_path) {
                Ok(pair) => pair,
                Err(err) => {
                    catalog.errors.push(AnalysisError {
                        root_id: root.id.clone(),
                        rel_path: art.rel_path,
                        kind: AnalysisErrorKind::Io,
                        message: format!("failed to hash album art file: {err}"),
                    });
                    continue;
                }
            };

            catalog.album_art.push(AlbumArtRecord {
                root_id: root.id.clone(),
                rel_path: art.rel_path,
                album_folder_rel: art.album_folder_rel,
                size_bytes,
                content_hash,
                extension: art.extension,
            });
        }

        for playlist_csv in scanned.playlist_csvs {
            match csv_parser::parse_playlist_csv_file(
                root.id.clone(),
                playlist_csv.rel_path.clone(),
                &playlist_csv.abs_path,
            ) {
                Ok(parsed) => {
                    for msg in parsed.row_errors {
                        catalog.errors.push(AnalysisError {
                            root_id: root.id.clone(),
                            rel_path: playlist_csv.rel_path.clone(),
                            kind: AnalysisErrorKind::CsvParse,
                            message: msg,
                        });
                    }
                    catalog.playlists.push(parsed.record);
                }
                Err(err) => {
                    let kind = match err {
                        CsvParseError::Io(_) => AnalysisErrorKind::Io,
                        CsvParseError::Parse(_) => AnalysisErrorKind::CsvParse,
                    };
                    catalog.errors.push(AnalysisError {
                        root_id: root.id.clone(),
                        rel_path: playlist_csv.rel_path,
                        kind,
                        message: err.to_string(),
                    });
                }
            }
        }

        for metadata_csv in scanned.companion_metadata_csvs {
            match csv_parser::parse_companion_metadata_csv_file(
                metadata_csv.rel_path.clone(),
                &metadata_csv.abs_path,
            ) {
                Ok(parsed) => {
                    for msg in parsed.row_errors {
                        catalog.errors.push(AnalysisError {
                            root_id: root.id.clone(),
                            rel_path: metadata_csv.rel_path.clone(),
                            kind: AnalysisErrorKind::CsvParse,
                            message: msg,
                        });
                    }
                    catalog.takeout_metadata.extend(parsed.entries);
                }
                Err(err) => {
                    let kind = match err {
                        CsvParseError::Io(_) => AnalysisErrorKind::Io,
                        CsvParseError::Parse(_) => AnalysisErrorKind::CsvParse,
                    };
                    catalog.errors.push(AnalysisError {
                        root_id: root.id.clone(),
                        rel_path: metadata_csv.rel_path,
                        kind,
                        message: err.to_string(),
                    });
                }
            }
        }
    }

    sort_catalog_deterministically(&mut catalog);
    catalog
}

/// Runs Stage 1 (`analyze`) from validated CLI arguments, writing `analysis.json`
/// and `analysis_report.md` via [`ArtifactWriter`].
pub fn run_analyze(args: &AnalyzeArgs) -> Result<AnalysisCatalog, AnalyzeError> {
    let mut roots = Vec::new();
    let mut protected_roots: Vec<PathBuf> = Vec::new();

    for (idx, path) in args.takeout.iter().enumerate() {
        let canonical = validate_existing_dir(path)?;
        ensure_no_root_overlap(&protected_roots, &canonical)?;
        let id = SourceRootId::from_validated(format!("takeout-{}", idx + 1));
        roots.push(SourceRoot {
            id,
            role: SourceRole::TakeoutExport,
            root_path: canonical.clone(),
        });
        protected_roots.push(canonical);
    }

    for (idx, path) in args.existing_library.iter().enumerate() {
        let canonical = validate_existing_dir(path)?;
        ensure_no_root_overlap(&protected_roots, &canonical)?;
        let id = SourceRootId::from_validated(format!("existing-{}", idx + 1));
        roots.push(SourceRoot {
            id,
            role: SourceRole::ExistingLibrary,
            root_path: canonical.clone(),
        });
        protected_roots.push(canonical);
    }

    if let Some(target_path) = &args.target_library {
        match fs::metadata(target_path) {
            Ok(meta) if meta.is_dir() => {
                let canonical =
                    fs::canonicalize(target_path).map_err(|source| AnalyzeError::RootIo {
                        path: target_path.clone(),
                        source,
                    })?;
                ensure_no_root_overlap(&protected_roots, &canonical)?;
                let id = SourceRootId::from_validated("target".to_string());
                roots.push(SourceRoot {
                    id,
                    role: SourceRole::ExistingUnifiedTarget,
                    root_path: canonical.clone(),
                });
                protected_roots.push(canonical);
            }
            Ok(_) => {
                return Err(AnalyzeError::SourceRootNotDirectory {
                    path: target_path.clone(),
                });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let resolved =
                    artifact_writer::resolve_for_containment(target_path).map_err(|source| {
                        AnalyzeError::RootIo {
                            path: target_path.clone(),
                            source,
                        }
                    })?;
                ensure_no_root_overlap(&protected_roots, &resolved)?;
                protected_roots.push(resolved);
            }
            Err(source) => {
                return Err(AnalyzeError::RootIo {
                    path: target_path.clone(),
                    source,
                });
            }
        }
    }

    // Fail fast on invalid output/report paths before scanning potentially huge libraries.
    let writer = ArtifactWriter::new(protected_roots);
    writer.validate_json_path(&args.output)?;
    writer.validate_markdown_path(&args.report)?;

    let catalog = {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        build_analysis_catalog_with_progress(&roots, Timestamp::now(), &mut handle)
    };
    let markdown = report::render_analysis_report(&catalog);

    writer.write_analysis_catalog(&args.output, &catalog)?;
    writer.write_markdown_report(&args.report, &markdown)?;

    Ok(catalog)
}

fn analyze_audio_file(
    root_id: &SourceRootId,
    audio: scanner::DiscoveredAudio,
) -> Result<AudioFileRecord, AnalysisError> {
    let (content_hash, size_bytes) =
        hasher::hash_file(&audio.abs_path).map_err(|err| AnalysisError {
            root_id: root_id.clone(),
            rel_path: audio.rel_path.clone(),
            kind: AnalysisErrorKind::Io,
            message: format!("failed to hash audio file: {err}"),
        })?;

    let probed = audio_probe::probe_audio_file(&audio.abs_path, audio.format).map_err(|err| {
        let kind = match err {
            AudioProbeError::Io(_) => AnalysisErrorKind::Io,
            AudioProbeError::Probe(_) => AnalysisErrorKind::AudioProbe,
        };
        AnalysisError {
            root_id: root_id.clone(),
            rel_path: audio.rel_path.clone(),
            kind,
            message: err.to_string(),
        }
    })?;

    Ok(AudioFileRecord {
        root_id: root_id.clone(),
        rel_path: audio.rel_path,
        size_bytes,
        content_hash,
        properties: probed.properties,
        tags: probed.tags,
        parent_folder_name: audio.parent_folder_name,
        original_filename: audio.original_filename,
    })
}

fn validate_existing_dir(path: &Path) -> Result<PathBuf, AnalyzeError> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            fs::canonicalize(path).map_err(|source| AnalyzeError::RootIo {
                path: path.to_path_buf(),
                source,
            })
        }
        Ok(_) => Err(AnalyzeError::SourceRootNotDirectory {
            path: path.to_path_buf(),
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            Err(AnalyzeError::SourceRootNotFound {
                path: path.to_path_buf(),
            })
        }
        Err(source) => Err(AnalyzeError::RootIo {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn ensure_no_root_overlap(existing: &[PathBuf], candidate: &Path) -> Result<(), AnalyzeError> {
    for prior in existing {
        if candidate.starts_with(prior) || prior.starts_with(candidate) {
            return Err(AnalyzeError::OverlappingRoots {
                first: prior.clone(),
                second: candidate.to_path_buf(),
            });
        }
    }
    Ok(())
}

fn merge_ignored_summary(target: &mut IgnoredSummary, other: &IgnoredSummary) {
    target.total_files += other.total_files;
    target.total_bytes += other.total_bytes;
    for (ext, stats) in &other.by_extension {
        let entry = target.by_extension.entry(ext.clone()).or_default();
        entry.file_count += stats.file_count;
        entry.total_bytes += stats.total_bytes;
    }
}

fn sort_catalog_deterministically(catalog: &mut AnalysisCatalog) {
    catalog
        .audio_files
        .sort_by(|a, b| (&a.root_id, &a.rel_path).cmp(&(&b.root_id, &b.rel_path)));
    catalog
        .album_art
        .sort_by(|a, b| (&a.root_id, &a.rel_path).cmp(&(&b.root_id, &b.rel_path)));
    catalog
        .playlists
        .sort_by(|a, b| (&a.root_id, &a.rel_path).cmp(&(&b.root_id, &b.rel_path)));
    catalog.takeout_metadata.sort_by(|a, b| {
        (
            &a.source_csv_rel,
            &a.video_id,
            &a.title,
            &a.album,
            &a.artists,
            &a.duration,
        )
            .cmp(&(
                &b.source_csv_rel,
                &b.video_id,
                &b.title,
                &b.album,
                &b.artists,
                &b.duration,
            ))
    });
    catalog.errors.sort_by(|a, b| {
        (&a.root_id, &a.rel_path, &a.message).cmp(&(&b.root_id, &b.rel_path, &b.message))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::analysis::AnalysisErrorKind;
    use crate::domain::ids::SourceRootId;
    use crate::domain::source::SourceRole;

    fn make_valid_wav_bytes() -> Vec<u8> {
        let sample_frames: u32 = 4_410; // 0.1s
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

    #[test]
    fn build_analysis_catalog_records_valid_files_and_corrupt_errors_without_aborting() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let album = tmp.path().join("My Album");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("01 - Good.wav"), make_valid_wav_bytes()).unwrap();
        std::fs::write(album.join("02 - Corrupt.mp3"), b"broken-bytes").unwrap();
        std::fs::write(album.join("cover.jpg"), b"fake-jpeg").unwrap();

        let roots = vec![SourceRoot {
            id: SourceRootId::new("existing-1").unwrap(),
            role: SourceRole::ExistingLibrary,
            root_path: tmp.path().to_path_buf(),
        }];
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let catalog = build_analysis_catalog(&roots, ts);

        assert_eq!(catalog.audio_files.len(), 1);
        assert_eq!(
            catalog.audio_files[0].rel_path.as_str(),
            "My Album/01 - Good.wav"
        );
        assert_eq!(catalog.album_art.len(), 1);
        assert_eq!(catalog.album_art[0].rel_path.as_str(), "My Album/cover.jpg");
        assert_eq!(catalog.errors.len(), 1);
        assert_eq!(catalog.errors[0].kind, AnalysisErrorKind::AudioProbe);
        assert_eq!(
            catalog.errors[0].rel_path.as_str(),
            "My Album/02 - Corrupt.mp3"
        );
    }

    #[test]
    fn run_analyze_rejects_missing_source_root_with_exit_code_2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let args = AnalyzeArgs {
            takeout: vec![tmp.path().join("does_not_exist")],
            existing_library: Vec::new(),
            target_library: None,
            output: tmp.path().join("analysis.json"),
            report: tmp.path().join("analysis_report.md"),
        };

        let err = run_analyze(&args).expect_err("must fail for missing root");
        assert_eq!(err.exit_code(), EXIT_USAGE_OR_INPUT_ERROR);
    }

    #[test]
    fn run_analyze_allows_nonexistent_optional_target_library() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let takeout = tmp.path().join("Takeout");
        std::fs::create_dir_all(&takeout).unwrap();
        std::fs::write(takeout.join("song.wav"), make_valid_wav_bytes()).unwrap();

        let args = AnalyzeArgs {
            takeout: vec![takeout],
            existing_library: Vec::new(),
            target_library: Some(tmp.path().join("NewUnifiedTarget")),
            output: tmp.path().join("out/analysis.json"),
            report: tmp.path().join("out/analysis_report.md"),
        };

        let catalog = run_analyze(&args).expect("analyze succeeds");
        assert_eq!(catalog.roots.len(), 1);
        assert!(catalog.roots[0].root_path.is_absolute());
        assert_eq!(catalog.audio_files.len(), 1);
        assert!(args.output.is_file());
        assert!(args.report.is_file());
    }

    #[test]
    fn run_analyze_validates_report_path_before_writing_analysis_json() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let takeout = tmp.path().join("Takeout");
        std::fs::create_dir_all(&takeout).unwrap();
        std::fs::write(takeout.join("song.wav"), make_valid_wav_bytes()).unwrap();

        let output_json = tmp.path().join("out/analysis.json");
        let bad_report = takeout.join("report.md"); // Inside protected root!
        let args = AnalyzeArgs {
            takeout: vec![takeout],
            existing_library: Vec::new(),
            target_library: None,
            output: output_json.clone(),
            report: bad_report,
        };

        let err = run_analyze(&args).expect_err("must fail fast on invalid report path");
        assert_eq!(err.exit_code(), EXIT_USAGE_OR_INPUT_ERROR);
        assert!(
            !output_json.exists(),
            "analysis.json must not be written when report path fails validation"
        );
    }

    #[test]
    fn run_analyze_rejects_duplicate_and_overlapping_roots() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let takeout = tmp.path().join("Takeout");
        let nested = takeout.join("nested");
        std::fs::create_dir_all(&nested).unwrap();

        let dup_args = AnalyzeArgs {
            takeout: vec![takeout.clone(), nested],
            existing_library: Vec::new(),
            target_library: None,
            output: tmp.path().join("analysis.json"),
            report: tmp.path().join("report.md"),
        };
        let err = run_analyze(&dup_args).expect_err("must reject overlapping takeout roots");
        assert!(matches!(err, AnalyzeError::OverlappingRoots { .. }));
        assert_eq!(err.exit_code(), EXIT_USAGE_OR_INPUT_ERROR);

        let target_overlap = AnalyzeArgs {
            takeout: vec![takeout.clone()],
            existing_library: Vec::new(),
            target_library: Some(takeout.join("target_inside_source")),
            output: tmp.path().join("analysis.json"),
            report: tmp.path().join("report.md"),
        };
        let err = run_analyze(&target_overlap).expect_err("must reject target overlapping source");
        assert!(matches!(err, AnalyzeError::OverlappingRoots { .. }));
        assert_eq!(err.exit_code(), EXIT_USAGE_OR_INPUT_ERROR);
    }

    #[test]
    fn run_analyze_reports_root_io_error_instead_of_not_found() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let regular_file = tmp.path().join("not_a_dir");
        std::fs::write(&regular_file, b"hello").unwrap();

        // Treating a regular file as a parent directory causes NotADirectory (not NotFound)
        let bad_target = regular_file.join("child");
        let takeout = tmp.path().join("Takeout");
        std::fs::create_dir_all(&takeout).unwrap();

        let args = AnalyzeArgs {
            takeout: vec![takeout],
            existing_library: Vec::new(),
            target_library: Some(bad_target),
            output: tmp.path().join("analysis.json"),
            report: tmp.path().join("report.md"),
        };
        let err = run_analyze(&args).expect_err("must propagate non-NotFound metadata error");
        assert!(matches!(err, AnalyzeError::RootIo { .. }));
        assert_eq!(err.exit_code(), EXIT_RUNTIME_ERROR);
    }

    #[test]
    fn build_analysis_catalog_with_progress_emits_periodic_final_error_and_empty_root_lines() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let empty_root = tmp.path().join("EmptyRoot");
        let batch_root = tmp.path().join("BatchRoot");
        std::fs::create_dir_all(&empty_root).unwrap();
        std::fs::create_dir_all(&batch_root).unwrap();

        // 51 files: files 50 and 51 (final file) are intentionally corrupt so we verify
        // periodic (50/51) and final (51/51) progress updates are never skipped on errors.
        for i in 1..=51u32 {
            let path = batch_root.join(format!("track_{i:02}.wav"));
            if i == 50 || i == 51 {
                std::fs::write(&path, b"corrupt-wav-bytes").unwrap();
            } else {
                std::fs::write(&path, make_valid_wav_bytes()).unwrap();
            }
        }

        let roots = vec![
            SourceRoot {
                id: SourceRootId::new("empty-1").unwrap(),
                role: SourceRole::TakeoutExport,
                root_path: empty_root,
            },
            SourceRoot {
                id: SourceRootId::new("batch-1").unwrap(),
                role: SourceRole::TakeoutExport,
                root_path: batch_root,
            },
        ];

        let mut progress = Vec::new();
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let catalog = build_analysis_catalog_with_progress(&roots, ts, &mut progress);

        assert_eq!(catalog.audio_files.len(), 49);
        assert_eq!(catalog.errors.len(), 2);

        let out = String::from_utf8_lossy(&progress);
        assert!(out.contains("Scanning root 'empty-1'"));
        assert!(!out.contains("Analyzing 'empty-1'"));
        assert!(out.contains("Scanning root 'batch-1'"));
        assert!(out.contains("Analyzing 'batch-1': 50/51 audio file(s)"));
        assert!(out.contains("Analyzing 'batch-1': 51/51 audio file(s)"));
    }
}
