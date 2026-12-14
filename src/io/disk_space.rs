use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::IoError;

/// Read-only abstraction for querying available disk space on a destination volume.
///
/// Allows Stage 3 pre-flight checks to be tested hermetically with simulated
/// space budgets without filling a real filesystem.
pub trait DiskSpaceProvider {
    /// Returns available free bytes on the filesystem containing `target_root`
    /// (walking up to the nearest existing ancestor directory if `target_root`
    /// has not been created yet).
    fn available_bytes(&self, target_root: &Path) -> Result<u64, IoError>;
}

/// System implementation backed by `fs4::available_space`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDiskSpace;

impl DiskSpaceProvider for SystemDiskSpace {
    fn available_bytes(&self, target_root: &Path) -> Result<u64, IoError> {
        available_bytes(target_root)
    }
}

/// Queries available free bytes on the volume that will host `target_root`.
///
/// If `target_root` does not exist yet, walks up its ancestors to find the
/// nearest existing directory. Fails clearly if the nearest existing ancestor
/// is not a directory or no existing ancestor can be found.
pub fn available_bytes(target_root: &Path) -> Result<u64, IoError> {
    let probe_dir = find_existing_ancestor_dir(target_root)?;
    fs4::available_space(&probe_dir).map_err(|source| IoError::Fs {
        path: probe_dir,
        source,
    })
}

/// Finds `target_root` if it exists as a directory, or walks up its ancestors
/// to find the nearest existing directory.
pub fn find_existing_ancestor_dir(target_root: &Path) -> Result<PathBuf, IoError> {
    let normalized = if target_root.is_absolute() {
        target_root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| IoError::Fs {
                path: target_root.to_path_buf(),
                source,
            })?
            .join(target_root)
    };

    for candidate in normalized.ancestors() {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        match fs::metadata(candidate) {
            Ok(meta) if meta.is_dir() => return Ok(candidate.to_path_buf()),
            Ok(_) => {
                return Err(IoError::Fs {
                    path: candidate.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "destination path or ancestor is not a directory",
                    ),
                });
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(source) => {
                return Err(IoError::Fs {
                    path: candidate.to_path_buf(),
                    source,
                });
            }
        }
    }

    Err(IoError::Fs {
        path: target_root.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::NotFound,
            "no existing ancestor directory found for target root",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_bytes_queries_existing_and_nonexistent_nested_target_roots() {
        let tmp = tempfile::tempdir().expect("tempdir");

        let direct = available_bytes(tmp.path()).expect("query existing dir");
        assert!(direct > 0, "expected positive available space on tempdir");

        let nested = tmp.path().join("future_drive/nested/UnifiedLibrary");
        let via_ancestor = available_bytes(&nested).expect("query via existing ancestor");
        assert!(via_ancestor > 0);
        assert_eq!(
            find_existing_ancestor_dir(&nested).expect("find ancestor"),
            tmp.path()
        );
    }

    #[test]
    fn available_bytes_rejects_regular_file_target_or_ancestor() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file_path = tmp.path().join("not_a_dir");
        std::fs::write(&file_path, b"hello").unwrap();

        let direct_err = available_bytes(&file_path).expect_err("file target must fail");
        assert!(matches!(direct_err, IoError::Fs { .. }));

        let under_file = file_path.join("child/dir");
        let nested_err = available_bytes(&under_file).expect_err("file ancestor must fail");
        assert!(matches!(nested_err, IoError::Fs { .. }));
    }
}
