pub mod analysis;
pub mod audio;
pub mod config;
pub mod execution;
pub mod ids;
pub mod overrides;
pub mod plan;
pub mod playlist;
pub mod source;
pub mod target_cache;
pub mod time;

use serde::Deserialize;
use thiserror::Error;

#[derive(Deserialize)]
struct SchemaVersionProbe {
    schema_version: u32,
}

pub(crate) fn check_json_schema_version(
    raw: &str,
    artifact: &'static str,
    expected: u32,
) -> Result<(), DomainError> {
    let probe: SchemaVersionProbe =
        serde_json::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
            artifact,
            message: err.to_string(),
        })?;
    if probe.schema_version != expected {
        return Err(DomainError::UnsupportedSchemaVersion {
            artifact,
            expected,
            found: probe.schema_version,
        });
    }
    Ok(())
}

pub(crate) fn check_toml_schema_version(
    raw: &str,
    artifact: &'static str,
    expected: u32,
) -> Result<(), DomainError> {
    let probe: SchemaVersionProbe =
        toml::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
            artifact,
            message: err.to_string(),
        })?;
    if probe.schema_version != expected {
        return Err(DomainError::UnsupportedSchemaVersion {
            artifact,
            expected,
            found: probe.schema_version,
        });
    }
    Ok(())
}

/// Errors raised when constructing, validating, or deserializing domain objects.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error("invalid content hash '{value}': {reason}")]
    InvalidContentHash { value: String, reason: String },

    #[error("invalid video ID '{value}': {reason}")]
    InvalidVideoId { value: String, reason: String },

    #[error("invalid source root ID '{value}': {reason}")]
    InvalidSourceRootId { value: String, reason: String },

    #[error("invalid collision ID '{value}': {reason}")]
    InvalidCollisionId { value: String, reason: String },

    #[error("invalid relative path '{value}': {reason}")]
    InvalidRelativePath { value: String, reason: String },

    #[error("invalid timestamp '{value}': {reason}")]
    InvalidTimestamp { value: String, reason: String },

    #[error("invalid duration '{value}': {reason}")]
    InvalidDuration { value: String, reason: String },

    #[error("invalid track number: must be >= 1")]
    InvalidTrackNumber,

    #[error("invalid disc number: must be >= 1")]
    InvalidDiscNumber,

    #[error("unsupported audio format '{0}'")]
    UnsupportedAudioFormat(String),

    #[error("unsupported {artifact} schema version {found} (expected {expected})")]
    UnsupportedSchemaVersion {
        artifact: &'static str,
        expected: u32,
        found: u32,
    },

    #[error("invalid {artifact} content: {message}")]
    InvalidArtifact {
        artifact: &'static str,
        message: String,
    },

    #[error("invalid overrides configuration: {0}")]
    InvalidOverrides(String),
}
