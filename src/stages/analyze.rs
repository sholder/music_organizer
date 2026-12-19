use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use thiserror::Error;

use crate::cli::{AnalyzeArgs, EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR};
use crate::domain::DomainError;
use crate::domain::analysis::{AnalysisCatalog, AnalysisError, AnalysisErrorKind, IgnoredSummary};
use crate::domain::ids::{RelativePath, SourceRootId};
use crate::domain::source::{AlbumArtRecord, AudioFileRecord, SourceRole, SourceRoot};
use crate::domain::target_cache::{CachedTargetArt, CachedTargetAudio, TargetLibraryCache};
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

    #[error("failed to read target cache '{path}': {source}")]
    ReadTargetCache {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("--target-cache path '{path}' must not be the same as --output")]
    TargetCacheMatchesOutput { path: PathBuf },

    #[error(transparent)]
    Domain(#[from] DomainError),

    #[error(transparent)]
    ArtifactWrite(#[from] IoError),
}

impl AnalyzeError {
    /// Maps this error to the CLI exit code defined in `docs/design_doc.md` §3.3.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::SourceRootNotFound { .. }
            | Self::SourceRootNotDirectory { .. }
            | Self::OverlappingRoots { .. }
            | Self::ReadTargetCache { .. }
            | Self::TargetCacheMatchesOutput { .. }
            | Self::Domain(_) => EXIT_USAGE_OR_INPUT_ERROR,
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

/// Configuration controlling Stage 1 target-library cache reuse.
#[derive(Debug, Clone, Copy, Default)]
pub struct TargetCacheOptions<'a> {
    pub prior_cache: Option<&'a TargetLibraryCache>,
    pub verify_target_hashes: bool,
    pub build_cache: bool,
}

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
    build_analysis_catalog_with_cache(roots, created_at, TargetCacheOptions::default(), progress).0
}

/// Performs read-only Stage 1 analysis across `roots`, optionally reusing and
/// rebuilding a [`TargetLibraryCache`] for `SourceRole::ExistingUnifiedTarget`
/// keyed by `(rel_path, size_bytes, mtime)`.
pub fn build_analysis_catalog_with_cache(
    roots: &[SourceRoot],
    created_at: Timestamp,
    cache_opts: TargetCacheOptions<'_>,
    progress: &mut dyn Write,
) -> (AnalysisCatalog, Option<TargetLibraryCache>) {
    let mut catalog = AnalysisCatalog::new(created_at);
    catalog.roots = roots.to_vec();
    let mut output_cache: Option<TargetLibraryCache> = None;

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

        let mut cache_session = (root.role == SourceRole::ExistingUnifiedTarget
            && (cache_opts.build_cache || cache_opts.prior_cache.is_some()))
        .then(|| TargetCacheSession::new(root, created_at, cache_opts, progress));

        let total_audio = scanned.audio_files.len();
        let mut last_progress_at = Instant::now();

        for (idx, audio) in scanned.audio_files.into_iter().enumerate() {
            let stat = cache_session
                .as_ref()
                .and_then(|_| file_stat(&audio.abs_path));

            if let Some(session) = cache_session.as_mut()
                && let Some(record) = session.lookup_audio(&audio.rel_path, stat)
            {
                session.record_audio(record.clone(), stat);
                catalog.audio_files.push(record);
            } else {
                match analyze_audio_file(&root.id, audio) {
                    Ok(record) => {
                        if let Some(session) = cache_session.as_mut() {
                            session.record_audio_miss(record.clone(), stat);
                        }
                        catalog.audio_files.push(record);
                    }
                    Err(err) => {
                        if let Some(session) = cache_session.as_mut() {
                            session.audio_misses += 1;
                        }
                        catalog.errors.push(err);
                    }
                }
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
            let stat = cache_session
                .as_ref()
                .and_then(|_| file_stat(&art.abs_path));

            if let Some(session) = cache_session.as_mut()
                && let Some(record) = session.lookup_art(&art.rel_path, stat)
            {
                session.record_art(record.clone(), stat);
                catalog.album_art.push(record);
                continue;
            }

            let (content_hash, size_bytes) = match hasher::hash_file(&art.abs_path) {
                Ok(pair) => pair,
                Err(err) => {
                    if let Some(session) = cache_session.as_mut() {
                        session.art_misses += 1;
                    }
                    catalog.errors.push(AnalysisError {
                        root_id: root.id.clone(),
                        rel_path: art.rel_path,
                        kind: AnalysisErrorKind::Io,
                        message: format!("failed to hash album art file: {err}"),
                    });
                    continue;
                }
            };

            let record = AlbumArtRecord {
                root_id: root.id.clone(),
                rel_path: art.rel_path,
                album_folder_rel: art.album_folder_rel,
                size_bytes,
                content_hash,
                extension: art.extension,
            };
            if let Some(session) = cache_session.as_mut() {
                session.record_art_miss(record.clone(), stat);
            }
            catalog.album_art.push(record);
        }

        if let Some(session) = cache_session {
            output_cache = Some(session.finish(progress));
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
    (catalog, output_cache)
}

struct TargetCacheSession<'a> {
    root_id: SourceRootId,
    cached_audio: BTreeMap<&'a RelativePath, &'a CachedTargetAudio>,
    cached_art: BTreeMap<&'a RelativePath, &'a CachedTargetArt>,
    updated: TargetLibraryCache,
    audio_hits: usize,
    audio_misses: usize,
    art_hits: usize,
    art_misses: usize,
}

impl<'a> TargetCacheSession<'a> {
    fn new(
        root: &SourceRoot,
        created_at: Timestamp,
        opts: TargetCacheOptions<'a>,
        progress: &mut dyn Write,
    ) -> Self {
        let (cached_audio, cached_art) = if let Some(prior) = opts.prior_cache {
            if opts.verify_target_hashes {
                let _ = writeln!(
                    progress,
                    "Target cache for '{}': --verify-target-hashes set; re-hashing all files",
                    root.id
                );
                let _ = progress.flush();
                (BTreeMap::new(), BTreeMap::new())
            } else if prior.target_root != root.root_path {
                let _ = writeln!(
                    progress,
                    "Target cache root mismatch (cached '{}', current '{}'); rebuilding cache",
                    prior.target_root.display(),
                    root.root_path.display()
                );
                let _ = progress.flush();
                (BTreeMap::new(), BTreeMap::new())
            } else {
                (
                    prior
                        .audio_files
                        .iter()
                        .map(|e| (&e.record.rel_path, e))
                        .collect(),
                    prior
                        .album_art
                        .iter()
                        .map(|e| (&e.record.rel_path, e))
                        .collect(),
                )
            }
        } else {
            (BTreeMap::new(), BTreeMap::new())
        };

        Self {
            root_id: root.id.clone(),
            cached_audio,
            cached_art,
            updated: TargetLibraryCache::new(created_at, root.root_path.clone()),
            audio_hits: 0,
            audio_misses: 0,
            art_hits: 0,
            art_misses: 0,
        }
    }

    fn lookup_audio(
        &self,
        rel_path: &RelativePath,
        stat: Option<(u64, Timestamp)>,
    ) -> Option<AudioFileRecord> {
        let (size_bytes, mtime) = stat?;
        let entry = self.cached_audio.get(rel_path)?;
        if entry.record.size_bytes == size_bytes && entry.mtime == mtime {
            let mut record = entry.record.clone();
            record.root_id = self.root_id.clone();
            Some(record)
        } else {
            None
        }
    }

    fn record_audio(&mut self, record: AudioFileRecord, stat: Option<(u64, Timestamp)>) {
        self.audio_hits += 1;
        if let Some((_, mtime)) = stat {
            self.updated
                .audio_files
                .push(CachedTargetAudio { mtime, record });
        }
    }

    fn record_audio_miss(&mut self, record: AudioFileRecord, stat: Option<(u64, Timestamp)>) {
        self.audio_misses += 1;
        if let Some((_, mtime)) = stat {
            self.updated
                .audio_files
                .push(CachedTargetAudio { mtime, record });
        }
    }

    fn lookup_art(
        &self,
        rel_path: &RelativePath,
        stat: Option<(u64, Timestamp)>,
    ) -> Option<AlbumArtRecord> {
        let (size_bytes, mtime) = stat?;
        let entry = self.cached_art.get(rel_path)?;
        if entry.record.size_bytes == size_bytes && entry.mtime == mtime {
            let mut record = entry.record.clone();
            record.root_id = self.root_id.clone();
            Some(record)
        } else {
            None
        }
    }

    fn record_art(&mut self, record: AlbumArtRecord, stat: Option<(u64, Timestamp)>) {
        self.art_hits += 1;
        if let Some((_, mtime)) = stat {
            self.updated
                .album_art
                .push(CachedTargetArt { mtime, record });
        }
    }

    fn record_art_miss(&mut self, record: AlbumArtRecord, stat: Option<(u64, Timestamp)>) {
        self.art_misses += 1;
        if let Some((_, mtime)) = stat {
            self.updated
                .album_art
                .push(CachedTargetArt { mtime, record });
        }
    }

    fn finish(mut self, progress: &mut dyn Write) -> TargetLibraryCache {
        self.updated
            .audio_files
            .sort_by(|a, b| a.record.rel_path.cmp(&b.record.rel_path));
        self.updated
            .album_art
            .sort_by(|a, b| a.record.rel_path.cmp(&b.record.rel_path));
        let _ = writeln!(
            progress,
            "Target cache for '{}': {} audio reused, {} hashed/probed; {} art reused, {} hashed",
            self.root_id, self.audio_hits, self.audio_misses, self.art_hits, self.art_misses
        );
        let _ = progress.flush();
        self.updated
    }
}

fn file_stat(path: &Path) -> Option<(u64, Timestamp)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let mtime = Timestamp::from_utc(DateTime::<Utc>::from(modified));
    Some((meta.len(), mtime))
}

fn load_target_cache(path: &Path) -> Result<Option<TargetLibraryCache>, AnalyzeError> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(TargetLibraryCache::from_json_str(&raw)?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AnalyzeError::ReadTargetCache {
            path: path.to_path_buf(),
            source,
        }),
    }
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

    // Fail fast on invalid output/report/cache paths before scanning potentially huge libraries.
    let writer = ArtifactWriter::new(protected_roots);
    writer.validate_json_path(&args.output)?;
    writer.validate_markdown_path(&args.report)?;
    if let Some(cache_path) = &args.target_cache {
        writer.validate_json_path(cache_path)?;
        let resolved_output =
            artifact_writer::resolve_for_containment(&args.output).map_err(|source| {
                AnalyzeError::RootIo {
                    path: args.output.clone(),
                    source,
                }
            })?;
        let resolved_cache =
            artifact_writer::resolve_for_containment(cache_path).map_err(|source| {
                AnalyzeError::RootIo {
                    path: cache_path.clone(),
                    source,
                }
            })?;
        if resolved_cache == resolved_output {
            return Err(AnalyzeError::TargetCacheMatchesOutput {
                path: cache_path.clone(),
            });
        }
    }

    let has_existing_target = roots
        .iter()
        .any(|r| r.role == SourceRole::ExistingUnifiedTarget);
    let prior_cache = if has_existing_target && let Some(cache_path) = &args.target_cache {
        load_target_cache(cache_path)?
    } else {
        None
    };

    let (catalog, updated_cache) = {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        if !has_existing_target && args.target_cache.is_some() {
            let _ = writeln!(
                handle,
                "Skipping --target-cache: no existing --target-library directory found"
            );
            let _ = handle.flush();
        }
        build_analysis_catalog_with_cache(
            &roots,
            Timestamp::now(),
            TargetCacheOptions {
                prior_cache: prior_cache.as_ref(),
                verify_target_hashes: args.verify_target_hashes,
                build_cache: has_existing_target && args.target_cache.is_some(),
            },
            &mut handle,
        )
    };
    let markdown = report::render_analysis_report(&catalog);

    writer.write_analysis_catalog(&args.output, &catalog)?;
    writer.write_markdown_report(&args.report, &markdown)?;
    if let (Some(cache_path), Some(new_cache)) = (&args.target_cache, &updated_cache) {
        writer.write_target_cache(cache_path, new_cache)?;
    }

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
            target_cache: None,
            verify_target_hashes: false,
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
            target_cache: None,
            verify_target_hashes: false,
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
            target_cache: None,
            verify_target_hashes: false,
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
            target_cache: None,
            verify_target_hashes: false,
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
            target_cache: None,
            verify_target_hashes: false,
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
            target_cache: None,
            verify_target_hashes: false,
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

    #[test]
    fn target_cache_reuses_unchanged_entries_and_verify_flag_forces_rehash() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target_dir = tmp.path().join("Unified");
        let album_dir = target_dir.join("Artist/Album");
        std::fs::create_dir_all(&album_dir).unwrap();
        std::fs::write(album_dir.join("01 - Song.wav"), make_valid_wav_bytes()).unwrap();
        std::fs::write(album_dir.join("cover.jpg"), b"fake-jpeg").unwrap();

        let canonical_target = fs::canonicalize(&target_dir).unwrap();
        let roots = vec![SourceRoot {
            id: SourceRootId::new("target").unwrap(),
            role: SourceRole::ExistingUnifiedTarget,
            root_path: canonical_target.clone(),
        }];
        let ts = Timestamp::parse_rfc3339("2026-12-19T12:00:00Z").unwrap();

        // 1. Initial run builds the cache from scratch
        let mut progress1 = Vec::new();
        let (catalog1, cache1) = build_analysis_catalog_with_cache(
            &roots,
            ts,
            TargetCacheOptions {
                prior_cache: None,
                verify_target_hashes: false,
                build_cache: true,
            },
            &mut progress1,
        );
        let mut cache1 = cache1.expect("cache built for target root");
        assert_eq!(cache1.audio_files.len(), 1);
        assert_eq!(cache1.album_art.len(), 1);
        let real_audio_hash = catalog1.audio_files[0].content_hash;
        let real_art_hash = catalog1.album_art[0].content_hash;
        assert!(
            String::from_utf8_lossy(&progress1)
                .contains("0 audio reused, 1 hashed/probed; 0 art reused, 1 hashed")
        );

        // 2. Replace cached hashes with sentinels to prove unchanged files skip re-hashing
        let sentinel_audio_hash =
            crate::domain::ids::ContentHash::from_blake3(blake3::hash(b"sentinel-audio"));
        let sentinel_art_hash =
            crate::domain::ids::ContentHash::from_blake3(blake3::hash(b"sentinel-art"));
        cache1.audio_files[0].record.content_hash = sentinel_audio_hash;
        cache1.album_art[0].record.content_hash = sentinel_art_hash;

        let mut progress2 = Vec::new();
        let (catalog2, _) = build_analysis_catalog_with_cache(
            &roots,
            ts,
            TargetCacheOptions {
                prior_cache: Some(&cache1),
                verify_target_hashes: false,
                build_cache: true,
            },
            &mut progress2,
        );
        assert_eq!(catalog2.audio_files[0].content_hash, sentinel_audio_hash);
        assert_eq!(catalog2.album_art[0].content_hash, sentinel_art_hash);
        assert!(
            String::from_utf8_lossy(&progress2)
                .contains("1 audio reused, 0 hashed/probed; 1 art reused, 0 hashed")
        );

        // 3. verify_target_hashes forces full re-hashing, replacing the sentinels
        let mut progress3 = Vec::new();
        let (catalog3, cache3) = build_analysis_catalog_with_cache(
            &roots,
            ts,
            TargetCacheOptions {
                prior_cache: Some(&cache1),
                verify_target_hashes: true,
                build_cache: true,
            },
            &mut progress3,
        );
        assert_eq!(catalog3.audio_files[0].content_hash, real_audio_hash);
        assert_eq!(catalog3.album_art[0].content_hash, real_art_hash);
        assert_eq!(
            cache3.unwrap().audio_files[0].record.content_hash,
            real_audio_hash
        );
        assert!(
            String::from_utf8_lossy(&progress3)
                .contains("0 audio reused, 1 hashed/probed; 0 art reused, 1 hashed")
        );

        // 4. Mismatched target_root in cache triggers rebuild instead of reusing sentinels
        let mut wrong_root_cache = cache1;
        wrong_root_cache.target_root = tmp.path().join("OtherTarget");
        let mut progress4 = Vec::new();
        let (catalog4, _) = build_analysis_catalog_with_cache(
            &roots,
            ts,
            TargetCacheOptions {
                prior_cache: Some(&wrong_root_cache),
                verify_target_hashes: false,
                build_cache: true,
            },
            &mut progress4,
        );
        assert_eq!(catalog4.audio_files[0].content_hash, real_audio_hash);
        assert!(String::from_utf8_lossy(&progress4).contains("Target cache root mismatch"));
    }

    #[test]
    fn run_analyze_rejects_target_cache_matching_output_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let takeout = tmp.path().join("Takeout");
        std::fs::create_dir_all(&takeout).unwrap();
        let same_json = tmp.path().join("analysis.json");

        let args = AnalyzeArgs {
            takeout: vec![takeout],
            existing_library: Vec::new(),
            target_library: None,
            target_cache: Some(same_json.clone()),
            verify_target_hashes: false,
            output: same_json,
            report: tmp.path().join("analysis_report.md"),
        };

        let err = run_analyze(&args).expect_err("must reject aliasing --target-cache and --output");
        assert!(matches!(err, AnalyzeError::TargetCacheMatchesOutput { .. }));
        assert_eq!(err.exit_code(), EXIT_USAGE_OR_INPUT_ERROR);
    }
}
