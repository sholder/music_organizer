use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::DomainError;

pub const WORKSPACE_CONFIG_SCHEMA_VERSION: u32 = 1;

/// Optional workspace configuration file (`--config <FILE>`) supplying default
/// paths and settings for `plan`, `execute`, and `import` commands.
///
/// Explicit CLI flags always override values loaded from this file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_margin_mb: Option<u64>,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            schema_version: WORKSPACE_CONFIG_SCHEMA_VERSION,
            target_root: None,
            work_dir: None,
            space_margin_mb: None,
        }
    }
}

impl WorkspaceConfig {
    /// Parses and validates a workspace config TOML string, rejecting mismatched
    /// schema versions, unknown fields, and empty path values.
    pub fn from_toml_str(raw: &str) -> Result<Self, DomainError> {
        super::check_toml_schema_version(raw, "config.toml", WORKSPACE_CONFIG_SCHEMA_VERSION)?;
        let config: Self = toml::from_str(raw).map_err(|err| DomainError::InvalidArtifact {
            artifact: "config.toml",
            message: err.to_string(),
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Serializes this configuration to pretty-printed TOML after validation.
    pub fn to_toml_pretty(&self) -> Result<String, DomainError> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|err| DomainError::InvalidArtifact {
            artifact: "config.toml",
            message: err.to_string(),
        })
    }

    /// Validates semantic invariants on loaded config fields.
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.schema_version != WORKSPACE_CONFIG_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion {
                artifact: "config.toml",
                expected: WORKSPACE_CONFIG_SCHEMA_VERSION,
                found: self.schema_version,
            });
        }
        if let Some(path) = &self.target_root
            && path.as_os_str().is_empty()
        {
            return Err(DomainError::InvalidArtifact {
                artifact: "config.toml",
                message: "target_root must not be empty".to_string(),
            });
        }
        if let Some(path) = &self.work_dir
            && path.as_os_str().is_empty()
        {
            return Err(DomainError::InvalidArtifact {
                artifact: "config.toml",
                message: "work_dir must not be empty".to_string(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_config_round_trips_toml() {
        let raw = r#"
schema_version = 1
target_root = "Unified"
work_dir = "work"
space_margin_mb = 250
"#;
        let parsed = WorkspaceConfig::from_toml_str(raw).expect("parse valid config");
        assert_eq!(parsed.target_root, Some(PathBuf::from("Unified")));
        assert_eq!(parsed.work_dir, Some(PathBuf::from("work")));
        assert_eq!(parsed.space_margin_mb, Some(250));

        let serialized = parsed.to_toml_pretty().expect("serialize config");
        assert_eq!(WorkspaceConfig::from_toml_str(&serialized).unwrap(), parsed);
    }

    #[test]
    fn workspace_config_allows_partial_fields() {
        let raw = r#"
schema_version = 1
target_root = "Unified"
"#;
        let parsed = WorkspaceConfig::from_toml_str(raw).expect("parse partial config");
        assert_eq!(parsed.target_root, Some(PathBuf::from("Unified")));
        assert_eq!(parsed.work_dir, None);
        assert_eq!(parsed.space_margin_mb, None);
    }

    #[test]
    fn workspace_config_rejects_unknown_fields_bad_schema_and_empty_paths() {
        let unknown = r#"
schema_version = 1
target_rot = "typo"
"#;
        assert!(matches!(
            WorkspaceConfig::from_toml_str(unknown),
            Err(DomainError::InvalidArtifact { .. })
        ));

        let bad_schema = r#"schema_version = 99"#;
        assert_eq!(
            WorkspaceConfig::from_toml_str(bad_schema),
            Err(DomainError::UnsupportedSchemaVersion {
                artifact: "config.toml",
                expected: WORKSPACE_CONFIG_SCHEMA_VERSION,
                found: 99,
            })
        );

        let empty_target = r#"
schema_version = 1
target_root = ""
"#;
        assert!(matches!(
            WorkspaceConfig::from_toml_str(empty_target),
            Err(DomainError::InvalidArtifact { .. })
        ));
    }
}
