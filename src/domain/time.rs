use std::fmt;
use std::str::FromStr;
use std::time::Duration;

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

/// Non-negative audio track duration with millisecond resolution, backed by
/// [`std::time::Duration`].
///
/// Serializes as integer milliseconds (`u64`) at JSON/TOML boundaries so
/// round-trips are exact and wire formats stay compact and unit-explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackDuration(Duration);

impl TrackDuration {
    /// Creates a [`TrackDuration`] from whole milliseconds.
    pub fn from_millis(ms: u64) -> Self {
        Self(Duration::from_millis(ms))
    }

    /// Converts a [`std::time::Duration`] into a millisecond-normalized [`TrackDuration`].
    pub fn from_std(duration: Duration) -> Result<Self, DomainError> {
        let rounded_ms = duration
            .as_nanos()
            .checked_add(500_000)
            .map(|n| n / 1_000_000)
            .and_then(|ms| u64::try_from(ms).ok())
            .ok_or_else(|| DomainError::InvalidDuration {
                value: format!("{duration:?}"),
                reason: "duration exceeds maximum representable milliseconds".to_string(),
            })?;
        Ok(Self::from_millis(rounded_ms))
    }

    /// Parses a Google Takeout duration string (such as `"16s"`, `"6.037s"`,
    /// `"1m59.536s"`, `"1h2m3.45s"`, or `"500ms"`).
    pub fn parse_takeout(raw: &str) -> Result<Self, DomainError> {
        let s = raw.trim();
        let make_err = |reason: &str| DomainError::InvalidDuration {
            value: raw.to_string(),
            reason: reason.to_string(),
        };

        if s.is_empty() {
            return Err(make_err("duration must not be empty"));
        }

        let bytes = s.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        let mut total_ms: u128 = 0;
        let mut parsed_any = false;

        while i < len {
            let whole_start = i;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let whole_str = &s[whole_start..i];

            let mut frac_str = "";
            if i < len && bytes[i] == b'.' {
                i += 1;
                let frac_start = i;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                frac_str = &s[frac_start..i];
            }

            if whole_str.is_empty() && frac_str.is_empty() {
                return Err(make_err("expected numeric duration component"));
            }

            let unit_start = i;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let unit = &s[unit_start..i];
            let unit_ms: u128 = match unit {
                "h" => 3_600_000,
                "m" => 60_000,
                "s" => 1_000,
                "ms" => 1,
                _ => return Err(make_err("unrecognized duration unit")),
            };

            let whole: u128 = if whole_str.is_empty() {
                0
            } else {
                whole_str
                    .parse()
                    .map_err(|_| make_err("duration number overflow"))?
            };
            let whole_ms = whole
                .checked_mul(unit_ms)
                .ok_or_else(|| make_err("duration overflow"))?;

            let frac_ms: u128 = if frac_str.is_empty() {
                0
            } else {
                let trimmed_frac = &frac_str[..frac_str.len().min(9)];
                let scale = 10u128.pow(trimmed_frac.len() as u32);
                let frac_val: u128 = trimmed_frac
                    .parse()
                    .map_err(|_| make_err("invalid fractional duration"))?;
                frac_val
                    .checked_mul(unit_ms)
                    .and_then(|v| v.checked_add(scale / 2))
                    .map(|v| v / scale)
                    .ok_or_else(|| make_err("duration overflow"))?
            };

            total_ms = total_ms
                .checked_add(whole_ms)
                .and_then(|v| v.checked_add(frac_ms))
                .ok_or_else(|| make_err("duration overflow"))?;
            parsed_any = true;
        }

        if !parsed_any {
            return Err(make_err("expected at least one duration unit"));
        }

        let ms = u64::try_from(total_ms).map_err(|_| make_err("duration exceeds u64 ms"))?;
        Ok(Self::from_millis(ms))
    }

    /// Returns the underlying [`std::time::Duration`].
    pub fn as_std(self) -> Duration {
        self.0
    }

    /// Returns the total length in whole milliseconds.
    pub fn as_millis(self) -> u64 {
        u64::try_from(self.0.as_millis()).unwrap_or(u64::MAX)
    }

    /// Returns the total length rounded to the nearest whole second (for `.m3u8` `#EXTINF`).
    pub fn as_secs_rounded(self) -> u64 {
        self.as_millis().saturating_add(500) / 1_000
    }

    /// Returns `true` if this duration is zero.
    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }

    /// Returns the absolute difference between two durations.
    pub fn abs_diff(self, other: Self) -> Duration {
        self.0.abs_diff(other.0)
    }

    /// Returns `true` if `self` and `other` differ by at most `tolerance`.
    pub fn within_tolerance(self, other: Self, tolerance: Duration) -> bool {
        self.abs_diff(other) <= tolerance
    }
}

impl fmt::Display for TrackDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let total_secs = self.as_secs_rounded();
        let hours = total_secs / 3600;
        let mins = (total_secs % 3600) / 60;
        let secs = total_secs % 60;
        if hours > 0 {
            write!(f, "{hours}:{mins:02}:{secs:02}")
        } else {
            write!(f, "{mins}:{secs:02}")
        }
    }
}

impl Serialize for TrackDuration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.as_millis())
    }
}

impl<'de> Deserialize<'de> for TrackDuration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let ms = u64::deserialize(deserializer)?;
        Ok(Self::from_millis(ms))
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

    #[test]
    fn track_duration_round_trips_json_and_std_duration() {
        let dur = TrackDuration::from_std(Duration::new(119, 536_400_000)).unwrap();
        assert_eq!(dur.as_millis(), 119_536);
        assert_eq!(dur.as_std(), Duration::from_millis(119_536));
        assert_eq!(dur.as_secs_rounded(), 120);
        assert_eq!(dur.to_string(), "2:00");

        let json = serde_json::to_string(&dur).unwrap();
        assert_eq!(json, "119536");
        let parsed: TrackDuration = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, dur);

        let hour_plus = TrackDuration::from_millis(3_723_450);
        assert_eq!(hour_plus.to_string(), "1:02:03");
    }

    #[test]
    fn track_duration_checks_tolerance_and_abs_diff() {
        let a = TrackDuration::from_millis(120_000);
        let b = TrackDuration::from_millis(121_500);
        assert_eq!(a.abs_diff(b), Duration::from_millis(1_500));
        assert!(a.within_tolerance(b, Duration::from_secs(2)));
        assert!(!a.within_tolerance(b, Duration::from_secs(1)));
    }

    #[test]
    fn track_duration_parses_google_takeout_formats() {
        let cases = [
            ("16s", Some(16_000)),
            ("6.037s", Some(6_037)),
            ("12.399s", Some(12_399)),
            ("1m59.536s", Some(119_536)),
            ("2m", Some(120_000)),
            ("2m0s", Some(120_000)),
            ("1h2m3.45s", Some(3_723_450)),
            ("500ms", Some(500)),
            ("1.5s", Some(1_500)),
            ("", None),
            ("   ", None),
            ("invalid", None),
            ("-5s", None),
            ("10x", None),
        ];

        let mut failures = Vec::new();
        for (input, expected_ms) in cases {
            let actual = TrackDuration::parse_takeout(input)
                .ok()
                .map(TrackDuration::as_millis);
            if actual != expected_ms {
                failures.push(format!(
                    "{input:?}: got {actual:?}, expected {expected_ms:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    }
}
