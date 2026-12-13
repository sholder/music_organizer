use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::DomainError;

/// Typed UTC timestamp parsed from RFC 3339 strings at I/O boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(DateTime<Utc>);

impl Timestamp {
    /// Captures the current UTC instant.
    pub fn now() -> Self {
        Self(Utc::now())
    }

    /// Wraps an existing UTC [`DateTime`].
    pub fn from_utc(dt: DateTime<Utc>) -> Self {
        Self(dt)
    }

    /// Parses an RFC 3339 timestamp string and normalizes it to UTC.
    pub fn parse_rfc3339(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        let parsed =
            DateTime::parse_from_rfc3339(trimmed).map_err(|err| DomainError::InvalidTimestamp {
                value: raw.to_string(),
                reason: err.to_string(),
            })?;
        Ok(Self(parsed.with_timezone(&Utc)))
    }

    /// Returns a reference to the underlying UTC [`DateTime`].
    pub fn as_datetime(&self) -> &DateTime<Utc> {
        &self.0
    }

    /// Formats this timestamp as a canonical UTC RFC 3339 string ending in `Z`.
    pub fn to_rfc3339(&self) -> String {
        self.0.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339())
    }
}

impl FromStr for Timestamp {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_rfc3339(s)
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_rfc3339(&raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_parses_rfc3339_and_normalizes_to_utc() {
        let ts = Timestamp::parse_rfc3339("2020-07-22T01:32:49+00:00").expect("valid timestamp");
        assert_eq!(ts.to_rfc3339(), "2020-07-22T01:32:49Z");

        let offset =
            Timestamp::parse_rfc3339("2020-07-21T18:32:49-07:00").expect("valid offset timestamp");
        assert_eq!(offset, ts);
    }

    #[test]
    fn timestamp_round_trips_serde_json() {
        let ts = Timestamp::parse_rfc3339("2026-01-15T12:34:56Z").unwrap();
        let json = serde_json::to_string(&ts).unwrap();
        assert_eq!(json, "\"2026-01-15T12:34:56Z\"");
        let parsed: Timestamp = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ts);
    }

    #[test]
    fn timestamp_rejects_invalid_strings() {
        let cases = ["", "not-a-date", "2020-07-22", "2020-13-40T00:00:00Z"];
        let mut failures = Vec::new();
        for input in cases {
            if Timestamp::parse_rfc3339(input).is_ok() {
                failures.push(format!("expected Err for Timestamp({input:?})"));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }
}
