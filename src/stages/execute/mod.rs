mod writer;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::cli::{EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, ExecuteArgs};
use crate::domain::DomainError;
use crate::domain::execution::{
    ExecutionEvent, ExecutionItemKind, ExecutionOutcome, ExecutionSummary, ExecutionTimings,
};
use crate::domain::ids::{ContentHash, RelativePath};
use crate::domain::plan::{
    CopyKind, CopyOperation, MigrationPlan, PLAN_SCHEMA_VERSION, PlannedPlaylist,
};
use crate::domain::source::SourceRole;
use crate::domain::time::Timestamp;
use crate::inference;
use crate::io::IoError;
use crate::io::artifact_writer::{self, ArtifactWriter, ExecutionLogWriter};
use crate::io::disk_space::{self, DiskSpaceProvider, SystemDiskSpace};
use crate::io::hasher;
use crate::report;
use crate::sanitize::CaseFoldedPath;

use self::writer::{LibraryWriteError, LibraryWriter};

const PREFLIGHT_PROGRESS_INTERVAL: usize = 25;
const PROGRESS_TIME_INTERVAL: Duration = Duration::from_secs(2);

/// Single issue identified during Stage 3 read-only pre-flight checks.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PreFlightIssue {
    #[error("target root '{path}' exists but is not a directory")]
    TargetRootNotDirectory { path: PathBuf },

    #[error("target root or existing ancestor '{path}' is read-only")]
    TargetRootReadOnly { path: PathBuf },

    #[error("failed to inspect target root '{path}': {reason}")]
    TargetRootUnreadable { path: PathBuf, reason: String },

    #[error("duplicate planned destination path '{target_rel_path}'")]
    DuplicateTargetPath { target_rel_path: RelativePath },

    #[error("destination '{target_rel_path}' ('{path}') is a symlink or non-regular file")]
    DestinationNotRegularFile {
        target_rel_path: RelativePath,
        path: PathBuf,
    },

    #[error("failed to inspect destination '{target_rel_path}' ('{path}'): {reason}")]
    DestinationUnreadable {
        target_rel_path: RelativePath,
        path: PathBuf,
        reason: String,
    },

    #[error(
        "destination conflict at '{target_rel_path}': existing file hash {actual_hash} differs from planned hash {expected_hash}"
    )]
    DestinationHashConflict {
        target_rel_path: RelativePath,
        expected_hash: ContentHash,
        actual_hash: ContentHash,
    },

    #[error(
        "source file missing or unreadable for '{target_rel_path}' ('{source_path}'): {reason}"
    )]
    SourceMissingOrUnreadable {
        target_rel_path: RelativePath,
        source_path: PathBuf,
        reason: String,
    },

    #[error(
        "source size mismatch for '{target_rel_path}' ('{source_path}'): planned {expected_bytes} byte(s), found {actual_bytes} byte(s)"
    )]
    SourceSizeMismatch {
        target_rel_path: RelativePath,
        source_path: PathBuf,
        expected_bytes: u64,
        actual_bytes: u64,
    },

    #[error(
        "source hash drift for '{target_rel_path}' ('{source_path}'): planned {expected_hash}, found {actual_hash}"
    )]
    SourceHashDrift {
        target_rel_path: RelativePath,
        source_path: PathBuf,
        expected_hash: ContentHash,
        actual_hash: ContentHash,
    },

    #[error(
        "insufficient disk space on target volume: need {required_bytes} byte(s) ({remaining_copy_bytes} copy + {margin_bytes} safety margin), only {available_bytes} byte(s) available"
    )]
    InsufficientDiskSpace {
        available_bytes: u64,
        required_bytes: u64,
        remaining_copy_bytes: u64,
        margin_bytes: u64,
    },

    #[error("failed to query available disk space for '{target_root}': {reason}")]
    DiskSpaceCheckFailed {
        target_root: PathBuf,
        reason: String,
    },

    #[error("planned playlist '{target_rel_path}' does not have a '.m3u8' extension")]
    InvalidPlaylistExtension { target_rel_path: RelativePath },

    #[error(
        "playlist '{playlist_rel_path}' contains entry path with control line breaks: '{entry_rel_path}'"
    )]
    InvalidPlaylistEntryPath {
        playlist_rel_path: RelativePath,
        entry_rel_path: RelativePath,
    },

    #[error(
        "plan contains {upgrade_count} quality upgrade replacement(s); pass --archive-replaced <DIR> to archive superseded files safely"
    )]
    ArchiveReplacedRequired { upgrade_count: usize },

    #[error("archive directory '{archive_root}' overlaps target or source root '{other_root}'")]
    ArchiveOverlapsRoot {
        archive_root: PathBuf,
        other_root: PathBuf,
    },

    #[error(
        "superseded target file '{target_rel_path}' failed verification: expected {expected_hash} ({expected_bytes} bytes), found {actual_hash} ({actual_bytes} bytes)"
    )]
    SupersededTargetMismatch {
        target_rel_path: RelativePath,
        expected_hash: ContentHash,
        actual_hash: ContentHash,
        expected_bytes: u64,
        actual_bytes: u64,
    },

    #[error("superseded target file '{target_rel_path}' is missing or unreadable: {reason}")]
    SupersededTargetMissingOrUnreadable {
        target_rel_path: RelativePath,
        reason: String,
    },
}

/// Structured errors returned by Stage 3 (`execute`).
#[derive(Debug, Error)]
pub enum ExecuteError {
    #[error("failed to read input file '{path}': {source}")]
    ReadInput {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("target root '{target_root}' overlaps read-only source root '{source_root}'")]
    TargetOverlapsSourceRoot {
        target_root: PathBuf,
        source_root: PathBuf,
    },

    #[error("pre-flight verification failed with {} issue(s):\n{}", issues.len(), format_preflight_issues(issues))]
    PreFlightFailed { issues: Vec<PreFlightIssue> },

    #[error(transparent)]
    Domain(#[from] DomainError),

    #[error(transparent)]
    ArtifactWrite(#[from] IoError),
}

impl ExecuteError {
    /// Maps this error to the CLI exit code defined in `docs/design_doc.md` §3.3.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::ReadInput { .. } | Self::TargetOverlapsSourceRoot { .. } | Self::Domain(_) => {
                EXIT_USAGE_OR_INPUT_ERROR
            }
            Self::ArtifactWrite(
                IoError::InvalidArtifactExtension { .. }
                | IoError::ArtifactInsideSourceRoot { .. }
                | IoError::OverridesAlreadyExists { .. }
                | IoError::Domain(_),
            ) => EXIT_USAGE_OR_INPUT_ERROR,
            Self::PreFlightFailed { .. } | Self::ArtifactWrite(IoError::Fs { .. }) => {
                EXIT_RUNTIME_ERROR
            }
        }
    }
}

/// Output of the Stage 3 read-only pre-flight verification pass.
#[derive(Debug, Clone)]
pub struct PreFlightSummary {
    pub pending_copies: Vec<CopyOperation>,
    pub already_present: Vec<CopyOperation>,
    pub already_replaced: Vec<RelativePath>,
    pub rendered_playlists: Vec<(RelativePath, String)>,
    pub remaining_copy_bytes: u64,
    pub margin_bytes: u64,
    pub required_bytes: u64,
    pub available_bytes: u64,
}

/// Final outcome returned by [`run_execute`] and [`execute_plan`].
#[derive(Debug, Clone)]
pub struct ExecutionResult {
    pub generated_at: Timestamp,
    pub plan_created_at: Timestamp,
    pub target_root: PathBuf,
    pub summary: ExecutionSummary,
    pub events: Vec<ExecutionEvent>,
    pub preflight_required_bytes: u64,
    pub preflight_available_bytes: u64,
    pub timings: ExecutionTimings,
}

/// Renders a UTF-8 (no BOM) `.m3u8` playlist with `#EXTM3U`, `#EXTINF`, and
/// forward-slash relative track paths from the playlist's directory.
pub fn render_m3u8(playlist: &PlannedPlaylist) -> String {
    let mut out = String::from("#EXTM3U\n");
    let depth = playlist
        .target_rel_path
        .parent()
        .map(|p| p.components().count())
        .unwrap_or(0);
    let rel_prefix = "../".repeat(depth);

    for entry in &playlist.matched_entries {
        let duration_secs: i64 = entry
            .duration
            .map(|d| i64::try_from(d.as_secs_rounded()).unwrap_or(i64::MAX))
            .unwrap_or(-1);

        let artist = clean_extinf_text(entry.display_artist.as_deref());
        let title = clean_extinf_text(entry.display_title.as_deref());
        let label = match (artist, title) {
            (Some(a), Some(t)) => format!("{a} - {t}"),
            (None, Some(t)) => t,
            (Some(a), None) => {
                let fallback = fallback_track_label(&entry.target_rel_path);
                format!("{a} - {fallback}")
            }
            (None, None) => fallback_track_label(&entry.target_rel_path),
        };

        let _ = writeln!(out, "#EXTINF:{duration_secs},{label}");
        let _ = writeln!(out, "{rel_prefix}{}", entry.target_rel_path.as_str());
    }

    out
}

/// Runs all Stage 3 pre-flight checks strictly read-only (zero writes).
///
/// Collects every detected issue before failing so the user sees all conflicts,
/// drifted sources, and space deficits in a single pass.
pub fn run_preflight(
    plan: &MigrationPlan,
    space_margin_mb: u64,
    disk_space: &dyn DiskSpaceProvider,
) -> Result<PreFlightSummary, ExecuteError> {
    let mut sink = io::sink();
    run_preflight_with_progress(plan, space_margin_mb, disk_space, &mut sink)
}

/// Runs all Stage 3 pre-flight checks strictly read-only (zero writes), streaming
/// periodic verification progress and elapsed time to `progress`.
pub fn run_preflight_with_progress(
    plan: &MigrationPlan,
    space_margin_mb: u64,
    disk_space: &dyn DiskSpaceProvider,
    progress: &mut dyn Write,
) -> Result<PreFlightSummary, ExecuteError> {
    run_preflight_with_archive(plan, space_margin_mb, None, disk_space, progress)
}

fn run_preflight_with_archive(
    plan: &MigrationPlan,
    space_margin_mb: u64,
    archive_replaced: Option<&Path>,
    disk_space: &dyn DiskSpaceProvider,
    progress: &mut dyn Write,
) -> Result<PreFlightSummary, ExecuteError> {
    let preflight_start = Instant::now();
    if plan.schema_version != PLAN_SCHEMA_VERSION {
        return Err(ExecuteError::Domain(
            DomainError::UnsupportedSchemaVersion {
                artifact: "plan.json",
                expected: PLAN_SCHEMA_VERSION,
                found: plan.schema_version,
            },
        ));
    }

    let protected_source_roots = collect_protected_source_roots(plan);
    let resolved_target_root = validate_target_against_sources(plan, &protected_source_roots)?;

    let mut issues: Vec<PreFlightIssue> = Vec::new();
    let mut target_root_valid = true;

    // 1. Check resolved target_root (or nearest existing ancestor) is a writable directory.
    //    Checking `&resolved_target_root` keeps writability, destination inspection, disk-space
    //    queries, and LibraryWriter aligned on the exact same filesystem volume (even through
    //    symlinks or `..` segments).
    match fs::metadata(&resolved_target_root) {
        Ok(meta) if !meta.is_dir() => {
            issues.push(PreFlightIssue::TargetRootNotDirectory {
                path: resolved_target_root.clone(),
            });
            target_root_valid = false;
        }
        Ok(meta) => {
            check_dir_writable_best_effort(&resolved_target_root, &meta, &mut issues);
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match disk_space::find_existing_ancestor_dir(&resolved_target_root) {
                Ok(ancestor) => match fs::metadata(&ancestor) {
                    Ok(meta) => {
                        check_dir_writable_best_effort(&ancestor, &meta, &mut issues);
                    }
                    Err(source) => {
                        issues.push(PreFlightIssue::TargetRootUnreadable {
                            path: ancestor,
                            reason: source.to_string(),
                        });
                        target_root_valid = false;
                    }
                },
                Err(IoError::Fs { path, source })
                    if source.kind() == io::ErrorKind::NotADirectory =>
                {
                    issues.push(PreFlightIssue::TargetRootNotDirectory { path });
                    target_root_valid = false;
                }
                Err(err) => {
                    issues.push(PreFlightIssue::TargetRootUnreadable {
                        path: resolved_target_root.clone(),
                        reason: err.to_string(),
                    });
                    target_root_valid = false;
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotADirectory => {
            issues.push(PreFlightIssue::TargetRootNotDirectory {
                path: resolved_target_root.clone(),
            });
            target_root_valid = false;
        }
        Err(source) => {
            issues.push(PreFlightIssue::TargetRootUnreadable {
                path: resolved_target_root.clone(),
                reason: source.to_string(),
            });
            target_root_valid = false;
        }
    }

    // Short-circuit before hashing the entire source library or emitting duplicate disk-space
    // errors when target_root itself is not a valid directory or has no valid directory ancestor.
    if !target_root_valid {
        return Err(ExecuteError::PreFlightFailed { issues });
    }

    // 2. Inspect planned copy operations (duplicates, destination state, source integrity).
    let total_ops = plan.copy_operations.len();
    let total_planned_bytes: u64 = plan
        .copy_operations
        .iter()
        .map(|op| op.source_size_bytes)
        .fold(0u64, u64::saturating_add);
    let _ = writeln!(
        progress,
        "Pre-flight: verifying {total_ops} planned file(s) ({}) and {} playlist(s)...",
        report::format_bytes(total_planned_bytes),
        plan.playlists.len()
    );
    let _ = progress.flush();

    let mut seen_targets: BTreeSet<CaseFoldedPath> = BTreeSet::new();
    let mut pending_copies: Vec<CopyOperation> = Vec::new();
    let mut already_present: Vec<CopyOperation> = Vec::new();
    let mut verified_bytes: u64 = 0;
    let mut last_progress_at = Instant::now();

    for (idx, op) in plan.copy_operations.iter().enumerate() {
        let folded = CaseFoldedPath::from_relative_path(&op.target_rel_path);
        if !seen_targets.insert(folded) {
            issues.push(PreFlightIssue::DuplicateTargetPath {
                target_rel_path: op.target_rel_path.clone(),
            });
        } else if let Err(issue) =
            check_destination_ancestors(&resolved_target_root, &op.target_rel_path)
        {
            issues.push(issue);
        } else {
            let dest_path = resolved_target_root.join(op.target_rel_path.to_path_buf());
            match fs::symlink_metadata(&dest_path) {
                Ok(meta) if meta.file_type().is_file() => match hasher::hash_file(&dest_path) {
                    Ok((actual_hash, actual_size))
                        if actual_hash == op.source_hash && actual_size == op.source_size_bytes =>
                    {
                        already_present.push(op.clone());
                    }
                    Ok((actual_hash, _)) => {
                        issues.push(PreFlightIssue::DestinationHashConflict {
                            target_rel_path: op.target_rel_path.clone(),
                            expected_hash: op.source_hash,
                            actual_hash,
                        });
                    }
                    Err(source) => {
                        issues.push(PreFlightIssue::DestinationUnreadable {
                            target_rel_path: op.target_rel_path.clone(),
                            path: dest_path,
                            reason: source.to_string(),
                        });
                    }
                },
                Ok(_) => {
                    issues.push(PreFlightIssue::DestinationNotRegularFile {
                        target_rel_path: op.target_rel_path.clone(),
                        path: dest_path,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    // Destination does not exist yet: verify source exists, size & hash match plan.
                    verify_pending_source(op, &mut issues);
                    pending_copies.push(op.clone());
                }
                Err(err) if err.kind() == io::ErrorKind::NotADirectory => {
                    issues.push(PreFlightIssue::DestinationNotRegularFile {
                        target_rel_path: op.target_rel_path.clone(),
                        path: dest_path,
                    });
                }
                Err(source) => {
                    issues.push(PreFlightIssue::DestinationUnreadable {
                        target_rel_path: op.target_rel_path.clone(),
                        path: dest_path,
                        reason: source.to_string(),
                    });
                }
            }
        }

        verified_bytes = verified_bytes.saturating_add(op.source_size_bytes);
        let done = idx + 1;
        if done == total_ops
            || done.is_multiple_of(PREFLIGHT_PROGRESS_INTERVAL)
            || last_progress_at.elapsed() >= PROGRESS_TIME_INTERVAL
        {
            let _ = writeln!(
                progress,
                "Pre-flight: verified {done}/{total_ops} file(s) ({} / {}) [{}]",
                report::format_bytes(verified_bytes),
                report::format_bytes(total_planned_bytes),
                report::format_duration(preflight_start.elapsed())
            );
            let _ = progress.flush();
            last_progress_at = Instant::now();
        }
    }

    // 3. Inspect planned quality-upgrade replacements (requires --archive-replaced).
    let mut replace_bytes: u64 = 0;
    let mut already_replaced: Vec<RelativePath> = Vec::new();
    let mut archive_root_to_check: Option<PathBuf> = None;
    if !plan.replace_operations.is_empty() {
        let Some(archive_root) = archive_replaced else {
            issues.push(PreFlightIssue::ArchiveReplacedRequired {
                upgrade_count: plan.replace_operations.len(),
            });
            return Err(ExecuteError::PreFlightFailed { issues });
        };
        match artifact_writer::resolve_for_containment(archive_root) {
            Ok(resolved_archive) => {
                if resolved_archive.starts_with(&resolved_target_root)
                    || resolved_target_root.starts_with(&resolved_archive)
                {
                    issues.push(PreFlightIssue::ArchiveOverlapsRoot {
                        archive_root: archive_root.to_path_buf(),
                        other_root: resolved_target_root.clone(),
                    });
                }
                for protected in &protected_source_roots {
                    if let Ok(resolved_src) = artifact_writer::resolve_for_containment(protected)
                        && (resolved_archive.starts_with(&resolved_src)
                            || resolved_src.starts_with(&resolved_archive))
                    {
                        issues.push(PreFlightIssue::ArchiveOverlapsRoot {
                            archive_root: archive_root.to_path_buf(),
                            other_root: protected.clone(),
                        });
                    }
                }
                // Check archive_root (or nearest existing ancestor) is a writable directory.
                match fs::metadata(&resolved_archive) {
                    Ok(meta) if !meta.is_dir() => {
                        issues.push(PreFlightIssue::TargetRootNotDirectory {
                            path: resolved_archive.clone(),
                        });
                    }
                    Ok(meta) => {
                        check_dir_writable_best_effort(&resolved_archive, &meta, &mut issues);
                        archive_root_to_check = Some(resolved_archive);
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        match disk_space::find_existing_ancestor_dir(&resolved_archive) {
                            Ok(ancestor) => match fs::metadata(&ancestor) {
                                Ok(meta) => {
                                    check_dir_writable_best_effort(&ancestor, &meta, &mut issues);
                                    archive_root_to_check = Some(resolved_archive);
                                }
                                Err(source) => {
                                    issues.push(PreFlightIssue::TargetRootUnreadable {
                                        path: ancestor,
                                        reason: source.to_string(),
                                    });
                                }
                            },
                            Err(IoError::Fs { path, source })
                                if source.kind() == io::ErrorKind::NotADirectory =>
                            {
                                issues.push(PreFlightIssue::TargetRootNotDirectory { path });
                            }
                            Err(err) => {
                                issues.push(PreFlightIssue::TargetRootUnreadable {
                                    path: resolved_archive,
                                    reason: err.to_string(),
                                });
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotADirectory => {
                        issues.push(PreFlightIssue::TargetRootNotDirectory {
                            path: resolved_archive,
                        });
                    }
                    Err(source) => {
                        issues.push(PreFlightIssue::TargetRootUnreadable {
                            path: resolved_archive,
                            reason: source.to_string(),
                        });
                    }
                }
            }
            Err(source) => {
                issues.push(PreFlightIssue::TargetRootUnreadable {
                    path: archive_root.to_path_buf(),
                    reason: source.to_string(),
                });
            }
        }

        let total_replaces = plan.replace_operations.len();
        let mut last_replace_progress = Instant::now();
        for (idx, rep) in plan.replace_operations.iter().enumerate() {
            let folded = CaseFoldedPath::from_relative_path(&rep.target_rel_path);
            if !seen_targets.insert(folded.clone()) {
                issues.push(PreFlightIssue::DuplicateTargetPath {
                    target_rel_path: rep.target_rel_path.clone(),
                });
                continue;
            }
            for old in &rep.replaced_files {
                let old_folded = CaseFoldedPath::from_relative_path(&old.target_rel_path);
                if old_folded != folded && !seen_targets.insert(old_folded) {
                    issues.push(PreFlightIssue::DuplicateTargetPath {
                        target_rel_path: old.target_rel_path.clone(),
                    });
                }
            }
            if let Err(issue) =
                check_destination_ancestors(&resolved_target_root, &rep.target_rel_path)
            {
                issues.push(issue);
                continue;
            }

            // Idempotency check: if the upgraded target already matches the new source hash/size
            // AND all distinct-path superseded files are already gone, skip as already applied.
            let dest_path = resolved_target_root.join(rep.target_rel_path.to_path_buf());
            let new_already_installed = match fs::symlink_metadata(&dest_path) {
                Ok(meta) if meta.file_type().is_file() => {
                    matches!(
                        hasher::hash_file(&dest_path),
                        Ok((h, s)) if h == rep.source_hash && s == rep.source_size_bytes
                    )
                }
                _ => false,
            };
            let distinct_old_all_absent = rep.replaced_files.iter().all(|old| {
                if CaseFoldedPath::from_relative_path(&old.target_rel_path) == folded {
                    return true;
                }
                let old_path = resolved_target_root.join(old.target_rel_path.to_path_buf());
                matches!(
                    fs::symlink_metadata(&old_path),
                    Err(err) if err.kind() == io::ErrorKind::NotFound
                )
            });

            if new_already_installed && distinct_old_all_absent {
                already_replaced.push(rep.target_rel_path.clone());
            } else {
                verify_pending_source(
                    &CopyOperation {
                        kind: rep.kind,
                        source_path: rep.source_path.clone(),
                        source_size_bytes: rep.source_size_bytes,
                        source_hash: rep.source_hash,
                        target_rel_path: rep.target_rel_path.clone(),
                    },
                    &mut issues,
                );
                let mut old_bytes: u64 = 0;
                for old in &rep.replaced_files {
                    let old_path = resolved_target_root.join(old.target_rel_path.to_path_buf());
                    match fs::symlink_metadata(&old_path) {
                        Ok(meta) if meta.file_type().is_file() => {
                            match hasher::hash_file(&old_path) {
                                Ok((actual_hash, actual_bytes))
                                    if actual_hash == old.expected_hash
                                        && actual_bytes == old.expected_size_bytes =>
                                {
                                    old_bytes = old_bytes.saturating_add(old.expected_size_bytes);
                                }
                                Ok((actual_hash, actual_bytes)) => {
                                    issues.push(PreFlightIssue::SupersededTargetMismatch {
                                        target_rel_path: old.target_rel_path.clone(),
                                        expected_hash: old.expected_hash,
                                        actual_hash,
                                        expected_bytes: old.expected_size_bytes,
                                        actual_bytes,
                                    });
                                }
                                Err(source) => {
                                    issues.push(
                                        PreFlightIssue::SupersededTargetMissingOrUnreadable {
                                            target_rel_path: old.target_rel_path.clone(),
                                            reason: source.to_string(),
                                        },
                                    );
                                }
                            }
                        }
                        Ok(_) => {
                            issues.push(PreFlightIssue::DestinationNotRegularFile {
                                target_rel_path: old.target_rel_path.clone(),
                                path: old_path,
                            });
                        }
                        Err(source) => {
                            issues.push(PreFlightIssue::SupersededTargetMissingOrUnreadable {
                                target_rel_path: old.target_rel_path.clone(),
                                reason: source.to_string(),
                            });
                        }
                    }
                }
                replace_bytes = replace_bytes
                    .saturating_add(rep.source_size_bytes)
                    .saturating_add(old_bytes);
            }

            let done = idx + 1;
            if done == total_replaces
                || done.is_multiple_of(PREFLIGHT_PROGRESS_INTERVAL)
                || last_replace_progress.elapsed() >= PROGRESS_TIME_INTERVAL
            {
                let _ = writeln!(
                    progress,
                    "Pre-flight: verified {done}/{total_replaces} quality upgrade(s) [{}]",
                    report::format_duration(preflight_start.elapsed())
                );
                let _ = progress.flush();
                last_replace_progress = Instant::now();
            }
        }
        // Sanity check archive volume free space separately when available (best-effort).
        if let Some(ref archive_dir) = archive_root_to_check
            && let Ok(avail) = disk_space.available_bytes(archive_dir)
        {
            let archive_needed = plan
                .replace_operations
                .iter()
                .filter(|r| !already_replaced.contains(&r.target_rel_path))
                .flat_map(|r| r.replaced_files.iter())
                .map(|o| o.expected_size_bytes)
                .fold(0u64, u64::saturating_add)
                .saturating_add(space_margin_mb.saturating_mul(1024 * 1024));
            if avail < archive_needed {
                issues.push(PreFlightIssue::InsufficientDiskSpace {
                    available_bytes: avail,
                    required_bytes: archive_needed,
                    remaining_copy_bytes: archive_needed
                        .saturating_sub(space_margin_mb.saturating_mul(1024 * 1024)),
                    margin_bytes: space_margin_mb.saturating_mul(1024 * 1024),
                });
            }
        }
    }

    // 4. Inspect planned playlists & pre-render UTF-8 `.m3u8` payloads.
    let mut rendered_playlists: Vec<(RelativePath, String)> =
        Vec::with_capacity(plan.playlists.len());
    let mut playlist_bytes: u64 = 0;

    for playlist in &plan.playlists {
        let is_m3u8 = playlist
            .target_rel_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u8"));
        if !is_m3u8 {
            issues.push(PreFlightIssue::InvalidPlaylistExtension {
                target_rel_path: playlist.target_rel_path.clone(),
            });
            continue;
        }

        let folded = CaseFoldedPath::from_relative_path(&playlist.target_rel_path);
        if !seen_targets.insert(folded) {
            issues.push(PreFlightIssue::DuplicateTargetPath {
                target_rel_path: playlist.target_rel_path.clone(),
            });
            continue;
        }

        let mut has_bad_entry_path = false;
        for entry in &playlist.matched_entries {
            if entry.target_rel_path.as_str().contains(['\r', '\n']) {
                issues.push(PreFlightIssue::InvalidPlaylistEntryPath {
                    playlist_rel_path: playlist.target_rel_path.clone(),
                    entry_rel_path: entry.target_rel_path.clone(),
                });
                has_bad_entry_path = true;
            }
        }
        if has_bad_entry_path {
            continue;
        }

        if let Err(issue) =
            check_destination_ancestors(&resolved_target_root, &playlist.target_rel_path)
        {
            issues.push(issue);
            continue;
        }

        let dest_path = resolved_target_root.join(playlist.target_rel_path.to_path_buf());
        match fs::symlink_metadata(&dest_path) {
            Ok(meta) if !meta.file_type().is_file() => {
                issues.push(PreFlightIssue::DestinationNotRegularFile {
                    target_rel_path: playlist.target_rel_path.clone(),
                    path: dest_path,
                });
                continue;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) if err.kind() == io::ErrorKind::NotADirectory => {
                issues.push(PreFlightIssue::DestinationNotRegularFile {
                    target_rel_path: playlist.target_rel_path.clone(),
                    path: dest_path,
                });
                continue;
            }
            Err(source) => {
                issues.push(PreFlightIssue::DestinationUnreadable {
                    target_rel_path: playlist.target_rel_path.clone(),
                    path: dest_path,
                    reason: source.to_string(),
                });
                continue;
            }
        }

        let content = render_m3u8(playlist);
        playlist_bytes = playlist_bytes.saturating_add(content.len() as u64);
        rendered_playlists.push((playlist.target_rel_path.clone(), content));
    }

    // 5. Verify destination volume free space against remaining bytes + safety margin.
    let copy_bytes: u64 = pending_copies
        .iter()
        .map(|op| op.source_size_bytes)
        .fold(0u64, u64::saturating_add);
    let remaining_copy_bytes = copy_bytes
        .saturating_add(replace_bytes)
        .saturating_add(playlist_bytes);
    let margin_bytes = space_margin_mb.saturating_mul(1024 * 1024);
    let required_bytes = remaining_copy_bytes.saturating_add(margin_bytes);

    let available_bytes = match disk_space.available_bytes(&resolved_target_root) {
        Ok(avail) => {
            if avail < required_bytes {
                issues.push(PreFlightIssue::InsufficientDiskSpace {
                    available_bytes: avail,
                    required_bytes,
                    remaining_copy_bytes,
                    margin_bytes,
                });
            }
            avail
        }
        Err(err) => {
            issues.push(PreFlightIssue::DiskSpaceCheckFailed {
                target_root: resolved_target_root.clone(),
                reason: err.to_string(),
            });
            0
        }
    };

    if !issues.is_empty() {
        return Err(ExecuteError::PreFlightFailed { issues });
    }

    let _ = writeln!(
        progress,
        "Pre-flight complete in {}: {} to copy ({}), {} already verified, {} playlist(s), {} available.",
        report::format_duration(preflight_start.elapsed()),
        pending_copies.len(),
        report::format_bytes(remaining_copy_bytes),
        already_present.len(),
        rendered_playlists.len(),
        report::format_bytes(available_bytes),
    );
    let _ = progress.flush();

    Ok(PreFlightSummary {
        pending_copies,
        already_present,
        already_replaced,
        rendered_playlists,
        remaining_copy_bytes,
        margin_bytes,
        required_bytes,
        available_bytes,
    })
}

/// Runs Stage 3 (`execute`) from validated CLI arguments against the real filesystem.
pub fn run_execute(args: &ExecuteArgs) -> Result<ExecutionResult, ExecuteError> {
    let raw_plan = fs::read_to_string(&args.plan).map_err(|source| ExecuteError::ReadInput {
        path: args.plan.clone(),
        source,
    })?;
    let plan = MigrationPlan::from_json_str(&raw_plan)?;

    let stdout = io::stdout();
    let mut handle = stdout.lock();
    execute_plan(&plan, args, &SystemDiskSpace, &mut handle)
}

/// Testable Stage 3 executor accepting an injected [`DiskSpaceProvider`] and `stdout` sink.
pub fn execute_plan(
    plan: &MigrationPlan,
    args: &ExecuteArgs,
    disk_space: &dyn DiskSpaceProvider,
    stdout: &mut dyn Write,
) -> Result<ExecutionResult, ExecuteError> {
    let protected_source_roots = collect_protected_source_roots(plan);
    let resolved_target_root = validate_target_against_sources(plan, &protected_source_roots)?;

    // Protect all read-only source roots AND the unified target library from artifact writes.
    let mut artifact_protected_roots = protected_source_roots.clone();
    artifact_protected_roots.push(resolved_target_root);
    let artifact_writer = ArtifactWriter::new(artifact_protected_roots);

    // Fail fast on artifact paths before pre-flight or any filesystem writes.
    artifact_writer.validate_jsonl_path(&args.log)?;
    artifact_writer.validate_markdown_path(&args.report)?;

    // Phase 1: Zero-write pre-flight verification.
    let total_start = Instant::now();
    let preflight = run_preflight_with_archive(
        plan,
        args.space_margin_mb,
        args.archive_replaced.as_deref(),
        disk_space,
        stdout,
    )?;
    let preflight_elapsed = total_start.elapsed();

    let generated_at = Timestamp::now();

    if args.dry_run {
        let timings = ExecutionTimings {
            preflight: preflight_elapsed,
            copy_files: Duration::ZERO,
            write_playlists: Duration::ZERO,
            total: total_start.elapsed(),
        };
        let summary = ExecutionSummary {
            copied_count: 0,
            replaced_count: 0,
            skipped_already_present_count: preflight.already_present.len() as u64,
            playlists_written_count: 0,
            failed_count: 0,
            total_bytes_copied: 0,
            dry_run: true,
        };
        let _ = writeln!(
            stdout,
            "Dry run passed in {}: {} file(s) to copy ({}), {} already verified, {} playlist(s) to write, {} available ({} required).",
            report::format_duration(timings.total),
            preflight.pending_copies.len(),
            report::format_bytes(preflight.remaining_copy_bytes),
            preflight.already_present.len(),
            preflight.rendered_playlists.len(),
            report::format_bytes(preflight.available_bytes),
            report::format_bytes(preflight.required_bytes),
        );
        let _ = stdout.flush();
        return Ok(ExecutionResult {
            generated_at,
            plan_created_at: plan.created_at,
            target_root: plan.target_root.clone(),
            summary,
            events: Vec::new(),
            preflight_required_bytes: preflight.required_bytes,
            preflight_available_bytes: preflight.available_bytes,
            timings,
        });
    }

    // Phase 2: Continue-on-error execution via module-private LibraryWriter.
    let library_writer = LibraryWriter::new(&plan.target_root, &protected_source_roots)
        .map_err(map_writer_init_error)?;
    let mut log_writer = artifact_writer.open_execution_log(&args.log)?;

    let already_present_keys: BTreeSet<CaseFoldedPath> = preflight
        .already_present
        .iter()
        .map(|op| CaseFoldedPath::from_relative_path(&op.target_rel_path))
        .collect();

    let mut summary = ExecutionSummary {
        dry_run: false,
        ..ExecutionSummary::default()
    };
    let mut events: Vec<ExecutionEvent> = Vec::with_capacity(
        plan.copy_operations.len()
            + plan.replace_operations.len()
            + preflight.rendered_playlists.len(),
    );

    // Process all audio/album-art copy operations in deterministic plan order.
    let copy_start = Instant::now();
    for op in &plan.copy_operations {
        let kind = match op.kind {
            CopyKind::Audio => ExecutionItemKind::Audio,
            CopyKind::AlbumArt => ExecutionItemKind::AlbumArt,
        };
        let folded = CaseFoldedPath::from_relative_path(&op.target_rel_path);

        let event = if already_present_keys.contains(&folded) {
            ExecutionEvent {
                timestamp: Timestamp::now(),
                kind,
                target_rel_path: op.target_rel_path.clone(),
                source_path: Some(op.source_path.clone()),
                content_hash: Some(op.source_hash),
                bytes_written: None,
                outcome: ExecutionOutcome::SkippedAlreadyPresent,
                error: None,
            }
        } else {
            match library_writer.copy_file_verified(
                &op.source_path,
                &op.target_rel_path,
                op.source_hash,
                op.source_size_bytes,
            ) {
                Ok(bytes_written) => ExecutionEvent {
                    timestamp: Timestamp::now(),
                    kind,
                    target_rel_path: op.target_rel_path.clone(),
                    source_path: Some(op.source_path.clone()),
                    content_hash: Some(op.source_hash),
                    bytes_written: Some(bytes_written),
                    outcome: ExecutionOutcome::Copied,
                    error: None,
                },
                Err(err) => ExecutionEvent {
                    timestamp: Timestamp::now(),
                    kind,
                    target_rel_path: op.target_rel_path.clone(),
                    source_path: Some(op.source_path.clone()),
                    content_hash: Some(op.source_hash),
                    bytes_written: None,
                    outcome: ExecutionOutcome::Failed,
                    error: Some(err.to_string()),
                },
            }
        };

        record_and_emit(event, &mut summary, &mut events, &mut log_writer, stdout)?;
    }

    // Process all planned quality-upgrade replacements (verify new first, archive old second).
    let already_replaced_keys: BTreeSet<CaseFoldedPath> = preflight
        .already_replaced
        .iter()
        .map(CaseFoldedPath::from_relative_path)
        .collect();
    if let Some(archive_root) = args.archive_replaced.as_deref() {
        for rep in &plan.replace_operations {
            let kind = match rep.kind {
                CopyKind::Audio => ExecutionItemKind::Audio,
                CopyKind::AlbumArt => ExecutionItemKind::AlbumArt,
            };
            let folded = CaseFoldedPath::from_relative_path(&rep.target_rel_path);
            let event = if already_replaced_keys.contains(&folded) {
                ExecutionEvent {
                    timestamp: Timestamp::now(),
                    kind,
                    target_rel_path: rep.target_rel_path.clone(),
                    source_path: Some(rep.source_path.clone()),
                    content_hash: Some(rep.source_hash),
                    bytes_written: None,
                    outcome: ExecutionOutcome::SkippedAlreadyPresent,
                    error: None,
                }
            } else {
                match library_writer.replace_file_with_archive(
                    &rep.source_path,
                    &rep.target_rel_path,
                    rep.source_hash,
                    rep.source_size_bytes,
                    &rep.replaced_files,
                    archive_root,
                ) {
                    Ok(bytes_written) => ExecutionEvent {
                        timestamp: Timestamp::now(),
                        kind,
                        target_rel_path: rep.target_rel_path.clone(),
                        source_path: Some(rep.source_path.clone()),
                        content_hash: Some(rep.source_hash),
                        bytes_written: Some(bytes_written),
                        outcome: ExecutionOutcome::Replaced,
                        error: None,
                    },
                    Err(err) => ExecutionEvent {
                        timestamp: Timestamp::now(),
                        kind,
                        target_rel_path: rep.target_rel_path.clone(),
                        source_path: Some(rep.source_path.clone()),
                        content_hash: Some(rep.source_hash),
                        bytes_written: None,
                        outcome: ExecutionOutcome::Failed,
                        error: Some(err.to_string()),
                    },
                }
            };
            record_and_emit(event, &mut summary, &mut events, &mut log_writer, stdout)?;
        }
    }
    let copy_elapsed = copy_start.elapsed();

    // Process all planned `.m3u8` playlists in deterministic plan order.
    let playlist_start = Instant::now();
    for (target_rel, content) in &preflight.rendered_playlists {
        let event = match library_writer.write_playlist_atomic(target_rel, content) {
            Ok(bytes_written) => ExecutionEvent {
                timestamp: Timestamp::now(),
                kind: ExecutionItemKind::Playlist,
                target_rel_path: target_rel.clone(),
                source_path: None,
                content_hash: Some(ContentHash::from_blake3(blake3::hash(content.as_bytes()))),
                bytes_written: Some(bytes_written),
                outcome: ExecutionOutcome::Written,
                error: None,
            },
            Err(err) => ExecutionEvent {
                timestamp: Timestamp::now(),
                kind: ExecutionItemKind::Playlist,
                target_rel_path: target_rel.clone(),
                source_path: None,
                content_hash: None,
                bytes_written: None,
                outcome: ExecutionOutcome::Failed,
                error: Some(err.to_string()),
            },
        };

        record_and_emit(event, &mut summary, &mut events, &mut log_writer, stdout)?;
    }
    let playlists_elapsed = playlist_start.elapsed();

    let timings = ExecutionTimings {
        preflight: preflight_elapsed,
        copy_files: copy_elapsed,
        write_playlists: playlists_elapsed,
        total: total_start.elapsed(),
    };

    // Phase 3: Write execution_report.md.
    let report_md = report::render_execution_report(
        generated_at,
        plan.created_at,
        &plan.target_root,
        &summary,
        &events,
        &timings,
    );
    artifact_writer.write_markdown_report(&args.report, &report_md)?;

    Ok(ExecutionResult {
        generated_at,
        plan_created_at: plan.created_at,
        target_root: plan.target_root.clone(),
        summary,
        events,
        preflight_required_bytes: preflight.required_bytes,
        preflight_available_bytes: preflight.available_bytes,
        timings,
    })
}

fn record_and_emit(
    event: ExecutionEvent,
    summary: &mut ExecutionSummary,
    events: &mut Vec<ExecutionEvent>,
    log_writer: &mut ExecutionLogWriter,
    stdout: &mut dyn Write,
) -> Result<(), ExecuteError> {
    log_writer.append_event(&event)?;
    summary.record_event(&event);
    let status = match event.outcome {
        ExecutionOutcome::Failed => "FAILURE",
        ExecutionOutcome::Copied
        | ExecutionOutcome::Replaced
        | ExecutionOutcome::SkippedAlreadyPresent
        | ExecutionOutcome::Written => "SUCCESS",
    };
    let _ = writeln!(stdout, "[{status}] {}", event.target_rel_path.as_str());
    let _ = stdout.flush();
    events.push(event);
    Ok(())
}

fn collect_protected_source_roots(plan: &MigrationPlan) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = plan
        .source_roots
        .iter()
        .filter(|r| r.role != SourceRole::ExistingUnifiedTarget)
        .map(|r| r.root_path.clone())
        .collect();
    // Defense-in-depth for legacy or hand-edited plans omitting `source_roots`:
    // still protect every copy operation's parent directory.
    if roots.is_empty() {
        let mut parents: BTreeSet<PathBuf> = BTreeSet::new();
        for op in &plan.copy_operations {
            if let Some(parent) = op.source_path.parent()
                && !parent.as_os_str().is_empty()
            {
                parents.insert(parent.to_path_buf());
            }
        }
        roots.extend(parents);
    }
    roots
}

fn validate_target_against_sources(
    plan: &MigrationPlan,
    protected_source_roots: &[PathBuf],
) -> Result<PathBuf, ExecuteError> {
    let resolved_target =
        artifact_writer::resolve_for_containment(&plan.target_root).map_err(|source| {
            ExecuteError::ArtifactWrite(IoError::Fs {
                path: plan.target_root.clone(),
                source,
            })
        })?;

    for src in protected_source_roots {
        let resolved_src = artifact_writer::resolve_for_containment(src).map_err(|source| {
            ExecuteError::ArtifactWrite(IoError::Fs {
                path: src.clone(),
                source,
            })
        })?;
        if resolved_target.starts_with(&resolved_src) || resolved_src.starts_with(&resolved_target)
        {
            return Err(ExecuteError::TargetOverlapsSourceRoot {
                target_root: plan.target_root.clone(),
                source_root: src.clone(),
            });
        }
    }

    // Defense-in-depth: even if `source_roots` was incomplete, refuse any copy operation
    // whose source file resolves inside `target_root`.
    for op in &plan.copy_operations {
        if let Ok(resolved_op_src) = artifact_writer::resolve_for_containment(&op.source_path)
            && resolved_op_src.starts_with(&resolved_target)
        {
            return Err(ExecuteError::TargetOverlapsSourceRoot {
                target_root: plan.target_root.clone(),
                source_root: op.source_path.clone(),
            });
        }
    }

    Ok(resolved_target)
}

/// Best-effort zero-write directory writability check.
///
/// Gated to Unix because Windows' `FILE_ATTRIBUTE_READONLY` on directories is advisory
/// (Explorer sets it on customized folders) and does not block file creation. On Unix,
/// this catches mode-`0o555`/`0o444` directories without performing any write; read-only
/// mounts or root-owned parent directories are still caught safely during execution.
#[cfg(unix)]
fn check_dir_writable_best_effort(
    path: &Path,
    meta: &fs::Metadata,
    issues: &mut Vec<PreFlightIssue>,
) {
    if meta.permissions().readonly() {
        issues.push(PreFlightIssue::TargetRootReadOnly {
            path: path.to_path_buf(),
        });
    }
}

#[cfg(not(unix))]
fn check_dir_writable_best_effort(
    _path: &Path,
    _meta: &fs::Metadata,
    _issues: &mut Vec<PreFlightIssue>,
) {
}

fn verify_pending_source(op: &CopyOperation, issues: &mut Vec<PreFlightIssue>) {
    match fs::metadata(&op.source_path) {
        Ok(meta) if !meta.is_file() => {
            issues.push(PreFlightIssue::SourceMissingOrUnreadable {
                target_rel_path: op.target_rel_path.clone(),
                source_path: op.source_path.clone(),
                reason: "source path is not a regular file".to_string(),
            });
            return;
        }
        Ok(meta) => {
            if meta.len() != op.source_size_bytes {
                issues.push(PreFlightIssue::SourceSizeMismatch {
                    target_rel_path: op.target_rel_path.clone(),
                    source_path: op.source_path.clone(),
                    expected_bytes: op.source_size_bytes,
                    actual_bytes: meta.len(),
                });
                return;
            }
        }
        Err(source) => {
            issues.push(PreFlightIssue::SourceMissingOrUnreadable {
                target_rel_path: op.target_rel_path.clone(),
                source_path: op.source_path.clone(),
                reason: source.to_string(),
            });
            return;
        }
    }

    match hasher::hash_file(&op.source_path) {
        Ok((actual_hash, actual_bytes)) => {
            if actual_bytes != op.source_size_bytes {
                issues.push(PreFlightIssue::SourceSizeMismatch {
                    target_rel_path: op.target_rel_path.clone(),
                    source_path: op.source_path.clone(),
                    expected_bytes: op.source_size_bytes,
                    actual_bytes,
                });
            } else if actual_hash != op.source_hash {
                issues.push(PreFlightIssue::SourceHashDrift {
                    target_rel_path: op.target_rel_path.clone(),
                    source_path: op.source_path.clone(),
                    expected_hash: op.source_hash,
                    actual_hash,
                });
            }
        }
        Err(source) => {
            issues.push(PreFlightIssue::SourceMissingOrUnreadable {
                target_rel_path: op.target_rel_path.clone(),
                source_path: op.source_path.clone(),
                reason: source.to_string(),
            });
        }
    }
}

fn check_destination_ancestors(
    target_root: &Path,
    rel: &RelativePath,
) -> Result<(), PreFlightIssue> {
    let segments: Vec<&str> = rel.components().collect();
    let parent_count = segments.len().saturating_sub(1);
    let mut cursor = target_root.to_path_buf();

    for seg in &segments[..parent_count] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_dir() => {
                return Err(PreFlightIssue::DestinationNotRegularFile {
                    target_rel_path: rel.clone(),
                    path: cursor,
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) if err.kind() == io::ErrorKind::NotADirectory => {
                return Err(PreFlightIssue::DestinationNotRegularFile {
                    target_rel_path: rel.clone(),
                    path: cursor,
                });
            }
            Err(source) => {
                return Err(PreFlightIssue::DestinationUnreadable {
                    target_rel_path: rel.clone(),
                    path: cursor,
                    reason: source.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn map_writer_init_error(err: LibraryWriteError) -> ExecuteError {
    match err {
        LibraryWriteError::TargetOverlapsSourceRoot {
            target_root,
            source_root,
        } => ExecuteError::TargetOverlapsSourceRoot {
            target_root,
            source_root,
        },
        LibraryWriteError::Fs { path, source } => {
            ExecuteError::ArtifactWrite(IoError::Fs { path, source })
        }
        other => ExecuteError::ArtifactWrite(IoError::Fs {
            path: PathBuf::new(),
            source: io::Error::other(other.to_string()),
        }),
    }
}

fn clean_extinf_text(raw: Option<&str>) -> Option<String> {
    raw.map(|s| s.replace(['\r', '\n'], " ").trim().to_string())
        .filter(|s| !s.is_empty())
}

fn fallback_track_label(rel: &RelativePath) -> String {
    let fname = rel.file_name().unwrap_or(rel.as_str());
    inference::strip_audio_extension(fname)
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

fn format_preflight_issues(issues: &[PreFlightIssue]) -> String {
    let mut out = String::new();
    for issue in issues {
        let _ = writeln!(out, "  - {issue}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{SourceRootId, VideoId};
    use crate::domain::plan::{MatchedPlaylistEntry, PlaylistMatchKind};
    use crate::domain::source::SourceRoot;
    use crate::domain::time::TrackDuration;

    struct FixedDiskSpace(u64);

    impl DiskSpaceProvider for FixedDiskSpace {
        fn available_bytes(&self, _target_root: &Path) -> Result<u64, IoError> {
            Ok(self.0)
        }
    }

    fn make_plan_with_fixtures(
        tmp: &Path,
        payloads: &[(&str, &str, &[u8])],
    ) -> (PathBuf, PathBuf, MigrationPlan) {
        let src_root = tmp.join("Takeout");
        let target_root = tmp.join("Unified");
        std::fs::create_dir_all(&src_root).unwrap();

        let ts = Timestamp::parse_rfc3339("2026-06-03T12:00:00Z").unwrap();
        let mut plan = MigrationPlan::new(ts, ts, target_root.clone());
        plan.source_roots.push(SourceRoot {
            id: SourceRootId::new("takeout-1").unwrap(),
            role: SourceRole::TakeoutExport,
            root_path: src_root.clone(),
        });

        for (src_rel, target_rel, bytes) in payloads {
            let src_path = src_root.join(src_rel);
            if let Some(p) = src_path.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            std::fs::write(&src_path, bytes).unwrap();
            let hash = ContentHash::from_blake3(blake3::hash(bytes));
            plan.copy_operations.push(CopyOperation {
                kind: CopyKind::Audio,
                source_path: src_path,
                source_size_bytes: bytes.len() as u64,
                source_hash: hash,
                target_rel_path: RelativePath::new(target_rel).unwrap(),
            });
        }

        (src_root, target_root, plan)
    }

    #[test]
    fn render_m3u8_formats_utf8_no_bom_extinf_and_relative_paths() {
        let playlist = PlannedPlaylist {
            playlist_name: "Favorites".into(),
            target_rel_path: RelativePath::new("Playlists/Favorites.m3u8").unwrap(),
            matched_entries: vec![
                MatchedPlaylistEntry {
                    video_id: VideoId::new("vid1").unwrap(),
                    target_rel_path: RelativePath::new("Pink Floyd/Animals/02 - Dogs.mp3").unwrap(),
                    display_artist: Some("Pink Floyd".into()),
                    display_title: Some("Dogs".into()),
                    duration: Some(TrackDuration::from_millis(185_400)),
                    match_kind: PlaylistMatchKind::Strict,
                },
                MatchedPlaylistEntry {
                    video_id: VideoId::new("vid2").unwrap(),
                    target_rel_path: RelativePath::new("_Unsorted/Mystery Track.mp3").unwrap(),
                    display_artist: None,
                    display_title: None,
                    duration: None,
                    match_kind: PlaylistMatchKind::Override,
                },
                MatchedPlaylistEntry {
                    video_id: VideoId::new("vid3").unwrap(),
                    target_rel_path: RelativePath::new("Band/Album/01 - Clean.mp3").unwrap(),
                    display_artist: Some("Line\nBreak".into()),
                    display_title: Some("Title\rHere".into()),
                    duration: Some(TrackDuration::from_millis(42_000)),
                    match_kind: PlaylistMatchKind::RelaxedAlbum,
                },
            ],
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        };

        let rendered = render_m3u8(&playlist);
        assert!(!rendered.starts_with('\u{FEFF}'), "must not have UTF-8 BOM");
        let expected = "\
#EXTM3U
#EXTINF:185,Pink Floyd - Dogs
../Pink Floyd/Animals/02 - Dogs.mp3
#EXTINF:-1,Mystery Track
../_Unsorted/Mystery Track.mp3
#EXTINF:42,Line Break - Title Here
../Band/Album/01 - Clean.mp3
";
        assert_eq!(rendered, expected);
    }

    #[test]
    fn preflight_detects_source_drift_dest_conflict_and_insufficient_space_without_writing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (src_root, target_root, plan) = make_plan_with_fixtures(
            tmp.path(),
            &[
                ("a.mp3", "Band/Album/01 - A.mp3", b"aaaa-original"),
                ("b.mp3", "Band/Album/02 - B.mp3", b"bbbb-original"),
                ("c.mp3", "Band/Album/03 - C.mp3", b"cccc-original"),
            ],
        );

        // 1. Drift source a.mp3 (same length, different bytes)
        std::fs::write(src_root.join("a.mp3"), b"aaaa-DRIFTED!").unwrap();
        // 2. Plant foreign file at destination of b.mp3
        let foreign_b = target_root.join("Band/Album/02 - B.mp3");
        std::fs::create_dir_all(foreign_b.parent().unwrap()).unwrap();
        std::fs::write(&foreign_b, b"foreign-content").unwrap();

        // 3. Simulate insufficient disk space (only 10 bytes free, margin 1 MiB)
        let err = run_preflight(&plan, 1, &FixedDiskSpace(10)).expect_err("preflight must fail");
        assert_eq!(err.exit_code(), EXIT_RUNTIME_ERROR);
        let ExecuteError::PreFlightFailed { issues } = err else {
            panic!("expected PreFlightFailed, got {err:?}");
        };

        assert!(
            issues
                .iter()
                .any(|i| matches!(i, PreFlightIssue::SourceHashDrift { .. })),
            "expected SourceHashDrift in {issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i, PreFlightIssue::DestinationHashConflict { .. })),
            "expected DestinationHashConflict in {issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i, PreFlightIssue::InsufficientDiskSpace { .. })),
            "expected InsufficientDiskSpace in {issues:?}"
        );
        // Foreign file must remain untouched and c.mp3 must never have been copied
        assert_eq!(std::fs::read(&foreign_b).unwrap(), b"foreign-content");
        assert!(!target_root.join("Band/Album/03 - C.mp3").exists());
    }

    #[test]
    fn preflight_excludes_already_present_files_from_required_space() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let payload = vec![0xABu8; 4096];
        let (_, target_root, plan) =
            make_plan_with_fixtures(tmp.path(), &[("a.mp3", "Band/Album/01 - A.mp3", &payload)]);

        // Pre-populate target with exact verified bytes
        let dest = target_root.join("Band/Album/01 - A.mp3");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, &payload).unwrap();

        // With 0 margin and only 10 bytes free (< 4096), preflight succeeds because 0 bytes remain!
        let preflight =
            run_preflight(&plan, 0, &FixedDiskSpace(10)).expect("already-present requires 0 bytes");
        assert_eq!(preflight.already_present.len(), 1);
        assert_eq!(preflight.pending_copies.len(), 0);
        assert_eq!(preflight.remaining_copy_bytes, 0);
    }

    #[test]
    fn execute_plan_dry_run_writes_nothing_and_full_run_is_idempotent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_, target_root, mut plan) = make_plan_with_fixtures(
            tmp.path(),
            &[
                ("a.mp3", "Band/Album/01 - A.mp3", b"audio-payload-a"),
                ("b.mp3", "Band/Album/02 - B.mp3", b"audio-payload-b"),
            ],
        );
        plan.playlists.push(PlannedPlaylist {
            playlist_name: "Mix".into(),
            target_rel_path: RelativePath::new("Playlists/Mix.m3u8").unwrap(),
            matched_entries: vec![MatchedPlaylistEntry {
                video_id: VideoId::new("vidA").unwrap(),
                target_rel_path: RelativePath::new("Band/Album/01 - A.mp3").unwrap(),
                display_artist: Some("Band".into()),
                display_title: Some("A".into()),
                duration: Some(TrackDuration::from_millis(60_000)),
                match_kind: PlaylistMatchKind::Strict,
            }],
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        });

        let artifacts = tmp.path().join("artifacts");
        let log_path = artifacts.join("execution_log.jsonl");
        let report_path = artifacts.join("execution_report.md");

        // 1. Dry-run performs zero writes anywhere
        let dry_args = ExecuteArgs {
            plan: tmp.path().join("plan.json"),
            dry_run: true,
            archive_replaced: None,
            space_margin_mb: 0,
            log: log_path.clone(),
            report: report_path.clone(),
        };
        let mut dry_stdout = Vec::new();
        let dry_res = execute_plan(
            &plan,
            &dry_args,
            &FixedDiskSpace(10_000_000),
            &mut dry_stdout,
        )
        .expect("dry run");
        assert!(dry_res.summary.dry_run);
        assert!(!target_root.exists());
        assert!(!log_path.exists());
        assert!(!report_path.exists());
        let dry_stdout_str = String::from_utf8_lossy(&dry_stdout);
        assert!(dry_stdout_str.contains("Pre-flight: verifying 2 planned file(s)"));
        assert!(dry_stdout_str.contains("Pre-flight: verified 2/2 file(s)"));
        assert!(dry_stdout_str.contains("Pre-flight complete in "));
        assert!(dry_stdout_str.contains("Dry run passed in "));

        // 2. Real execution copies both files, writes playlist, log, report, and [SUCCESS] lines
        let run_args = ExecuteArgs {
            dry_run: false,
            ..dry_args
        };
        let mut stdout1 = Vec::new();
        let res1 = execute_plan(&plan, &run_args, &FixedDiskSpace(10_000_000), &mut stdout1)
            .expect("first execute");
        assert!(!res1.summary.has_failures());
        assert_eq!(res1.summary.copied_count, 2);
        assert_eq!(res1.summary.skipped_already_present_count, 0);
        assert_eq!(res1.summary.playlists_written_count, 1);

        let out1 = String::from_utf8_lossy(&stdout1);
        assert!(out1.contains("[SUCCESS] Band/Album/01 - A.mp3\n"));
        assert!(out1.contains("[SUCCESS] Band/Album/02 - B.mp3\n"));
        assert!(out1.contains("[SUCCESS] Playlists/Mix.m3u8\n"));
        assert!(report_path.is_file());
        assert!(log_path.is_file());

        // 3. Re-running execute is idempotent: skips both already-verified files, updates playlist
        let mut stdout2 = Vec::new();
        let res2 = execute_plan(&plan, &run_args, &FixedDiskSpace(10_000_000), &mut stdout2)
            .expect("idempotent re-execute");
        assert!(!res2.summary.has_failures());
        assert_eq!(res2.summary.copied_count, 0);
        assert_eq!(res2.summary.skipped_already_present_count, 2);
        assert_eq!(res2.summary.playlists_written_count, 1);
    }

    #[test]
    fn execute_plan_continues_on_error_records_failure_and_completes_remaining_items() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (src_root, target_root, mut plan) = make_plan_with_fixtures(
            tmp.path(),
            &[
                ("a.mp3", "Band/Album/01 - A.mp3", b"audio-payload-a"),
                ("b.mp3", "Band/Album/02 - B.mp3", b"audio-payload-b"),
            ],
        );
        plan.playlists.push(PlannedPlaylist {
            playlist_name: "Mix".into(),
            target_rel_path: RelativePath::new("Playlists/Mix.m3u8").unwrap(),
            matched_entries: vec![MatchedPlaylistEntry {
                video_id: VideoId::new("vidB").unwrap(),
                target_rel_path: RelativePath::new("Band/Album/02 - B.mp3").unwrap(),
                display_artist: Some("Band".into()),
                display_title: Some("B".into()),
                duration: Some(TrackDuration::from_millis(60_000)),
                match_kind: PlaylistMatchKind::Strict,
            }],
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        });

        // Simulate source drift of `a.mp3` happening right after preflight source verification
        struct DriftAfterSourceCheck {
            path: PathBuf,
        }
        impl DiskSpaceProvider for DriftAfterSourceCheck {
            fn available_bytes(&self, _target_root: &Path) -> Result<u64, IoError> {
                std::fs::write(&self.path, b"corrupted-midrun").unwrap();
                Ok(10_000_000)
            }
        }

        let artifacts = tmp.path().join("artifacts");
        let log_path = artifacts.join("execution_log.jsonl");
        let report_path = artifacts.join("execution_report.md");
        let args = ExecuteArgs {
            plan: tmp.path().join("plan.json"),
            dry_run: false,
            archive_replaced: None,
            space_margin_mb: 0,
            log: log_path.clone(),
            report: report_path.clone(),
        };

        let mut stdout = Vec::new();
        let res = execute_plan(
            &plan,
            &args,
            &DriftAfterSourceCheck {
                path: src_root.join("a.mp3"),
            },
            &mut stdout,
        )
        .expect("continue-on-error still completes and writes report");

        assert!(res.summary.has_failures());
        assert_eq!(res.summary.failed_count, 1);
        assert_eq!(res.summary.copied_count, 1);
        assert_eq!(res.summary.playlists_written_count, 1);

        // Failed item not placed; subsequent item and playlist succeeded
        assert!(!target_root.join("Band/Album/01 - A.mp3").exists());
        assert_eq!(
            std::fs::read(target_root.join("Band/Album/02 - B.mp3")).unwrap(),
            b"audio-payload-b"
        );
        assert!(target_root.join("Playlists/Mix.m3u8").is_file());

        let out = String::from_utf8_lossy(&stdout);
        assert!(out.contains("[FAILURE] Band/Album/01 - A.mp3\n"));
        assert!(out.contains("[SUCCESS] Band/Album/02 - B.mp3\n"));
        assert!(out.contains("[SUCCESS] Playlists/Mix.m3u8\n"));

        // JSONL audit trail contains 3 valid lines (Failed, Copied, Written)
        let log_raw = std::fs::read_to_string(&log_path).unwrap();
        let logged: Vec<ExecutionEvent> = log_raw
            .lines()
            .map(|l| ExecutionEvent::from_jsonl_line(l).expect("parse jsonl"))
            .collect();
        assert_eq!(logged.len(), 3);
        assert_eq!(logged[0].outcome, ExecutionOutcome::Failed);
        assert_eq!(logged[1].outcome, ExecutionOutcome::Copied);
        assert_eq!(logged[2].outcome, ExecutionOutcome::Written);

        let report_md = std::fs::read_to_string(&report_path).unwrap();
        assert!(report_md.contains("## Failed Operations"));
        assert!(report_md.contains("`Band/Album/01 - A.mp3`"));
    }

    #[test]
    fn preflight_rejects_duplicate_targets_invalid_playlist_ext_and_target_overlap() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (src_root, _target_root, mut plan) = make_plan_with_fixtures(
            tmp.path(),
            &[("a.mp3", "Band/Album/01 - A.mp3", b"payload-a")],
        );

        // 1. Overlapping target_root inside source_root -> exit code 2
        let mut overlap_plan = plan.clone();
        overlap_plan.target_root = src_root.join("nested_target");
        let err_overlap = run_preflight(&overlap_plan, 0, &FixedDiskSpace(10_000_000))
            .expect_err("must reject overlapping target");
        assert_eq!(err_overlap.exit_code(), EXIT_USAGE_OR_INPUT_ERROR);
        assert!(matches!(
            err_overlap,
            ExecuteError::TargetOverlapsSourceRoot { .. }
        ));

        // 2. Duplicate case-folded target path + invalid playlist extension
        let mut dup_op = plan.copy_operations[0].clone();
        dup_op.target_rel_path = RelativePath::new("band/album/01 - a.mp3").unwrap();
        plan.copy_operations.push(dup_op);
        plan.playlists.push(PlannedPlaylist {
            playlist_name: "Bad".into(),
            target_rel_path: RelativePath::new("Playlists/Bad.txt").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        });

        let err_pf =
            run_preflight(&plan, 0, &FixedDiskSpace(10_000_000)).expect_err("must fail preflight");
        let ExecuteError::PreFlightFailed { issues } = err_pf else {
            panic!("expected PreFlightFailed, got {err_pf:?}");
        };
        assert!(
            issues
                .iter()
                .any(|i| matches!(i, PreFlightIssue::DuplicateTargetPath { .. }))
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i, PreFlightIssue::InvalidPlaylistExtension { .. }))
        );
    }

    #[test]
    fn render_m3u8_handles_empty_playlist_and_root_or_nested_depths() {
        let empty = PlannedPlaylist {
            playlist_name: "Empty".into(),
            target_rel_path: RelativePath::new("Playlists/Empty.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        };
        assert_eq!(render_m3u8(&empty), "#EXTM3U\n");

        let root_level = PlannedPlaylist {
            playlist_name: "Root".into(),
            target_rel_path: RelativePath::new("Root.m3u8").unwrap(),
            matched_entries: vec![MatchedPlaylistEntry {
                video_id: VideoId::new("v1").unwrap(),
                target_rel_path: RelativePath::new("Band/Album/01.mp3").unwrap(),
                display_artist: Some("Band".into()),
                display_title: Some("Song".into()),
                duration: Some(TrackDuration::from_millis(10_600)),
                match_kind: PlaylistMatchKind::Strict,
            }],
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        };
        assert_eq!(
            render_m3u8(&root_level),
            "#EXTM3U\n#EXTINF:11,Band - Song\nBand/Album/01.mp3\n"
        );

        let nested = PlannedPlaylist {
            playlist_name: "Nested".into(),
            target_rel_path: RelativePath::new("Playlists/Sub/Nested.m3u8").unwrap(),
            matched_entries: root_level.matched_entries,
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        };
        assert_eq!(
            render_m3u8(&nested),
            "#EXTM3U\n#EXTINF:11,Band - Song\n../../Band/Album/01.mp3\n"
        );
    }

    #[test]
    fn preflight_rejects_blocking_file_ancestors_invalid_target_root_and_playlist_newlines() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_src_root, target_root, mut plan) = make_plan_with_fixtures(
            tmp.path(),
            &[("a.mp3", "Band/Album/01 - A.mp3", b"payload-a")],
        );
        plan.playlists.push(PlannedPlaylist {
            playlist_name: "Mix".into(),
            target_rel_path: RelativePath::new("Playlists/Mix.m3u8").unwrap(),
            matched_entries: Vec::new(),
            unmatched_entries: Vec::new(),
            unresolved_video_ids: Vec::new(),
            ambiguous_entries: Vec::new(),
        });

        // 1. Regular files blocking intermediate directories (`Band` and `Playlists`)
        std::fs::create_dir_all(&target_root).unwrap();
        std::fs::write(target_root.join("Band"), b"blocking-file").unwrap();
        std::fs::write(target_root.join("Playlists"), b"blocking-file").unwrap();

        let err_block = run_preflight(&plan, 0, &FixedDiskSpace(10_000_000))
            .expect_err("must reject file blocking destination directory");
        let ExecuteError::PreFlightFailed { issues } = err_block else {
            panic!("expected PreFlightFailed, got {err_block:?}");
        };
        let non_reg_count = issues
            .iter()
            .filter(|i| matches!(i, PreFlightIssue::DestinationNotRegularFile { .. }))
            .count();
        assert_eq!(
            non_reg_count, 2,
            "expected 2 blocking-ancestor issues: {issues:?}"
        );

        // 2. target_root itself is a regular file (short-circuits cleanly without duplicate DiskSpaceCheckFailed)
        let file_target = tmp.path().join("target_is_file");
        std::fs::write(&file_target, b"not-a-dir").unwrap();
        let mut plan_file_target = plan.clone();
        plan_file_target.target_root = file_target.clone();
        let err_file_target = run_preflight(&plan_file_target, 0, &FixedDiskSpace(10_000_000))
            .expect_err("file target_root must fail");
        let ExecuteError::PreFlightFailed {
            issues: target_issues,
        } = err_file_target
        else {
            panic!("expected PreFlightFailed");
        };
        assert_eq!(target_issues.len(), 1);
        assert!(matches!(
            target_issues[0],
            PreFlightIssue::TargetRootNotDirectory { .. }
        ));

        // 3. target_root nested under a regular file
        let mut plan_under_file = plan.clone();
        plan_under_file.target_root = file_target.join("nested/Unified");
        let err_under_file = run_preflight(&plan_under_file, 0, &FixedDiskSpace(10_000_000))
            .expect_err("target under regular file must fail");
        let ExecuteError::PreFlightFailed {
            issues: under_issues,
        } = err_under_file
        else {
            panic!("expected PreFlightFailed");
        };
        assert_eq!(under_issues.len(), 1);
        assert!(matches!(
            under_issues[0],
            PreFlightIssue::TargetRootNotDirectory { .. }
        ));

        // 4. Playlist entry path containing `\n` rejected by preflight
        std::fs::remove_file(target_root.join("Band")).unwrap();
        std::fs::remove_file(target_root.join("Playlists")).unwrap();
        plan.playlists[0]
            .matched_entries
            .push(MatchedPlaylistEntry {
                video_id: VideoId::new("vBad").unwrap(),
                target_rel_path: RelativePath::new("Band/Album/01\nInjected.mp3").unwrap(),
                display_artist: None,
                display_title: None,
                duration: None,
                match_kind: PlaylistMatchKind::Strict,
            });
        let err_nl = run_preflight(&plan, 0, &FixedDiskSpace(10_000_000))
            .expect_err("must reject newline in playlist entry path");
        let ExecuteError::PreFlightFailed { issues: nl_issues } = err_nl else {
            panic!("expected PreFlightFailed");
        };
        assert!(
            nl_issues
                .iter()
                .any(|i| matches!(i, PreFlightIssue::InvalidPlaylistEntryPath { .. }))
        );
    }

    #[cfg(unix)]
    #[test]
    fn preflight_resolves_dangling_symlink_target_root_before_disk_space_check() {
        use std::os::unix::fs::symlink;
        use std::sync::Mutex;

        let tmp = tempfile::tempdir().expect("tempdir");
        let (_, _, mut plan) = make_plan_with_fixtures(
            tmp.path(),
            &[("a.mp3", "Band/Album/01 - A.mp3", b"payload-a")],
        );

        let real_drive = tmp.path().join("RealDrive");
        std::fs::create_dir_all(&real_drive).unwrap();
        let dangling_link = tmp.path().join("LinkToUnified");
        symlink(real_drive.join("UnifiedMusic"), &dangling_link).unwrap();
        plan.target_root = dangling_link;

        struct RecordingDiskSpace {
            seen_path: Mutex<Option<PathBuf>>,
        }
        impl DiskSpaceProvider for RecordingDiskSpace {
            fn available_bytes(&self, target_root: &Path) -> Result<u64, IoError> {
                *self.seen_path.lock().unwrap() = Some(target_root.to_path_buf());
                Ok(10_000_000)
            }
        }

        let recorder = RecordingDiskSpace {
            seen_path: Mutex::new(None),
        };
        run_preflight(&plan, 0, &recorder).expect("dangling symlink into writable dir succeeds");
        let queried = recorder.seen_path.lock().unwrap().clone().unwrap();
        assert_eq!(
            queried,
            std::fs::canonicalize(&real_drive)
                .unwrap()
                .join("UnifiedMusic")
        );
    }
}
