use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;

use music_organizer::cli::{
    Cli, EXIT_OK, EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, ValidatedCommand,
};
use music_organizer::domain::config::WorkspaceConfig;
use music_organizer::report;
use music_organizer::stages;

fn main() -> ExitCode {
    let cli = Cli::parse();

    let config = match &cli.config {
        Some(path) if path.as_os_str().is_empty() => {
            eprintln!("error: invalid --config: path must not be empty");
            return ExitCode::from(EXIT_USAGE_OR_INPUT_ERROR);
        }
        Some(path) => {
            let raw = match std::fs::read_to_string(path) {
                Ok(content) => content,
                Err(err) => {
                    eprintln!(
                        "error: failed to read config file '{}': {err}",
                        path.display()
                    );
                    return ExitCode::from(EXIT_USAGE_OR_INPUT_ERROR);
                }
            };
            match WorkspaceConfig::from_toml_str(&raw) {
                Ok(cfg) => Some(cfg),
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(EXIT_USAGE_OR_INPUT_ERROR);
                }
            }
        }
        None => None,
    };

    let validated = match cli.into_validated_with_config(config.as_ref()) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(EXIT_USAGE_OR_INPUT_ERROR);
        }
    };

    match validated {
        ValidatedCommand::Analyze(args) => {
            let started = Instant::now();
            match stages::analyze::run_analyze(&args) {
                Ok(catalog) => {
                    println!(
                        "Analyzed {} root(s) in {}: {} audio file(s), {} album art file(s), {} playlist(s), {} error(s).",
                        catalog.roots.len(),
                        report::format_duration(started.elapsed()),
                        catalog.audio_files.len(),
                        catalog.album_art.len(),
                        catalog.playlists.len(),
                        catalog.errors.len(),
                    );
                    ExitCode::from(EXIT_OK)
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(err.exit_code())
                }
            }
        }
        ValidatedCommand::Plan(args) => {
            let started = Instant::now();
            match stages::plan::run_plan(&args) {
                Ok(plan) => {
                    println!(
                        "Planned in {}: {} file copy(s) ({}), {} duplicate(s) skipped, {} collision(s), {} missing-tag file(s), {} playlist(s).",
                        report::format_duration(started.elapsed()),
                        plan.summary.total_files_to_copy,
                        report::format_bytes(plan.summary.total_bytes_to_copy),
                        plan.summary.exact_duplicate_files_skipped,
                        plan.summary.collision_count,
                        plan.summary.missing_tag_count,
                        plan.summary.playlists_planned,
                    );
                    ExitCode::from(EXIT_OK)
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(err.exit_code())
                }
            }
        }
        ValidatedCommand::Execute(args) => match stages::execute::run_execute(&args) {
            Ok(result) => {
                if !result.summary.dry_run {
                    println!(
                        "Executed plan in {} (pre-flight {}, copy {}, playlists {}): {} copied, {} replaced ({} written), {} skipped (already verified), {} playlist(s) written, {} failed.",
                        report::format_duration(result.timings.total),
                        report::format_duration(result.timings.preflight),
                        report::format_duration(result.timings.copy_files),
                        report::format_duration(result.timings.write_playlists),
                        result.summary.copied_count,
                        result.summary.replaced_count,
                        report::format_bytes(result.summary.total_bytes_copied),
                        result.summary.skipped_already_present_count,
                        result.summary.playlists_written_count,
                        result.summary.failed_count,
                    );
                }
                if result.summary.has_failures() {
                    ExitCode::from(EXIT_RUNTIME_ERROR)
                } else {
                    ExitCode::from(EXIT_OK)
                }
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(err.exit_code())
            }
        },
        ValidatedCommand::Import(args) => {
            let started = Instant::now();
            match stages::import::run_import(&args) {
                Ok(result) => match result.status {
                    stages::import::ImportStatus::StoppedForReview {
                        starter_overrides_path,
                    } => {
                        println!(
                            "Import stopped for review in {} ({} collision(s), {} unsorted track(s)). Artifacts: {} | Report: {} | Starter overrides: {}",
                            report::format_duration(started.elapsed()),
                            result.plan.summary.collision_count,
                            result.plan.summary.unsorted_count,
                            result.run_dir.display(),
                            result.run_dir.join("plan_report.md").display(),
                            starter_overrides_path.display(),
                        );
                        ExitCode::from(EXIT_OK)
                    }
                    stages::import::ImportStatus::DryRunPreview { .. } => {
                        println!(
                            "Import dry-run preview completed in {} ({} file copy(s), {}). Re-run with --apply to copy files. Artifacts: {}",
                            report::format_duration(started.elapsed()),
                            result.plan.summary.total_files_to_copy,
                            report::format_bytes(result.plan.summary.total_bytes_to_copy),
                            result.run_dir.display(),
                        );
                        ExitCode::from(EXIT_OK)
                    }
                    stages::import::ImportStatus::Applied { execution } => {
                        println!(
                            "Import applied in {}: {} copied ({}), {} skipped (already verified), {} failed. Artifacts: {}",
                            report::format_duration(started.elapsed()),
                            execution.summary.copied_count,
                            report::format_bytes(execution.summary.total_bytes_copied),
                            execution.summary.skipped_already_present_count,
                            execution.summary.failed_count,
                            result.run_dir.display(),
                        );
                        if execution.summary.has_failures() {
                            ExitCode::from(EXIT_RUNTIME_ERROR)
                        } else {
                            ExitCode::from(EXIT_OK)
                        }
                    }
                },
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(err.exit_code())
                }
            }
        }
    }
}
