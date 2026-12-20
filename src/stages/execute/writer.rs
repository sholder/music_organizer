use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use thiserror::Error;

use crate::domain::ids::{ContentHash, RelativePath};
use crate::domain::plan::ReplacedFile;
use crate::io::artifact_writer;
use crate::io::hasher::{self, HASH_BUFFER_SIZE};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errors returned by module-private [`LibraryWriter`] operations.
#[derive(Debug, Error)]
pub(super) enum LibraryWriteError {
    #[error("target root '{target_root}' overlaps read-only source root '{source_root}'")]
    TargetOverlapsSourceRoot {
        target_root: PathBuf,
        source_root: PathBuf,
    },

    #[error("destination '{path}' escapes target root '{target_root}'")]
    DestinationEscapesTargetRoot { path: PathBuf, target_root: PathBuf },

    #[error("destination '{path}' is a symlink or non-regular file; refusing to overwrite")]
    DestinationNotRegularFile { path: PathBuf },

    #[error("destination '{path}' appeared unexpectedly before atomic rename; refusing overwrite")]
    DestinationAlreadyExists { path: PathBuf },

    #[error("archive root '{archive_root}' overlaps target or source root '{other_root}'")]
    ArchiveOverlapsRoot {
        archive_root: PathBuf,
        other_root: PathBuf,
    },

    #[error(
        "superseded target file '{path}' failed verification before archiving: expected {expected} ({expected_size} bytes), got {actual} ({actual_size} bytes)"
    )]
    SupersededFileMismatch {
        path: PathBuf,
        expected: ContentHash,
        actual: ContentHash,
        expected_size: u64,
        actual_size: u64,
    },

    #[error("refusing to write playlist '{path}': extension must be '.m3u8'")]
    InvalidPlaylistExtension { path: RelativePath },

    #[error(
        "source size mismatch for '{path}': expected {expected} byte(s), copied {actual} byte(s)"
    )]
    SourceSizeMismatch {
        path: PathBuf,
        expected: u64,
        actual: u64,
    },

    #[error("source hash mismatch during copy for '{path}': expected {expected}, got {actual}")]
    SourceHashMismatch {
        path: PathBuf,
        expected: ContentHash,
        actual: ContentHash,
    },

    #[error(
        "post-write disk re-read verification failed for '{path}': expected {expected} ({expected_size} bytes), got {actual} ({actual_size} bytes)"
    )]
    PostWriteVerificationFailed {
        path: PathBuf,
        expected: ContentHash,
        actual: ContentHash,
        expected_size: u64,
        actual_size: u64,
    },

    #[error("I/O error for '{path}': {source}")]
    Fs {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// RAII cleanup guard for `.part` temporary files. Owns the open [`File`] handle
/// so `Drop` is guaranteed to close the handle **before** calling `fs::remove_file`,
/// avoiding Windows/SMB/exFAT sharing violations on early error returns.
struct TempFileGuard {
    path: Option<PathBuf>,
    file: Option<File>,
}

impl TempFileGuard {
    fn new(path: PathBuf, file: File) -> Self {
        Self {
            path: Some(path),
            file: Some(file),
        }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn file_mut(&mut self) -> Result<&mut File, LibraryWriteError> {
        let path = self.path().to_path_buf();
        self.file.as_mut().ok_or_else(|| LibraryWriteError::Fs {
            path,
            source: io::Error::other("temporary file handle already closed"),
        })
    }

    fn flush_sync_and_close(&mut self) -> Result<(), LibraryWriteError> {
        let path = self.path().to_path_buf();
        if let Some(mut file) = self.file.take() {
            file.flush()
                .and_then(|()| file.sync_data())
                .map_err(|source| LibraryWriteError::Fs { path, source })?;
            drop(file);
        }
        Ok(())
    }

    fn disarm(&mut self) {
        drop(self.file.take());
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        drop(self.file.take());
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Sole music-library filesystem writer, strictly module-private to `stages::execute`.
///
/// Enforces:
/// 1. `target_root` never overlaps any configured read-only source root.
/// 2. Every destination path resolves strictly inside `target_root` (blocking symlinks).
/// 3. All audio/art copies stream in 64 KiB chunks into a same-directory `.part` file,
///    verify the streamed source hash, flush + `sync_data()`, re-read and BLAKE3-verify
///    the written temp file from disk, and atomically rename into place.
/// 4. All `.m3u8` playlists write UTF-8 (no BOM) via temp file + `sync_data()` +
///    disk re-read hash check + atomic rename.
#[derive(Debug, Clone)]
pub(super) struct LibraryWriter {
    resolved_target_root: PathBuf,
    resolved_protected_roots: Vec<PathBuf>,
}

impl LibraryWriter {
    /// Creates a [`LibraryWriter`] after verifying `target_root` does not overlap
    /// any read-only source root.
    pub(super) fn new(
        target_root: &Path,
        protected_source_roots: &[PathBuf],
    ) -> Result<Self, LibraryWriteError> {
        let resolved_target_root =
            artifact_writer::resolve_for_containment(target_root).map_err(|source| {
                LibraryWriteError::Fs {
                    path: target_root.to_path_buf(),
                    source,
                }
            })?;

        let mut resolved_protected_roots = Vec::with_capacity(protected_source_roots.len());
        for src in protected_source_roots {
            let resolved_src = artifact_writer::resolve_for_containment(src).map_err(|source| {
                LibraryWriteError::Fs {
                    path: src.clone(),
                    source,
                }
            })?;
            if resolved_target_root.starts_with(&resolved_src)
                || resolved_src.starts_with(&resolved_target_root)
            {
                return Err(LibraryWriteError::TargetOverlapsSourceRoot {
                    target_root: target_root.to_path_buf(),
                    source_root: src.clone(),
                });
            }
            resolved_protected_roots.push(resolved_src);
        }

        Ok(Self {
            resolved_target_root,
            resolved_protected_roots,
        })
    }

    /// Streams `source_path` bit-for-bit to `target_rel` via an atomic sibling temp file,
    /// verifying both the streamed source hash and a fresh post-sync disk re-read hash.
    pub(super) fn copy_file_verified(
        &self,
        source_path: &Path,
        target_rel: &RelativePath,
        expected_hash: ContentHash,
        expected_size: u64,
    ) -> Result<u64, LibraryWriteError> {
        let final_path = self.resolve_safe_destination(target_rel)?;

        // Fail fast if a file/dir/symlink already exists at destination (protect against TOCTOU).
        match fs::symlink_metadata(&final_path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
                return Err(LibraryWriteError::DestinationNotRegularFile { path: final_path });
            }
            Ok(_) => {
                return Err(LibraryWriteError::DestinationAlreadyExists { path: final_path });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: final_path,
                    source,
                });
            }
        }

        // Open source read-only before creating destination directories or `.part` files
        // so a vanished/unreadable source leaves zero empty directories behind.
        let mut src_file = File::open(source_path).map_err(|source| LibraryWriteError::Fs {
            path: source_path.to_path_buf(),
            source,
        })?;

        let parent = final_path.parent().ok_or_else(|| LibraryWriteError::Fs {
            path: final_path.clone(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination has no parent directory",
            ),
        })?;
        fs::create_dir_all(parent).map_err(|source| LibraryWriteError::Fs {
            path: parent.to_path_buf(),
            source,
        })?;

        let (temp_path, temp_file) = create_unique_temp_file(parent, &expected_hash)?;
        let mut guard = TempFileGuard::new(temp_path.clone(), temp_file);

        let (streamed_hash, streamed_bytes) =
            stream_copy_and_hash(&mut src_file, guard.file_mut()?, source_path, &temp_path)?;

        if streamed_bytes != expected_size {
            return Err(LibraryWriteError::SourceSizeMismatch {
                path: source_path.to_path_buf(),
                expected: expected_size,
                actual: streamed_bytes,
            });
        }
        if streamed_hash != expected_hash {
            return Err(LibraryWriteError::SourceHashMismatch {
                path: source_path.to_path_buf(),
                expected: expected_hash,
                actual: streamed_hash,
            });
        }

        guard.flush_sync_and_close()?;

        // Re-open the synced temp file from disk and re-verify BLAKE3 hash & byte count.
        let (reread_hash, reread_bytes) =
            hasher::hash_file(&temp_path).map_err(|source| LibraryWriteError::Fs {
                path: temp_path.clone(),
                source,
            })?;
        if reread_hash != expected_hash || reread_bytes != expected_size {
            return Err(LibraryWriteError::PostWriteVerificationFailed {
                path: final_path,
                expected: expected_hash,
                actual: reread_hash,
                expected_size,
                actual_size: reread_bytes,
            });
        }

        // Re-check right before atomic rename so we never overwrite a foreign file.
        match fs::symlink_metadata(&final_path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(LibraryWriteError::DestinationAlreadyExists { path: final_path });
            }
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: final_path,
                    source,
                });
            }
        }

        fs::rename(&temp_path, &final_path).map_err(|source| LibraryWriteError::Fs {
            path: final_path,
            source,
        })?;
        guard.disarm();

        Ok(reread_bytes)
    }

    /// Safely replaces `replaced_files` in `target_root` with a higher-quality
    /// track from `source_path`:
    /// 1. Streams `source_path` into a sibling `.part` temp file inside `target_root`,
    ///    flushes/syncs, and BLAKE3-verifies the written copy from disk first.
    /// 2. Copies each superseded file into `archive_root`, BLAKE3-verifies the
    ///    archived copy from disk (never overwriting distinct prior archives), and
    ///    removes the superseded original only after archive verification succeeds.
    /// 3. Atomically renames the verified `.part` file into `target_rel`.
    pub(super) fn replace_file_with_archive(
        &self,
        source_path: &Path,
        target_rel: &RelativePath,
        expected_hash: ContentHash,
        expected_size: u64,
        replaced_files: &[ReplacedFile],
        archive_root: &Path,
    ) -> Result<u64, LibraryWriteError> {
        let final_path = self.resolve_safe_destination(target_rel)?;
        let resolved_archive = self.resolve_safe_archive_root(archive_root)?;

        // 1. Open new source and stage a verified copy in a sibling `.part` temp file.
        let mut src_file = File::open(source_path).map_err(|source| LibraryWriteError::Fs {
            path: source_path.to_path_buf(),
            source,
        })?;
        let parent = final_path.parent().ok_or_else(|| LibraryWriteError::Fs {
            path: final_path.clone(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination has no parent directory",
            ),
        })?;
        fs::create_dir_all(parent).map_err(|source| LibraryWriteError::Fs {
            path: parent.to_path_buf(),
            source,
        })?;

        let (temp_path, temp_file) = create_unique_temp_file(parent, &expected_hash)?;
        let mut guard = TempFileGuard::new(temp_path.clone(), temp_file);
        let (streamed_hash, streamed_bytes) =
            stream_copy_and_hash(&mut src_file, guard.file_mut()?, source_path, &temp_path)?;
        if streamed_bytes != expected_size {
            return Err(LibraryWriteError::SourceSizeMismatch {
                path: source_path.to_path_buf(),
                expected: expected_size,
                actual: streamed_bytes,
            });
        }
        if streamed_hash != expected_hash {
            return Err(LibraryWriteError::SourceHashMismatch {
                path: source_path.to_path_buf(),
                expected: expected_hash,
                actual: streamed_hash,
            });
        }
        guard.flush_sync_and_close()?;

        let (reread_hash, reread_bytes) =
            hasher::hash_file(&temp_path).map_err(|source| LibraryWriteError::Fs {
                path: temp_path.clone(),
                source,
            })?;
        if reread_hash != expected_hash || reread_bytes != expected_size {
            return Err(LibraryWriteError::PostWriteVerificationFailed {
                path: final_path,
                expected: expected_hash,
                actual: reread_hash,
                expected_size,
                actual_size: reread_bytes,
            });
        }

        // 2. Verify every superseded target file matches the plan before touching anything.
        let mut superseded_paths: Vec<(PathBuf, &ReplacedFile)> =
            Vec::with_capacity(replaced_files.len());
        for old in replaced_files {
            let old_path = self.resolve_safe_destination(&old.target_rel_path)?;
            match fs::symlink_metadata(&old_path) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
                    return Err(LibraryWriteError::DestinationNotRegularFile { path: old_path });
                }
                Ok(_) => {}
                Err(source) => {
                    return Err(LibraryWriteError::Fs {
                        path: old_path,
                        source,
                    });
                }
            }
            let (actual_hash, actual_size) =
                hasher::hash_file(&old_path).map_err(|source| LibraryWriteError::Fs {
                    path: old_path.clone(),
                    source,
                })?;
            if actual_hash != old.expected_hash || actual_size != old.expected_size_bytes {
                return Err(LibraryWriteError::SupersededFileMismatch {
                    path: old_path,
                    expected: old.expected_hash,
                    actual: actual_hash,
                    expected_size: old.expected_size_bytes,
                    actual_size,
                });
            }
            superseded_paths.push((old_path, old));
        }

        // 3. For cross-format upgrades, verify final_path does not unexpectedly already exist
        //    BEFORE archiving or removing any superseded target file.
        let final_is_superseded = superseded_paths.iter().any(|(p, _)| p == &final_path);
        if !final_is_superseded {
            match fs::symlink_metadata(&final_path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(LibraryWriteError::DestinationAlreadyExists { path: final_path });
                }
                Err(source) => {
                    return Err(LibraryWriteError::Fs {
                        path: final_path,
                        source,
                    });
                }
            }
        }

        // 4. Archive each superseded file with post-write BLAKE3 verification before removing it.
        for (old_path, old) in &superseded_paths {
            archive_file_verified(
                old_path,
                &resolved_archive,
                &old.target_rel_path,
                old.expected_hash,
                old.expected_size_bytes,
            )?;
        }

        for (old_path, _) in &superseded_paths {
            fs::remove_file(old_path).map_err(|source| LibraryWriteError::Fs {
                path: old_path.clone(),
                source,
            })?;
        }

        // 5. Re-confirm final_path is clear right before atomic rename.
        match fs::symlink_metadata(&final_path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(LibraryWriteError::DestinationAlreadyExists { path: final_path });
            }
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: final_path,
                    source,
                });
            }
        }

        // 6. Atomically rename the verified new track into place.
        fs::rename(&temp_path, &final_path).map_err(|source| LibraryWriteError::Fs {
            path: final_path,
            source,
        })?;
        guard.disarm();

        Ok(reread_bytes)
    }

    fn resolve_safe_archive_root(&self, archive_root: &Path) -> Result<PathBuf, LibraryWriteError> {
        let resolved_archive =
            artifact_writer::resolve_for_containment(archive_root).map_err(|source| {
                LibraryWriteError::Fs {
                    path: archive_root.to_path_buf(),
                    source,
                }
            })?;
        if resolved_archive.starts_with(&self.resolved_target_root)
            || self.resolved_target_root.starts_with(&resolved_archive)
        {
            return Err(LibraryWriteError::ArchiveOverlapsRoot {
                archive_root: archive_root.to_path_buf(),
                other_root: self.resolved_target_root.clone(),
            });
        }
        for protected in &self.resolved_protected_roots {
            if resolved_archive.starts_with(protected) || protected.starts_with(&resolved_archive) {
                return Err(LibraryWriteError::ArchiveOverlapsRoot {
                    archive_root: archive_root.to_path_buf(),
                    other_root: protected.clone(),
                });
            }
        }
        Ok(resolved_archive)
    }

    /// Writes a UTF-8 `.m3u8` playlist (no BOM) via temp sibling file, `sync_data()`,
    /// disk re-read verification, and atomic rename.
    pub(super) fn write_playlist_atomic(
        &self,
        target_rel: &RelativePath,
        content: &str,
    ) -> Result<u64, LibraryWriteError> {
        let is_m3u8 = target_rel
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u8"));
        if !is_m3u8 {
            return Err(LibraryWriteError::InvalidPlaylistExtension {
                path: target_rel.clone(),
            });
        }

        let final_path = self.resolve_safe_destination(target_rel)?;

        // Existing regular `.m3u8` files may be atomically updated; refuse symlinks/dirs.
        match fs::symlink_metadata(&final_path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
                return Err(LibraryWriteError::DestinationNotRegularFile { path: final_path });
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: final_path,
                    source,
                });
            }
        }

        let parent = final_path.parent().ok_or_else(|| LibraryWriteError::Fs {
            path: final_path.clone(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "playlist destination has no parent directory",
            ),
        })?;
        fs::create_dir_all(parent).map_err(|source| LibraryWriteError::Fs {
            path: parent.to_path_buf(),
            source,
        })?;

        let bytes = content.as_bytes();
        let expected_hash = ContentHash::from_blake3(blake3::hash(bytes));
        let expected_size = bytes.len() as u64;

        let (temp_path, temp_file) = create_unique_temp_file(parent, &expected_hash)?;
        let mut guard = TempFileGuard::new(temp_path.clone(), temp_file);

        guard
            .file_mut()?
            .write_all(bytes)
            .map_err(|source| LibraryWriteError::Fs {
                path: temp_path.clone(),
                source,
            })?;
        guard.flush_sync_and_close()?;

        let (reread_hash, reread_bytes) =
            hasher::hash_file(&temp_path).map_err(|source| LibraryWriteError::Fs {
                path: temp_path.clone(),
                source,
            })?;
        if reread_hash != expected_hash || reread_bytes != expected_size {
            return Err(LibraryWriteError::PostWriteVerificationFailed {
                path: final_path,
                expected: expected_hash,
                actual: reread_hash,
                expected_size,
                actual_size: reread_bytes,
            });
        }

        fs::rename(&temp_path, &final_path).map_err(|source| LibraryWriteError::Fs {
            path: final_path,
            source,
        })?;
        guard.disarm();

        Ok(reread_bytes)
    }

    fn resolve_safe_destination(
        &self,
        target_rel: &RelativePath,
    ) -> Result<PathBuf, LibraryWriteError> {
        let candidate = self.resolved_target_root.join(target_rel.to_path_buf());

        // Reject any existing symlink at the destination path itself or along its ancestors inside target_root.
        let mut cursor = self.resolved_target_root.clone();
        for seg in target_rel.components() {
            cursor.push(seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(LibraryWriteError::DestinationNotRegularFile { path: cursor });
                }
                Ok(_) => {}
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    break;
                }
                Err(source) => {
                    return Err(LibraryWriteError::Fs {
                        path: cursor,
                        source,
                    });
                }
            }
        }

        let resolved = artifact_writer::resolve_for_containment(&candidate).map_err(|source| {
            LibraryWriteError::Fs {
                path: candidate.clone(),
                source,
            }
        })?;

        if !resolved.starts_with(&self.resolved_target_root)
            || resolved == self.resolved_target_root
        {
            return Err(LibraryWriteError::DestinationEscapesTargetRoot {
                path: candidate,
                target_root: self.resolved_target_root.clone(),
            });
        }

        for protected in &self.resolved_protected_roots {
            if resolved.starts_with(protected) {
                return Err(LibraryWriteError::TargetOverlapsSourceRoot {
                    target_root: resolved,
                    source_root: protected.clone(),
                });
            }
        }

        Ok(resolved)
    }
}

fn archive_file_verified(
    old_path: &Path,
    resolved_archive_root: &Path,
    rel: &RelativePath,
    expected_hash: ContentHash,
    expected_size: u64,
) -> Result<(), LibraryWriteError> {
    let mut dest_path = resolved_archive_root.join(rel.to_path_buf());
    let mut attempt: u32 = 2;
    loop {
        match fs::symlink_metadata(&dest_path) {
            Ok(meta) if meta.file_type().is_file() => {
                let (existing_hash, existing_size) =
                    hasher::hash_file(&dest_path).map_err(|source| LibraryWriteError::Fs {
                        path: dest_path.clone(),
                        source,
                    })?;
                if existing_hash == expected_hash && existing_size == expected_size {
                    // Identical archived copy already verified.
                    return Ok(());
                }
                let file_name = rel.file_name().unwrap_or("archived");
                let (stem, ext) = match file_name.rfind('.').filter(|&i| i > 0) {
                    Some(i) => (&file_name[..i], &file_name[i..]),
                    None => (file_name, ""),
                };
                let next_name = format!("{stem} ({attempt}){ext}");
                dest_path = resolved_archive_root
                    .join(rel.parent().map(|p| p.to_path_buf()).unwrap_or_default())
                    .join(next_name);
                attempt += 1;
            }
            Ok(_) => {
                return Err(LibraryWriteError::DestinationNotRegularFile { path: dest_path });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: dest_path,
                    source,
                });
            }
        }
    }

    let parent = dest_path.parent().ok_or_else(|| LibraryWriteError::Fs {
        path: dest_path.clone(),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            "archive destination has no parent directory",
        ),
    })?;
    fs::create_dir_all(parent).map_err(|source| LibraryWriteError::Fs {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut src_file = File::open(old_path).map_err(|source| LibraryWriteError::Fs {
        path: old_path.to_path_buf(),
        source,
    })?;
    let (temp_path, temp_file) = create_unique_temp_file(parent, &expected_hash)?;
    let mut guard = TempFileGuard::new(temp_path.clone(), temp_file);
    let (streamed_hash, streamed_bytes) =
        stream_copy_and_hash(&mut src_file, guard.file_mut()?, old_path, &temp_path)?;
    if streamed_bytes != expected_size || streamed_hash != expected_hash {
        return Err(LibraryWriteError::SupersededFileMismatch {
            path: old_path.to_path_buf(),
            expected: expected_hash,
            actual: streamed_hash,
            expected_size,
            actual_size: streamed_bytes,
        });
    }
    guard.flush_sync_and_close()?;

    let (reread_hash, reread_bytes) =
        hasher::hash_file(&temp_path).map_err(|source| LibraryWriteError::Fs {
            path: temp_path.clone(),
            source,
        })?;
    if reread_hash != expected_hash || reread_bytes != expected_size {
        return Err(LibraryWriteError::PostWriteVerificationFailed {
            path: dest_path,
            expected: expected_hash,
            actual: reread_hash,
            expected_size,
            actual_size: reread_bytes,
        });
    }

    fs::rename(&temp_path, &dest_path).map_err(|source| LibraryWriteError::Fs {
        path: dest_path,
        source,
    })?;
    guard.disarm();
    Ok(())
}

fn create_unique_temp_file(
    parent_dir: &Path,
    hash: &ContentHash,
) -> Result<(PathBuf, File), LibraryWriteError> {
    const MAX_TEMP_ATTEMPTS: usize = 1024;
    let pid = std::process::id();
    let short_hash = hash.short_hex();
    let mut last_path = parent_dir.to_path_buf();
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".music_organizer.tmp.{short_hash}.{pid}.{seq}.part");
        let temp_path = parent_dir.join(name);
        match File::create_new(&temp_path) {
            Ok(file) => return Ok((temp_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                last_path = temp_path;
            }
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: temp_path,
                    source,
                });
            }
        }
    }
    Err(LibraryWriteError::Fs {
        path: last_path,
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exhausted temporary filename attempts",
        ),
    })
}

fn stream_copy_and_hash(
    src: &mut File,
    dst: &mut File,
    src_path: &Path,
    dst_path: &Path,
) -> Result<(ContentHash, u64), LibraryWriteError> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; HASH_BUFFER_SIZE];
    let mut total: u64 = 0;

    loop {
        let bytes_read = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: src_path.to_path_buf(),
                    source,
                });
            }
        };

        hasher.update(&buf[..bytes_read]);
        write_all_retry(dst, &buf[..bytes_read], dst_path)?;
        total += bytes_read as u64;
    }

    Ok((ContentHash::from_blake3(hasher.finalize()), total))
}

fn write_all_retry(
    dst: &mut File,
    mut slice: &[u8],
    dst_path: &Path,
) -> Result<(), LibraryWriteError> {
    while !slice.is_empty() {
        match dst.write(slice) {
            Ok(0) => {
                return Err(LibraryWriteError::Fs {
                    path: dst_path.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write whole buffer",
                    ),
                });
            }
            Ok(n) => slice = &slice[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(LibraryWriteError::Fs {
                    path: dst_path.to_path_buf(),
                    source,
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_writer_copies_file_atomically_and_verifies_hash_without_leftover_temps() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let src_dir = tmp.path().join("takeout");
        let target_root = tmp.path().join("unified");
        std::fs::create_dir_all(&src_dir).unwrap();

        let src_file = src_dir.join("track.mp3");
        // Multi-chunk payload (> 64 KiB) to exercise streaming copy loop
        let payload: Vec<u8> = (0..(HASH_BUFFER_SIZE * 2 + 517))
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&src_file, &payload).unwrap();
        let expected_hash = ContentHash::from_blake3(blake3::hash(&payload));

        let writer = LibraryWriter::new(&target_root, &[src_dir]).expect("create writer");
        let rel = RelativePath::new("Pink Floyd/Animals/02 - Dogs.mp3").unwrap();
        let written = writer
            .copy_file_verified(&src_file, &rel, expected_hash, payload.len() as u64)
            .expect("verified copy");

        assert_eq!(written, payload.len() as u64);
        let final_path = target_root.join(rel.to_path_buf());
        assert_eq!(std::fs::read(&final_path).unwrap(), payload);

        // Zero leftover .part temp files in destination album folder
        let entries: Vec<_> = std::fs::read_dir(final_path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["02 - Dogs.mp3"]);
    }

    #[test]
    fn library_writer_aborts_and_cleans_temp_file_on_hash_or_size_mismatch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let src_dir = tmp.path().join("takeout");
        let target_root = tmp.path().join("unified");
        std::fs::create_dir_all(&src_dir).unwrap();

        let src_file = src_dir.join("drifted.mp3");
        std::fs::write(&src_file, b"drifted-content").unwrap();
        let wrong_hash = ContentHash::from_blake3(blake3::hash(b"original-content"));

        let writer = LibraryWriter::new(&target_root, &[src_dir]).expect("create writer");
        let rel = RelativePath::new("Band/Album/01 - Song.mp3").unwrap();

        // Size mismatch
        let err_size = writer
            .copy_file_verified(&src_file, &rel, wrong_hash, 999)
            .expect_err("must reject size mismatch");
        assert!(matches!(
            err_size,
            LibraryWriteError::SourceSizeMismatch { .. }
        ));

        // Hash mismatch (same size)
        let err_hash = writer
            .copy_file_verified(&src_file, &rel, wrong_hash, b"drifted-content".len() as u64)
            .expect_err("must reject hash mismatch");
        assert!(matches!(
            err_hash,
            LibraryWriteError::SourceHashMismatch { .. }
        ));

        // Destination must NOT exist and zero leftover .part files
        let dest_dir = target_root.join("Band/Album");
        let entries: Vec<_> = std::fs::read_dir(&dest_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            entries.is_empty(),
            "expected no leftover files after failure, found {entries:?}"
        );
    }

    #[test]
    fn library_writer_rejects_overlapping_source_roots_existing_dest_and_invalid_playlist_ext() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let src_dir = tmp.path().join("takeout");
        let target_root = tmp.path().join("unified");
        std::fs::create_dir_all(&src_dir).unwrap();

        // Target nested inside source root
        assert!(matches!(
            LibraryWriter::new(&src_dir.join("sub"), std::slice::from_ref(&src_dir)),
            Err(LibraryWriteError::TargetOverlapsSourceRoot { .. })
        ));
        // Source nested inside target root
        assert!(matches!(
            LibraryWriter::new(tmp.path(), std::slice::from_ref(&src_dir)),
            Err(LibraryWriteError::TargetOverlapsSourceRoot { .. })
        ));

        let writer = LibraryWriter::new(&target_root, std::slice::from_ref(&src_dir))
            .expect("create writer");

        // Refuses overwrite if destination already exists
        let rel = RelativePath::new("Band/Album/01 - Song.mp3").unwrap();
        let existing_dest = target_root.join(rel.to_path_buf());
        std::fs::create_dir_all(existing_dest.parent().unwrap()).unwrap();
        std::fs::write(&existing_dest, b"foreign-bytes").unwrap();

        let src_file = src_dir.join("song.mp3");
        std::fs::write(&src_file, b"new-bytes").unwrap();
        let hash = ContentHash::from_blake3(blake3::hash(b"new-bytes"));
        assert!(matches!(
            writer.copy_file_verified(&src_file, &rel, hash, 9),
            Err(LibraryWriteError::DestinationAlreadyExists { .. })
        ));
        assert_eq!(std::fs::read(&existing_dest).unwrap(), b"foreign-bytes");

        // Playlist writer rejects non-.m3u8 extensions and writes/updates .m3u8 atomically
        let bad_pl = RelativePath::new("Playlists/Mix.mp3").unwrap();
        assert!(matches!(
            writer.write_playlist_atomic(&bad_pl, "#EXTM3U\n"),
            Err(LibraryWriteError::InvalidPlaylistExtension { .. })
        ));

        let good_pl = RelativePath::new("Playlists/Mix.m3u8").unwrap();
        let content1 = "#EXTM3U\n../Band/Album/01 - Song.mp3\n";
        let n1 = writer
            .write_playlist_atomic(&good_pl, content1)
            .expect("write playlist");
        assert_eq!(n1, content1.len() as u64);
        assert_eq!(
            std::fs::read_to_string(target_root.join(good_pl.to_path_buf())).unwrap(),
            content1
        );

        // Updating an existing regular .m3u8 succeeds atomically
        let content2 = "#EXTM3U\n../Band/Album/02 - Track.mp3\n";
        writer
            .write_playlist_atomic(&good_pl, content2)
            .expect("update playlist");
        assert_eq!(
            std::fs::read_to_string(target_root.join(good_pl.to_path_buf())).unwrap(),
            content2
        );
    }

    #[cfg(unix)]
    #[test]
    fn library_writer_blocks_symlink_escape_inside_target_root() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        let src_dir = tmp.path().join("takeout");
        let target_root = tmp.path().join("unified");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&target_root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        symlink(&outside, target_root.join("EscapedArtist")).unwrap();
        let writer = LibraryWriter::new(&target_root, std::slice::from_ref(&src_dir))
            .expect("create writer");

        let src_file = src_dir.join("song.mp3");
        std::fs::write(&src_file, b"bytes").unwrap();
        let hash = ContentHash::from_blake3(blake3::hash(b"bytes"));
        let rel = RelativePath::new("EscapedArtist/Album/01.mp3").unwrap();

        let err = writer
            .copy_file_verified(&src_file, &rel, hash, 5)
            .expect_err("must reject symlink inside target root");
        assert!(matches!(
            err,
            LibraryWriteError::DestinationNotRegularFile { .. }
        ));
        assert!(!outside.join("Album/01.mp3").exists());
    }
}
