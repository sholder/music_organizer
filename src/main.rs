use std::process::ExitCode;

use clap::Parser;

use music_organizer::cli::{
    Cli, EXIT_OK, EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, ValidatedCommand,
};
use music_organizer::stages;

fn main() -> ExitCode {
    let cli = Cli::parse();

    let validated = match cli.into_validated() {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(EXIT_USAGE_OR_INPUT_ERROR);
        }
    };

    match validated {
        ValidatedCommand::Analyze(args) => match stages::analyze::run_analyze(&args) {
            Ok(catalog) => {
                println!(
                    "Analyzed {} root(s): {} audio file(s), {} album art file(s), {} playlist(s), {} error(s).",
                    catalog.roots.len(),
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
        },
        ValidatedCommand::Plan(args) => match stages::plan::run_plan(&args) {
            Ok(plan) => {
                println!(
                    "Planned {} file copy(s) ({} bytes), {} duplicate(s) skipped, {} collision(s), {} missing-tag file(s), {} playlist(s).",
                    plan.summary.total_files_to_copy,
                    plan.summary.total_bytes_to_copy,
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
        },
        ValidatedCommand::Execute(args) => match stages::execute::run_execute(&args) {
            Ok(result) => {
                if !result.summary.dry_run {
                    println!(
                        "Executed plan: {} copied ({} bytes), {} skipped (already verified), {} playlist(s) written, {} failed.",
                        result.summary.copied_count,
                        result.summary.total_bytes_copied,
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
    }
}
