use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use thiserror::Error;

/// Exit code when all operations succeed.
pub const EXIT_OK: u8 = 0;
/// Exit code for pre-flight failures or runtime/item failures.
pub const EXIT_RUNTIME_ERROR: u8 = 1;
/// Exit code for invalid CLI arguments, unreadable inputs, schema errors, or invalid overrides.
pub const EXIT_USAGE_OR_INPUT_ERROR: u8 = 2;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CliValidationError {
    #[error("analyze requires at least one --takeout or --existing-library directory")]
    MissingAnalyzeSources,

    #[error("import requires at least one --source directory")]
    MissingImportSources,

    #[error("invalid {flag}: path must not be empty")]
    EmptyPath { flag: &'static str },

    #[error("invalid --unsorted-dir '{value}': {reason}")]
    InvalidUnsortedDir { value: String, reason: String },
}

/// Consolidate YouTube Music Takeout exports and an existing album library into
/// a unified cross-platform `<Artist>/<Album>/` music library.
#[derive(Debug, Parser)]
#[command(name = "music_organizer", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Stage 1 (read-only): scan roots, hash audio/art, probe tags, and parse Takeout CSVs.
    Analyze(AnalyzeArgs),
    /// Stage 2 (read-only): compute a deterministic migration plan and anomaly report.
    Plan(PlanArgs),
    /// Stage 3 (destination writes only): verify pre-flight checks and execute a migration plan.
    Execute(ExecuteArgs),
    /// Convenience workflow: chain Stages 1–3 into a timestamped folder under `--work-dir`.
    Import(ImportArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct AnalyzeArgs {
    /// Extracted Google Takeout root directory (repeatable).
    #[arg(long = "takeout", value_name = "DIR")]
    pub takeout: Vec<PathBuf>,

    /// Existing local `<Album>/` music library root directory (repeatable).
    #[arg(long = "existing-library", value_name = "DIR")]
    pub existing_library: Vec<PathBuf>,

    /// Optional existing unified target library to catalog for incremental runs.
    #[arg(long = "target-library", value_name = "DIR")]
    pub target_library: Option<PathBuf>,

    /// Optional JSON cache file (stored outside all libraries) to skip re-hashing
    /// unchanged files in `--target-library` on incremental runs.
    #[arg(long = "target-cache", value_name = "FILE")]
    pub target_cache: Option<PathBuf>,

    /// Force full BLAKE3 re-hashing of `--target-library` even when `--target-cache`
    /// contains matching entries.
    #[arg(long = "verify-target-hashes", default_value_t = false)]
    pub verify_target_hashes: bool,

    /// Path to write the Stage 1 analysis JSON catalog.
    #[arg(long = "output", value_name = "FILE", default_value = "analysis.json")]
    pub output: PathBuf,

    /// Path to write the human-readable Stage 1 Markdown report.
    #[arg(
        long = "report",
        value_name = "FILE",
        default_value = "analysis_report.md"
    )]
    pub report: PathBuf,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PlanArgs {
    /// Path to the Stage 1 `analysis.json` catalog.
    #[arg(long = "analysis", value_name = "FILE")]
    pub analysis: PathBuf,

    /// Destination root directory for the unified music library.
    #[arg(long = "target-root", value_name = "DIR")]
    pub target_root: PathBuf,

    /// Optional `overrides.toml` file for manual metadata, collision, or playlist overrides.
    #[arg(long = "overrides", value_name = "FILE")]
    pub overrides: Option<PathBuf>,

    /// Top-level folder name inside `--target-root` for tracks missing Artist or Album.
    #[arg(
        long = "unsorted-dir",
        value_name = "NAME",
        default_value = "_Unsorted"
    )]
    pub unsorted_dir: String,

    /// Fill missing embedded tags (`artist`, `album`, `title`) from exact Takeout companion CSV matches.
    #[arg(long = "use-takeout-csv", default_value_t = false)]
    pub use_takeout_csv: bool,

    /// Plan explicit replacement operations when a higher-quality source supersedes
    /// a lower-quality file already in `--target-root` (requires `--archive-replaced`
    /// during `execute`).
    #[arg(long = "allow-quality-upgrades", default_value_t = false)]
    pub allow_quality_upgrades: bool,

    /// Optional path to generate a commented starter `overrides.toml` (refuses to overwrite).
    #[arg(long = "init-overrides", value_name = "FILE")]
    pub init_overrides: Option<PathBuf>,

    /// Path to write the Stage 2 `plan.json` artifact.
    #[arg(long = "output", value_name = "FILE", default_value = "plan.json")]
    pub output: PathBuf,

    /// Path to write the human-readable Stage 2 Markdown anomaly report.
    #[arg(long = "report", value_name = "FILE", default_value = "plan_report.md")]
    pub report: PathBuf,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ExecuteArgs {
    /// Path to the Stage 2 `plan.json` execution plan.
    #[arg(long = "plan", value_name = "FILE")]
    pub plan: PathBuf,

    /// Run all pre-flight checks and report actions without writing to the target library.
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Separate archive directory where superseded lower-quality files are moved
    /// (with BLAKE3 verification) when executing planned quality upgrades.
    #[arg(long = "archive-replaced", value_name = "DIR")]
    pub archive_replaced: Option<PathBuf>,

    /// Extra free-space safety margin in MiB required on the destination volume.
    #[arg(long = "space-margin-mb", value_name = "MB", default_value_t = 100)]
    pub space_margin_mb: u64,

    /// Path to append per-item JSONL execution events.
    #[arg(
        long = "log",
        value_name = "FILE",
        default_value = "execution_log.jsonl"
    )]
    pub log: PathBuf,

    /// Path to write the final Stage 3 Markdown execution report.
    #[arg(
        long = "report",
        value_name = "FILE",
        default_value = "execution_report.md"
    )]
    pub report: PathBuf,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ImportArgs {
    /// Incoming album/purchase directory to import (repeatable).
    #[arg(long = "source", value_name = "DIR", required = true)]
    pub source: Vec<PathBuf>,

    /// Destination root directory for the unified music library.
    #[arg(long = "target-root", value_name = "DIR")]
    pub target_root: PathBuf,

    /// Working directory where timestamped import run artifacts are written.
    #[arg(long = "work-dir", value_name = "DIR")]
    pub work_dir: PathBuf,

    /// Execute copies into `--target-root` (default is a dry-run preview).
    #[arg(long = "apply", default_value_t = false)]
    pub apply: bool,

    /// Top-level folder name inside `--target-root` for tracks missing Artist or Album.
    #[arg(
        long = "unsorted-dir",
        value_name = "NAME",
        default_value = "_Unsorted"
    )]
    pub unsorted_dir: String,

    /// Extra free-space safety margin in MiB required on the destination volume.
    #[arg(long = "space-margin-mb", value_name = "MB", default_value_t = 100)]
    pub space_margin_mb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatedCommand {
    Analyze(AnalyzeArgs),
    Plan(PlanArgs),
    Execute(ExecuteArgs),
    Import(ImportArgs),
}

impl Cli {
    /// Validates semantic CLI invariants that `clap` cannot express structurally
    /// (such as non-empty paths, at least one Stage 1 source root, and a safe,
    /// non-reserved `--unsorted-dir` segment name).
    pub fn into_validated(self) -> Result<ValidatedCommand, CliValidationError> {
        match self.command {
            Command::Analyze(args) => {
                if args.takeout.is_empty() && args.existing_library.is_empty() {
                    return Err(CliValidationError::MissingAnalyzeSources);
                }
                for path in &args.takeout {
                    ensure_non_empty_path("--takeout", path)?;
                }
                for path in &args.existing_library {
                    ensure_non_empty_path("--existing-library", path)?;
                }
                if let Some(path) = &args.target_library {
                    ensure_non_empty_path("--target-library", path)?;
                }
                if let Some(path) = &args.target_cache {
                    ensure_non_empty_path("--target-cache", path)?;
                }
                ensure_non_empty_path("--output", &args.output)?;
                ensure_non_empty_path("--report", &args.report)?;
                Ok(ValidatedCommand::Analyze(args))
            }
            Command::Plan(mut args) => {
                ensure_non_empty_path("--analysis", &args.analysis)?;
                ensure_non_empty_path("--target-root", &args.target_root)?;
                if let Some(path) = &args.overrides {
                    ensure_non_empty_path("--overrides", path)?;
                }
                if let Some(path) = &args.init_overrides {
                    ensure_non_empty_path("--init-overrides", path)?;
                }
                ensure_non_empty_path("--output", &args.output)?;
                ensure_non_empty_path("--report", &args.report)?;

                args.unsorted_dir = validate_unsorted_dir_arg(args.unsorted_dir)?;
                Ok(ValidatedCommand::Plan(args))
            }
            Command::Execute(args) => {
                ensure_non_empty_path("--plan", &args.plan)?;
                if let Some(path) = &args.archive_replaced {
                    ensure_non_empty_path("--archive-replaced", path)?;
                }
                ensure_non_empty_path("--log", &args.log)?;
                ensure_non_empty_path("--report", &args.report)?;
                Ok(ValidatedCommand::Execute(args))
            }
            Command::Import(mut args) => {
                if args.source.is_empty() {
                    return Err(CliValidationError::MissingImportSources);
                }
                for path in &args.source {
                    ensure_non_empty_path("--source", path)?;
                }
                ensure_non_empty_path("--target-root", &args.target_root)?;
                ensure_non_empty_path("--work-dir", &args.work_dir)?;
                args.unsorted_dir = validate_unsorted_dir_arg(args.unsorted_dir)?;
                Ok(ValidatedCommand::Import(args))
            }
        }
    }
}

fn validate_unsorted_dir_arg(raw: String) -> Result<String, CliValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliValidationError::InvalidUnsortedDir {
            value: raw,
            reason: "directory name must not be empty".to_string(),
        });
    }
    if trimmed.chars().all(|c| c == '.' || c.is_whitespace()) {
        return Err(CliValidationError::InvalidUnsortedDir {
            value: raw,
            reason: "directory name must not consist only of dots".to_string(),
        });
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\') || c.is_control())
    {
        return Err(CliValidationError::InvalidUnsortedDir {
            value: raw,
            reason: "directory name must be a single path segment without separators or control characters".to_string(),
        });
    }
    let sanitized = crate::sanitize::sanitize_segment(trimmed);
    if crate::sanitize::CaseFoldedPath::from_str_segment(&sanitized).as_str() == "playlists" {
        return Err(CliValidationError::InvalidUnsortedDir {
            value: raw,
            reason: "directory name collides with reserved 'Playlists' folder".to_string(),
        });
    }
    Ok(sanitized)
}

fn ensure_non_empty_path(flag: &'static str, path: &Path) -> Result<(), CliValidationError> {
    if path.as_os_str().is_empty() {
        return Err(CliValidationError::EmptyPath { flag });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyze_parses_multiple_takeouts_and_defaults() {
        let cli = Cli::try_parse_from([
            "music_organizer",
            "analyze",
            "--takeout",
            "Takeout",
            "--takeout",
            "Takeout 2",
            "--existing-library",
            "OldLib",
            "--target-library",
            "Unified",
        ])
        .expect("parse analyze");

        let ValidatedCommand::Analyze(args) = cli.into_validated().expect("validate analyze")
        else {
            panic!("expected Analyze variant");
        };

        assert_eq!(
            args.takeout,
            vec![PathBuf::from("Takeout"), PathBuf::from("Takeout 2")]
        );
        assert_eq!(args.existing_library, vec![PathBuf::from("OldLib")]);
        assert_eq!(args.target_library, Some(PathBuf::from("Unified")));
        assert_eq!(args.target_cache, None);
        assert!(!args.verify_target_hashes);
        assert_eq!(args.output, PathBuf::from("analysis.json"));
        assert_eq!(args.report, PathBuf::from("analysis_report.md"));

        let cli_cached = Cli::try_parse_from([
            "music_organizer",
            "analyze",
            "--takeout",
            "Takeout",
            "--target-library",
            "Unified",
            "--target-cache",
            "work/target_cache.json",
            "--verify-target-hashes",
        ])
        .expect("parse analyze with target cache flags");
        let ValidatedCommand::Analyze(cached_args) =
            cli_cached.into_validated().expect("validate analyze")
        else {
            panic!("expected Analyze variant");
        };
        assert_eq!(
            cached_args.target_cache,
            Some(PathBuf::from("work/target_cache.json"))
        );
        assert!(cached_args.verify_target_hashes);
    }

    #[test]
    fn analyze_rejects_missing_sources() {
        let cli = Cli::try_parse_from(["music_organizer", "analyze"]).expect("clap parse");
        let err = cli
            .into_validated()
            .expect_err("must reject analyze without sources");
        assert_eq!(err, CliValidationError::MissingAnalyzeSources);
    }

    #[test]
    fn plan_parses_arguments_and_validates_unsorted_dir() {
        let cli = Cli::try_parse_from([
            "music_organizer",
            "plan",
            "--analysis",
            "analysis.json",
            "--target-root",
            "Unified",
            "--overrides",
            "overrides.toml",
            "--init-overrides",
            "starter.toml",
        ])
        .expect("parse plan");

        let ValidatedCommand::Plan(args) = cli.into_validated().expect("validate plan") else {
            panic!("expected Plan variant");
        };

        assert_eq!(args.analysis, PathBuf::from("analysis.json"));
        assert_eq!(args.target_root, PathBuf::from("Unified"));
        assert_eq!(args.overrides, Some(PathBuf::from("overrides.toml")));
        assert_eq!(args.init_overrides, Some(PathBuf::from("starter.toml")));
        assert_eq!(args.unsorted_dir, "_Unsorted");
        assert!(!args.use_takeout_csv);
        assert_eq!(args.output, PathBuf::from("plan.json"));
        assert_eq!(args.report, PathBuf::from("plan_report.md"));

        let cli_csv = Cli::try_parse_from([
            "music_organizer",
            "plan",
            "--analysis",
            "analysis.json",
            "--target-root",
            "Unified",
            "--use-takeout-csv",
        ])
        .expect("parse plan with --use-takeout-csv");
        let ValidatedCommand::Plan(args_csv) = cli_csv.into_validated().expect("validate plan")
        else {
            panic!("expected Plan variant");
        };
        assert!(args_csv.use_takeout_csv);
    }

    #[test]
    fn plan_rejects_invalid_unsorted_dir_values() {
        let cases = [
            "",
            "   ",
            ".",
            "..",
            "...",
            " . . . ",
            "Playlists",
            "playlists",
            "a/b",
            r"a\b",
            "bad\0dir",
        ];
        let mut failures = Vec::new();
        for bad in cases {
            let cli = Cli::try_parse_from([
                "music_organizer",
                "plan",
                "--analysis",
                "analysis.json",
                "--target-root",
                "Unified",
                "--unsorted-dir",
                bad,
            ])
            .expect("clap parse");
            if cli.into_validated().is_ok() {
                failures.push(format!(
                    "expected validation error for --unsorted-dir {bad:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn cli_rejects_empty_path_arguments() {
        let cases: &[(&str, &[&str])] = &[
            (
                "analyze --takeout",
                &["music_organizer", "analyze", "--takeout", ""],
            ),
            (
                "analyze --existing-library",
                &["music_organizer", "analyze", "--existing-library", ""],
            ),
            (
                "analyze --target-library",
                &[
                    "music_organizer",
                    "analyze",
                    "--takeout",
                    "Takeout",
                    "--target-library",
                    "",
                ],
            ),
            (
                "plan --analysis",
                &[
                    "music_organizer",
                    "plan",
                    "--analysis",
                    "",
                    "--target-root",
                    "Unified",
                ],
            ),
            (
                "plan --target-root",
                &[
                    "music_organizer",
                    "plan",
                    "--analysis",
                    "analysis.json",
                    "--target-root",
                    "",
                ],
            ),
            (
                "execute --plan",
                &["music_organizer", "execute", "--plan", ""],
            ),
        ];

        let mut failures = Vec::new();
        for (label, argv) in cases {
            if Cli::try_parse_from(*argv).is_ok() {
                failures.push(format!("expected clap parse error for empty {label}"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }

    #[test]
    fn into_validated_rejects_programmatic_empty_paths() {
        let analyze_empty = Cli {
            command: Command::Analyze(AnalyzeArgs {
                takeout: vec![PathBuf::new()],
                existing_library: Vec::new(),
                target_library: None,
                target_cache: None,
                verify_target_hashes: false,
                output: PathBuf::from("analysis.json"),
                report: PathBuf::from("analysis_report.md"),
            }),
        };
        assert_eq!(
            analyze_empty.into_validated(),
            Err(CliValidationError::EmptyPath { flag: "--takeout" })
        );

        let plan_empty = Cli {
            command: Command::Plan(PlanArgs {
                analysis: PathBuf::from("analysis.json"),
                target_root: PathBuf::new(),
                overrides: None,
                unsorted_dir: "_Unsorted".to_string(),
                use_takeout_csv: false,
                allow_quality_upgrades: false,
                init_overrides: None,
                output: PathBuf::from("plan.json"),
                report: PathBuf::from("plan_report.md"),
            }),
        };
        assert_eq!(
            plan_empty.into_validated(),
            Err(CliValidationError::EmptyPath {
                flag: "--target-root"
            })
        );

        let execute_empty = Cli {
            command: Command::Execute(ExecuteArgs {
                plan: PathBuf::new(),
                dry_run: false,
                archive_replaced: None,
                space_margin_mb: 100,
                log: PathBuf::from("execution_log.jsonl"),
                report: PathBuf::from("execution_report.md"),
            }),
        };
        assert_eq!(
            execute_empty.into_validated(),
            Err(CliValidationError::EmptyPath { flag: "--plan" })
        );
    }

    #[test]
    fn execute_parses_defaults_and_flags() {
        let cli = Cli::try_parse_from([
            "music_organizer",
            "execute",
            "--plan",
            "plan.json",
            "--dry-run",
            "--space-margin-mb",
            "250",
        ])
        .expect("parse execute");

        let ValidatedCommand::Execute(args) = cli.into_validated().expect("validate execute")
        else {
            panic!("expected Execute variant");
        };

        assert_eq!(args.plan, PathBuf::from("plan.json"));
        assert!(args.dry_run);
        assert_eq!(args.space_margin_mb, 250);
        assert_eq!(args.log, PathBuf::from("execution_log.jsonl"));
        assert_eq!(args.report, PathBuf::from("execution_report.md"));
    }

    #[test]
    fn import_parses_defaults_apply_and_validates_sources() {
        let cli = Cli::try_parse_from([
            "music_organizer",
            "import",
            "--source",
            "NewAlbum",
            "--target-root",
            "Unified",
            "--work-dir",
            "work",
        ])
        .expect("parse import");

        let ValidatedCommand::Import(args) = cli.into_validated().expect("validate import") else {
            panic!("expected Import variant");
        };
        assert_eq!(args.source, vec![PathBuf::from("NewAlbum")]);
        assert_eq!(args.target_root, PathBuf::from("Unified"));
        assert_eq!(args.work_dir, PathBuf::from("work"));
        assert!(!args.apply);
        assert_eq!(args.unsorted_dir, "_Unsorted");
        assert_eq!(args.space_margin_mb, 100);

        let cli_apply = Cli::try_parse_from([
            "music_organizer",
            "import",
            "--source",
            "AlbumA",
            "--source",
            "AlbumB",
            "--target-root",
            "Unified",
            "--work-dir",
            "work",
            "--apply",
            "--space-margin-mb",
            "250",
        ])
        .expect("parse import --apply");
        let ValidatedCommand::Import(apply_args) =
            cli_apply.into_validated().expect("validate import --apply")
        else {
            panic!("expected Import variant");
        };
        assert_eq!(
            apply_args.source,
            vec![PathBuf::from("AlbumA"), PathBuf::from("AlbumB")]
        );
        assert!(apply_args.apply);
        assert_eq!(apply_args.space_margin_mb, 250);

        let empty_sources = Cli {
            command: Command::Import(ImportArgs {
                source: Vec::new(),
                target_root: PathBuf::from("Unified"),
                work_dir: PathBuf::from("work"),
                apply: false,
                unsorted_dir: "_Unsorted".to_string(),
                space_margin_mb: 100,
            }),
        };
        assert_eq!(
            empty_sources.into_validated(),
            Err(CliValidationError::MissingImportSources)
        );
    }
}
