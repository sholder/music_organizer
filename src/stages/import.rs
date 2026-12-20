use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::cli::{
    AnalyzeArgs, EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, ExecuteArgs, ImportArgs, PlanArgs,
};
use crate::domain::analysis::AnalysisCatalog;
use crate::domain::plan::MigrationPlan;
use crate::domain::time::Timestamp;
use crate::io::IoError;
use crate::io::artifact_writer::ArtifactWriter;
use crate::stages::analyze::{self, AnalyzeError};
use crate::stages::execute::{self, ExecuteError, ExecutionResult};
use crate::stages::plan::{self, PlanError};

/// Errors returned by the convenience `import` workflow (chaining Stages 1–3).
#[derive(Debug, Error)]
pub enum ImportError {
    #[error(transparent)]
    Analyze(#[from] AnalyzeError),

    #[error(transparent)]
    Plan(#[from] PlanError),

    #[error(transparent)]
    Execute(#[from] ExecuteError),

    #[error("unable to allocate a unique timestamped run directory under '{work_dir}'")]
    RunDirExhausted { work_dir: PathBuf },

    #[error(transparent)]
    ArtifactWrite(#[from] IoError),
}

impl ImportError {
    /// Maps this error to the corresponding CLI exit code.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Analyze(err) => err.exit_code(),
            Self::Plan(err) => err.exit_code(),
            Self::Execute(err) => err.exit_code(),
            Self::RunDirExhausted { .. } => EXIT_RUNTIME_ERROR,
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

/// Terminal status of an `import` run, carrying the outcome-specific artifacts.
#[derive(Debug, Clone)]
pub enum ImportStatus {
    /// No blockers found and `--apply` was not set; Stage 3 ran in `--dry-run` mode.
    DryRunPreview { execution: ExecutionResult },
    /// Stopped cleanly before Stage 3 because collisions or `_Unsorted/` tracks require review.
    StoppedForReview { starter_overrides_path: PathBuf },
    /// No blockers found and `--apply` was set; Stage 3 executed copies into `--target-root`.
    Applied { execution: ExecutionResult },
}

/// Output summary returned by [`run_import`].
#[derive(Debug, Clone)]
pub struct ImportResult {
    pub status: ImportStatus,
    pub run_dir: PathBuf,
    pub catalog: AnalysisCatalog,
    pub plan: MigrationPlan,
}

/// Computes a collision-free, cross-platform-safe timestamped run directory
/// under `work_dir` (e.g., `import_20261219_205600Z`, or `..._2` if that second
/// was already used).
pub fn allocate_run_dir(work_dir: &Path, created_at: Timestamp) -> Result<PathBuf, ImportError> {
    let base = format!(
        "import_{}",
        created_at.as_datetime().format("%Y%m%d_%H%M%SZ")
    );
    let first = work_dir.join(&base);
    if !first.exists() {
        return Ok(first);
    }
    for n in 2..=10_000u32 {
        let candidate = work_dir.join(format!("{base}_{n}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(ImportError::RunDirExhausted {
        work_dir: work_dir.to_path_buf(),
    })
}

/// Runs the one-command `import` workflow chaining Stages 1–3 into a
/// timestamped subfolder under `args.work_dir`.
///
/// - Defaults to a dry-run preview unless `args.apply` is `true`.
/// - Shares `<work_dir>/target_cache.json` across runs to skip re-hashing
///   unchanged files in `--target-root`.
/// - Stops cleanly before Stage 3 (emitting a starter `overrides.toml`) when
///   collisions or `_Unsorted/` tracks are detected.
pub fn run_import(args: &ImportArgs) -> Result<ImportResult, ImportError> {
    let run_dir = allocate_run_dir(&args.work_dir, Timestamp::now())?;
    let analysis_json = run_dir.join("analysis.json");
    let analysis_report = run_dir.join("analysis_report.md");
    let plan_json = run_dir.join("plan.json");
    let plan_report = run_dir.join("plan_report.md");
    let execution_log = run_dir.join("execution_log.jsonl");
    let execution_report = run_dir.join("execution_report.md");
    let target_cache = args.work_dir.join("target_cache.json");

    // Stage 1: analyze (read-only on sources and target library)
    let analyze_args = AnalyzeArgs {
        takeout: Vec::new(),
        existing_library: args.source.clone(),
        target_library: Some(args.target_root.clone()),
        target_cache: Some(target_cache),
        verify_target_hashes: false,
        output: analysis_json.clone(),
        report: analysis_report,
    };
    let catalog = analyze::run_analyze(&analyze_args)?;

    // Stage 2: plan (read-only)
    let plan_args = PlanArgs {
        analysis: analysis_json,
        target_root: args.target_root.clone(),
        overrides: None,
        unsorted_dir: args.unsorted_dir.clone(),
        use_takeout_csv: false,
        allow_quality_upgrades: false,
        init_overrides: None,
        output: plan_json.clone(),
        report: plan_report,
    };
    let migration_plan = plan::run_plan(&plan_args)?;

    // Clean review gate: never auto-execute when collisions or unsorted tracks exist.
    if migration_plan.summary.collision_count > 0 || migration_plan.summary.unsorted_count > 0 {
        let overrides_path = run_dir.join("overrides.toml");
        let protected_roots: Vec<PathBuf> = catalog
            .roots
            .iter()
            .map(|r| r.root_path.clone())
            .chain(std::iter::once(args.target_root.clone()))
            .collect();
        let writer = ArtifactWriter::new(protected_roots);
        let starter_toml = plan::render_starter_overrides(&migration_plan);
        writer.write_starter_overrides_new(&overrides_path, &starter_toml)?;

        return Ok(ImportResult {
            status: ImportStatus::StoppedForReview {
                starter_overrides_path: overrides_path,
            },
            run_dir,
            catalog,
            plan: migration_plan,
        });
    }

    // Stage 3: execute (dry-run preview unless --apply is set)
    let execute_args = ExecuteArgs {
        plan: plan_json,
        dry_run: !args.apply,
        archive_replaced: None,
        space_margin_mb: args.space_margin_mb,
        log: execution_log,
        report: execution_report,
    };
    let execution = execute::run_execute(&execute_args)?;
    let status = if args.apply {
        ImportStatus::Applied { execution }
    } else {
        ImportStatus::DryRunPreview { execution }
    };

    Ok(ImportResult {
        status,
        run_dir,
        catalog,
        plan: migration_plan,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_run_dir_uses_filesystem_safe_timestamp_and_avoids_collisions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ts = Timestamp::parse_rfc3339("2026-12-19T20:56:00Z").unwrap();

        let dir1 = allocate_run_dir(tmp.path(), ts).unwrap();
        assert_eq!(dir1.file_name().unwrap(), "import_20261219_205600Z");
        std::fs::create_dir_all(&dir1).unwrap();

        let dir2 = allocate_run_dir(tmp.path(), ts).unwrap();
        assert_eq!(dir2.file_name().unwrap(), "import_20261219_205600Z_2");
        std::fs::create_dir_all(&dir2).unwrap();

        let dir3 = allocate_run_dir(tmp.path(), ts).unwrap();
        assert_eq!(dir3.file_name().unwrap(), "import_20261219_205600Z_3");
    }
}
