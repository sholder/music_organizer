pub mod artifact_writer;
pub mod audio_probe;
pub mod csv_parser;
pub mod disk_space;
pub mod hasher;
pub mod scanner;

use std::path::PathBuf;

use thiserror::Error;

use crate::domain::DomainError;

/// Errors raised by read-only I/O adapters and the restricted artifact writer.
#[derive(Debug, Error)]
pub enum IoError {
    #[error("I/O error for '{path}': {source}")]
    Fs {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("refusing to write artifact '{path}': extension must be '.{expected}'")]
    InvalidArtifactExtension {
        path: PathBuf,
        expected: &'static str,
    },

    #[error("refusing to write artifact '{path}': path lies inside read-only source root '{root}'")]
    ArtifactInsideSourceRoot { path: PathBuf, root: PathBuf },

    #[error("refusing to overwrite existing overrides file '{path}'")]
    OverridesAlreadyExists { path: PathBuf },

    #[error("serialization error: {0}")]
    Domain(#[from] DomainError),
}
