use std::process::ExitCode;

use anyhow::Result;
use clap::Parser;

use music_organizer::cli::{
    Cli, EXIT_OK, EXIT_RUNTIME_ERROR, EXIT_USAGE_OR_INPUT_ERROR, ValidatedCommand,
};

fn main() -> ExitCode {
    let cli = Cli::parse();

    let validated = match cli.into_validated() {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(EXIT_USAGE_OR_INPUT_ERROR);
        }
    };

    match run(validated) {
        Ok(()) => ExitCode::from(EXIT_OK),
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(EXIT_RUNTIME_ERROR)
        }
    }
}

fn run(command: ValidatedCommand) -> Result<()> {
    match command {
        ValidatedCommand::Analyze(_) => {
            anyhow::bail!("Stage 1 (analyze) is not yet implemented (scheduled for Phase 3)")
        }
        ValidatedCommand::Plan(_) => {
            anyhow::bail!("Stage 2 (plan) is not yet implemented (scheduled for Phase 4)")
        }
        ValidatedCommand::Execute(_) => {
            anyhow::bail!("Stage 3 (execute) is not yet implemented (scheduled for Phase 5)")
        }
    }
}
