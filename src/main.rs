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
        ValidatedCommand::Plan(_) => {
            eprintln!("error: Stage 2 (plan) is not yet implemented (scheduled for Phase 4)");
            ExitCode::from(EXIT_RUNTIME_ERROR)
        }
        ValidatedCommand::Execute(_) => {
            eprintln!("error: Stage 3 (execute) is not yet implemented (scheduled for Phase 5)");
            ExitCode::from(EXIT_RUNTIME_ERROR)
        }
    }
}
