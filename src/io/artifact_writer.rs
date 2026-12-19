use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use crate::domain::analysis::AnalysisCatalog;
use crate::domain::execution::ExecutionEvent;
use crate::domain::plan::MigrationPlan;
use crate::domain::target_cache::TargetLibraryCache;

use super::IoError;

const MAX_SYMLINK_HOPS: usize = 40;

/// Validated append-only writer for Stage 3 `execution_log.jsonl`.
///
/// Created via [`ArtifactWriter::open_execution_log`], which validates `.jsonl`
/// extension and containment outside all protected roots once before opening the
/// file handle so high-volume loops append in O(1) without repeated path resolution.
#[derive(Debug)]
pub struct ExecutionLogWriter {
    path: PathBuf,
    file: File,
}

impl ExecutionLogWriter {
    /// Appends a single [`ExecutionEvent`] JSONL line and flushes it to the OS.
    pub fn append_event(&mut self, event: &ExecutionEvent) -> Result<(), IoError> {
        let line = event.to_jsonl_line()?;
        writeln!(self.file, "{line}")
            .and_then(|()| self.file.flush())
            .map_err(|source| IoError::Fs {
                path: self.path.clone(),
                source,
            })
    }
}

/// Restricted writer for Stage 1/2/3 non-music artifacts (`analysis.json`,
/// `plan.json`, `overrides.toml`, `*_report.md`, `execution_log.jsonl`).
///
/// Enforces two safety invariants before every write:
/// 1. The destination filename must match the exact expected artifact extension
///    (`.json`, `.toml`, `.md`, or `.jsonl`), rejecting audio, image, and playlist files.
/// 2. The destination path must never equal or reside inside any protected
///    read-only source root.
#[derive(Debug, Clone)]
pub struct ArtifactWriter {
    protected_roots: Vec<PathBuf>,
}

impl ArtifactWriter {
    /// Creates an [`ArtifactWriter`] guarded against writing inside `protected_roots`.
    pub fn new(protected_roots: Vec<PathBuf>) -> Self {
        Self { protected_roots }
    }

    /// Validates that `path` is a safe `.json` destination outside all protected source roots.
    pub fn validate_json_path(&self, path: &Path) -> Result<(), IoError> {
        self.validate_destination(path, "json")
    }

    /// Validates that `path` is a safe `.md` destination outside all protected source roots.
    pub fn validate_markdown_path(&self, path: &Path) -> Result<(), IoError> {
        self.validate_destination(path, "md")
    }

    /// Validates that `path` is a safe `.toml` destination outside all protected source roots.
    pub fn validate_toml_path(&self, path: &Path) -> Result<(), IoError> {
        self.validate_destination(path, "toml")
    }

    /// Validates that `path` is a safe `.jsonl` destination outside all protected source roots.
    pub fn validate_jsonl_path(&self, path: &Path) -> Result<(), IoError> {
        self.validate_destination(path, "jsonl")
    }

    /// Writes a versioned Stage 1 [`AnalysisCatalog`] to a `.json` file.
    pub fn write_analysis_catalog(
        &self,
        path: &Path,
        catalog: &AnalysisCatalog,
    ) -> Result<(), IoError> {
        self.validate_json_path(path)?;
        let json = catalog.to_json_pretty()?;
        self.write_text_file(path, &format!("{json}\n"))
    }

    /// Writes a versioned Stage 1 [`TargetLibraryCache`] to a `.json` file.
    pub fn write_target_cache(
        &self,
        path: &Path,
        cache: &TargetLibraryCache,
    ) -> Result<(), IoError> {
        self.validate_json_path(path)?;
        let json = cache.to_json_pretty()?;
        self.write_text_file(path, &format!("{json}\n"))
    }

    /// Writes a versioned Stage 2 [`MigrationPlan`] to a `.json` file.
    pub fn write_migration_plan(&self, path: &Path, plan: &MigrationPlan) -> Result<(), IoError> {
        self.validate_json_path(path)?;
        let json = plan.to_json_pretty()?;
        self.write_text_file(path, &format!("{json}\n"))
    }

    /// Writes a Stage 1/2/3 human-readable Markdown report to a `.md` file.
    pub fn write_markdown_report(&self, path: &Path, markdown: &str) -> Result<(), IoError> {
        self.validate_markdown_path(path)?;
        self.write_text_file(path, markdown)
    }

    /// Writes a commented starter `overrides.toml` file, refusing to overwrite
    /// an existing file to protect prior manual edits.
    pub fn write_starter_overrides_new(
        &self,
        path: &Path,
        toml_content: &str,
    ) -> Result<(), IoError> {
        self.validate_toml_path(path)?;
        self.ensure_parent_dir(path)?;

        let mut file = File::create_new(path).map_err(|source| {
            if source.kind() == std::io::ErrorKind::AlreadyExists {
                IoError::OverridesAlreadyExists {
                    path: path.to_path_buf(),
                }
            } else {
                IoError::Fs {
                    path: path.to_path_buf(),
                    source,
                }
            }
        })?;
        file.write_all(toml_content.as_bytes())
            .and_then(|()| file.flush())
            .map_err(|source| IoError::Fs {
                path: path.to_path_buf(),
                source,
            })
    }

    /// Validates `path` and opens an append-only [`ExecutionLogWriter`] handle once
    /// so Stage 3 execution loops can log events without repeated path canonicalization
    /// or file open/close overhead.
    pub fn open_execution_log(&self, path: &Path) -> Result<ExecutionLogWriter, IoError> {
        self.validate_destination(path, "jsonl")?;
        self.ensure_parent_dir(path)?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|source| IoError::Fs {
                path: path.to_path_buf(),
                source,
            })?;
        Ok(ExecutionLogWriter {
            path: path.to_path_buf(),
            file,
        })
    }

    /// Appends a single JSONL [`ExecutionEvent`] line to a `.jsonl` log file and flushes it.
    pub fn append_execution_event(
        &self,
        path: &Path,
        event: &ExecutionEvent,
    ) -> Result<(), IoError> {
        self.open_execution_log(path)?.append_event(event)
    }

    fn validate_destination(&self, path: &Path, expected_ext: &'static str) -> Result<(), IoError> {
        let actual_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if actual_ext.as_deref() != Some(expected_ext) {
            return Err(IoError::InvalidArtifactExtension {
                path: path.to_path_buf(),
                expected: expected_ext,
            });
        }

        let resolved_dest = resolve_for_containment(path).map_err(|source| IoError::Fs {
            path: path.to_path_buf(),
            source,
        })?;

        for root in &self.protected_roots {
            let resolved_root = resolve_for_containment(root).map_err(|source| IoError::Fs {
                path: root.clone(),
                source,
            })?;
            if resolved_dest.starts_with(&resolved_root) {
                return Err(IoError::ArtifactInsideSourceRoot {
                    path: path.to_path_buf(),
                    root: root.clone(),
                });
            }
        }

        Ok(())
    }

    fn ensure_parent_dir(&self, path: &Path) -> Result<(), IoError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| IoError::Fs {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        Ok(())
    }

    fn write_text_file(&self, path: &Path, content: &str) -> Result<(), IoError> {
        self.ensure_parent_dir(path)?;
        fs::write(path, content.as_bytes()).map_err(|source| IoError::Fs {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// Resolves `path` (which may contain non-existent components or symlinks,
/// including dangling symlinks) left-to-right matching OS kernel path resolution
/// so `symlink/..` traversals and dangling symlinks cannot bypass containment checks.
pub(crate) fn resolve_for_containment(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = if path.is_absolute() {
        PathBuf::new()
    } else {
        fs::canonicalize(std::env::current_dir()?)?
    };

    let mut queue: VecDeque<std::ffi::OsString> = VecDeque::new();
    enqueue_components(&mut queue, path);

    let mut symlink_hops: usize = 0;

    while let Some(raw_comp) = queue.pop_front() {
        let comp_path = Path::new(&raw_comp);
        match comp_path.components().next() {
            Some(Component::Prefix(prefix)) => {
                resolved.push(prefix.as_os_str());
            }
            Some(Component::RootDir) => {
                resolved.push(comp_path);
            }
            Some(Component::CurDir) => {}
            Some(Component::ParentDir) => {
                resolved.pop();
            }
            Some(Component::Normal(seg)) => {
                resolved.push(seg);
                match fs::symlink_metadata(&resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        symlink_hops += 1;
                        if symlink_hops > MAX_SYMLINK_HOPS {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "too many levels of symbolic links",
                            ));
                        }
                        let target = fs::read_link(&resolved)?;
                        if target.is_absolute() {
                            resolved = PathBuf::new();
                        } else {
                            resolved.pop();
                        }
                        prepend_components(&mut queue, &target);
                    }
                    Ok(_) => {
                        resolved = fs::canonicalize(&resolved)?;
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) => {}
                    Err(err) => return Err(err),
                }
            }
            None => {}
        }
    }

    Ok(resolved)
}

fn enqueue_components(queue: &mut VecDeque<std::ffi::OsString>, path: &Path) {
    for comp in path.components() {
        queue.push_back(comp.as_os_str().to_os_string());
    }
}

fn prepend_components(queue: &mut VecDeque<std::ffi::OsString>, path: &Path) {
    let comps: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    for comp in comps.into_iter().rev() {
        queue.push_front(comp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::execution::{ExecutionItemKind, ExecutionOutcome};
    use crate::domain::ids::RelativePath;
    use crate::domain::time::Timestamp;

    #[test]
    fn artifact_writer_writes_analysis_json_and_markdown_report() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let source_root = tmp.path().join("source");
        std::fs::create_dir_all(&source_root).unwrap();

        let out_dir = tmp.path().join("out");
        let writer = ArtifactWriter::new(vec![source_root]);

        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let catalog = AnalysisCatalog::new(ts);
        let json_path = out_dir.join("analysis.json");
        writer
            .write_analysis_catalog(&json_path, &catalog)
            .expect("write analysis.json");

        let raw_json = std::fs::read_to_string(&json_path).unwrap();
        assert_eq!(AnalysisCatalog::from_json_str(&raw_json).unwrap(), catalog);

        let md_path = out_dir.join("analysis_report.md");
        writer
            .write_markdown_report(&md_path, "# Analysis Report\n")
            .expect("write report");
        assert_eq!(
            std::fs::read_to_string(&md_path).unwrap(),
            "# Analysis Report\n"
        );
    }

    #[test]
    fn artifact_writer_rejects_disallowed_or_mismatched_extensions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let writer = ArtifactWriter::new(Vec::new());
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let catalog = AnalysisCatalog::new(ts);

        let bad_paths = [
            tmp.path().join("song.mp3"),
            tmp.path().join("cover.jpg"),
            tmp.path().join("mix.m3u8"),
            tmp.path().join("analysis.txt"),
            tmp.path().join("no_extension"),
        ];

        let mut failures = Vec::new();
        for bad in &bad_paths {
            if !matches!(
                writer.write_analysis_catalog(bad, &catalog),
                Err(IoError::InvalidArtifactExtension { .. })
            ) {
                failures.push(format!("expected InvalidArtifactExtension for {bad:?}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn artifact_writer_refuses_paths_inside_protected_source_roots() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let source_root = tmp.path().join("Takeout");
        let nested_dir = source_root.join("YouTube Music");
        std::fs::create_dir_all(&nested_dir).unwrap();

        let writer = ArtifactWriter::new(vec![source_root.clone()]);
        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let catalog = AnalysisCatalog::new(ts);

        // Direct child inside source root
        let inside = source_root.join("analysis.json");
        assert!(matches!(
            writer.write_analysis_catalog(&inside, &catalog),
            Err(IoError::ArtifactInsideSourceRoot { .. })
        ));

        // Non-existent nested subdir inside source root
        let deep = nested_dir.join("new_sub/report.md");
        assert!(matches!(
            writer.write_markdown_report(&deep, "# Hi\n"),
            Err(IoError::ArtifactInsideSourceRoot { .. })
        ));

        // Traversal trick back into source root
        let traversal = tmp
            .path()
            .join("out")
            .join("..")
            .join("Takeout")
            .join("analysis.json");
        assert!(matches!(
            writer.write_analysis_catalog(&traversal, &catalog),
            Err(IoError::ArtifactInsideSourceRoot { .. })
        ));
    }

    #[test]
    fn artifact_writer_refuses_to_overwrite_existing_overrides_toml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let writer = ArtifactWriter::new(Vec::new());
        let path = tmp.path().join("overrides.toml");

        writer
            .write_starter_overrides_new(&path, "schema_version = 1\n")
            .expect("first write succeeds");
        let err = writer
            .write_starter_overrides_new(&path, "schema_version = 1\n# changed\n")
            .expect_err("must not overwrite existing overrides.toml");
        assert!(matches!(err, IoError::OverridesAlreadyExists { .. }));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "schema_version = 1\n"
        );
    }

    #[test]
    fn artifact_writer_appends_execution_log_jsonl() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let writer = ArtifactWriter::new(Vec::new());
        let log_path = tmp.path().join("execution_log.jsonl");
        let ts = Timestamp::parse_rfc3339("2026-06-03T12:00:00Z").unwrap();

        let e1 = ExecutionEvent {
            timestamp: ts,
            kind: ExecutionItemKind::Audio,
            target_rel_path: RelativePath::new("A/B/01.mp3").unwrap(),
            source_path: None,
            content_hash: None,
            bytes_written: Some(100),
            outcome: ExecutionOutcome::Copied,
            error: None,
        };
        let e2 = ExecutionEvent {
            timestamp: ts,
            kind: ExecutionItemKind::Playlist,
            target_rel_path: RelativePath::new("Playlists/Mix.m3u8").unwrap(),
            source_path: None,
            content_hash: None,
            bytes_written: Some(50),
            outcome: ExecutionOutcome::Written,
            error: None,
        };

        writer.append_execution_event(&log_path, &e1).unwrap();
        let mut log_writer = writer.open_execution_log(&log_path).unwrap();
        log_writer.append_event(&e2).unwrap();
        drop(log_writer);

        let contents = std::fs::read_to_string(&log_path).unwrap();
        let lines: Vec<_> = contents.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(ExecutionEvent::from_jsonl_line(lines[0]).unwrap(), e1);
        assert_eq!(ExecutionEvent::from_jsonl_line(lines[1]).unwrap(), e2);
    }

    #[cfg(unix)]
    #[test]
    fn artifact_writer_blocks_symlink_root_traversal_dangling_target_and_cycles() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        let real_source = tmp.path().join("RealTakeout");
        let sub_dir = real_source.join("sub");
        let out_dir = tmp.path().join("out");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let ts = Timestamp::parse_rfc3339("2026-06-01T12:00:00Z").unwrap();
        let catalog = AnalysisCatalog::new(ts);

        // (a) Source root passed via symlink
        let linked_root = tmp.path().join("LinkedTakeout");
        symlink(&real_source, &linked_root).unwrap();
        let writer_via_link = ArtifactWriter::new(vec![linked_root]);
        assert!(matches!(
            writer_via_link.write_analysis_catalog(&real_source.join("analysis.json"), &catalog),
            Err(IoError::ArtifactInsideSourceRoot { .. })
        ));

        let writer = ArtifactWriter::new(vec![real_source.clone()]);

        // (b) Symlink into protected subdir followed by `..`
        let link_to_sub = out_dir.join("link_sub");
        symlink(&sub_dir, &link_to_sub).unwrap();
        let escaped_via_dotdot = link_to_sub.join("..").join("analysis.json");
        assert!(matches!(
            writer.write_analysis_catalog(&escaped_via_dotdot, &catalog),
            Err(IoError::ArtifactInsideSourceRoot { .. })
        ));
        assert!(!real_source.join("analysis.json").exists());

        // (c) Dangling symlink at destination pointing into protected root
        let dangling_dest = out_dir.join("dangling.json");
        symlink(
            real_source.join("created_via_dangling.json"),
            &dangling_dest,
        )
        .unwrap();
        assert!(matches!(
            writer.write_analysis_catalog(&dangling_dest, &catalog),
            Err(IoError::ArtifactInsideSourceRoot { .. })
        ));
        assert!(!real_source.join("created_via_dangling.json").exists());

        // (d) Symlink loop fails cleanly with Fs error rather than looping forever
        let loop_a = out_dir.join("loop_a");
        let loop_b = out_dir.join("loop_b");
        symlink(&loop_b, &loop_a).unwrap();
        symlink(&loop_a, &loop_b).unwrap();
        assert!(matches!(
            writer.write_analysis_catalog(&loop_a.join("analysis.json"), &catalog),
            Err(IoError::Fs { .. })
        ));
    }
}
