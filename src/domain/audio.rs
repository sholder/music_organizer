use std::fmt;
use std::num::NonZeroU16;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::DomainError;
use super::time::TrackDuration;

/// Non-zero track number within a disc/album.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackNumber(NonZeroU16);

impl TrackNumber {
    pub fn new(value: u16) -> Result<Self, DomainError> {
        NonZeroU16::new(value)
            .map(Self)
            .ok_or(DomainError::InvalidTrackNumber)
    }

    pub fn get(self) -> u16 {
        self.0.get()
    }
}

impl fmt::Display for TrackNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for TrackNumber {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let val: u16 = s
            .trim()
            .parse()
            .map_err(|_| DomainError::InvalidTrackNumber)?;
        Self::new(val)
    }
}

impl Serialize for TrackNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u16(self.0.get())
    }
}

impl<'de> Deserialize<'de> for TrackNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = u16::deserialize(deserializer)?;
        Self::new(val).map_err(serde::de::Error::custom)
    }
}

/// Non-zero disc number within an album.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DiscNumber(NonZeroU16);

impl DiscNumber {
    pub fn new(value: u16) -> Result<Self, DomainError> {
        NonZeroU16::new(value)
            .map(Self)
            .ok_or(DomainError::InvalidDiscNumber)
    }

    pub fn get(self) -> u16 {
        self.0.get()
    }
}

impl fmt::Display for DiscNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for DiscNumber {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let val: u16 = s
            .trim()
            .parse()
            .map_err(|_| DomainError::InvalidDiscNumber)?;
        Self::new(val)
    }
}

impl Serialize for DiscNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u16(self.0.get())
    }
}

impl<'de> Deserialize<'de> for DiscNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = u16::deserialize(deserializer)?;
        Self::new(val).map_err(serde::de::Error::custom)
    }
}

/// Lossy vs. lossless audio quality classification.
///
/// Ordered so `QualityTier::Lossless > QualityTier::Lossy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityTier {
    Lossy,
    Lossless,
}

/// Supported audio container/codec formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    Mp3,
    Flac,
    M4a,
    Aac,
    Ogg,
    Opus,
    Wav,
}

impl AudioFormat {
    /// Resolves a supported audio format from a file extension (case-insensitive,
    /// allowing at most one optional leading `.`).
    pub fn from_extension(ext: &str) -> Option<Self> {
        let trimmed = ext.trim();
        let cleaned = trimmed
            .strip_prefix('.')
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        match cleaned.as_str() {
            "mp3" => Some(Self::Mp3),
            "flac" => Some(Self::Flac),
            "m4a" => Some(Self::M4a),
            "aac" => Some(Self::Aac),
            "ogg" => Some(Self::Ogg),
            "opus" => Some(Self::Opus),
            "wav" => Some(Self::Wav),
            _ => None,
        }
    }

    /// Returns the canonical lowercase file extension without a leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::M4a => "m4a",
            Self::Aac => "aac",
            Self::Ogg => "ogg",
            Self::Opus => "opus",
            Self::Wav => "wav",
        }
    }

    /// Classifies this format as lossless (`Flac`, `Wav`) or lossy.
    pub fn quality_tier(self) -> QualityTier {
        match self {
            Self::Flac | Self::Wav => QualityTier::Lossless,
            Self::Mp3 | Self::M4a | Self::Aac | Self::Ogg | Self::Opus => QualityTier::Lossy,
        }
    }
}

impl fmt::Display for AudioFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.extension())
    }
}

impl FromStr for AudioFormat {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_extension(s).ok_or_else(|| DomainError::UnsupportedAudioFormat(s.to_string()))
    }
}

/// Technical audio properties extracted via read-only probing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioProperties {
    pub format: AudioFormat,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub bit_depth: Option<u8>,
    #[serde(rename = "duration_ms")]
    pub duration: Option<TrackDuration>,
}

/// Core metadata fields checked when identifying missing tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreTagField {
    Artist,
    Album,
    Title,
    TrackNumber,
}

/// Embedded audio tags extracted without modifying source audio files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTags {
    pub album_artist: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_number: Option<TrackNumber>,
    pub disc_number: Option<DiscNumber>,
    pub total_discs: Option<u16>,
    #[serde(default)]
    pub is_compilation: bool,
}

impl AudioTags {
    /// Resolves the target `<Artist>` folder name using placement priority:
    /// `album_artist` -> `"Various Artists"` (when `is_compilation`) -> `artist`.
    pub fn effective_artist(&self) -> Option<&str> {
        if let Some(album_artist) = non_empty_trimmed(self.album_artist.as_deref()) {
            return Some(album_artist);
        }
        if self.is_compilation {
            return Some("Various Artists");
        }
        non_empty_trimmed(self.artist.as_deref())
    }

    /// Returns `true` if either embedded `album_artist` or `artist` is populated.
    pub fn has_embedded_artist(&self) -> bool {
        non_empty_trimmed(self.album_artist.as_deref()).is_some()
            || non_empty_trimmed(self.artist.as_deref()).is_some()
    }

    /// Returns the list of missing embedded core tag fields (`Artist`, `Album`,
    /// `Title`, `TrackNumber`).
    ///
    /// Note that `is_compilation` alone does not satisfy `CoreTagField::Artist`
    /// when both embedded `album_artist` and `artist` are absent.
    pub fn missing_core_fields(&self) -> Vec<CoreTagField> {
        let mut missing = Vec::new();
        if !self.has_embedded_artist() {
            missing.push(CoreTagField::Artist);
        }
        if non_empty_trimmed(self.album.as_deref()).is_none() {
            missing.push(CoreTagField::Album);
        }
        if non_empty_trimmed(self.title.as_deref()).is_none() {
            missing.push(CoreTagField::Title);
        }
        if self.track_number.is_none() {
            missing.push(CoreTagField::TrackNumber);
        }
        missing
    }

    /// Returns the number of populated embedded core tag fields (`0..=4`).
    pub fn populated_core_tag_count(&self) -> usize {
        4 - self.missing_core_fields().len()
    }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_and_disc_numbers_reject_zero_and_round_trip() {
        assert!(TrackNumber::new(0).is_err());
        assert!(DiscNumber::new(0).is_err());
        assert!(serde_json::from_str::<TrackNumber>("0").is_err());
        assert!(serde_json::from_str::<DiscNumber>("0").is_err());

        let track = TrackNumber::new(7).expect("valid track");
        let disc = DiscNumber::new(2).expect("valid disc");
        assert_eq!(track.get(), 7);
        assert_eq!(disc.get(), 2);
        assert_eq!(serde_json::to_string(&track).unwrap(), "7");
        assert_eq!(serde_json::from_str::<TrackNumber>("7").unwrap(), track);
        assert_eq!(serde_json::from_str::<DiscNumber>("2").unwrap(), disc);
    }

    #[test]
    fn audio_format_maps_extensions_and_quality_tiers() {
        let cases = [
            ("mp3", AudioFormat::Mp3, QualityTier::Lossy),
            ("MP3", AudioFormat::Mp3, QualityTier::Lossy),
            (".flac", AudioFormat::Flac, QualityTier::Lossless),
            ("m4a", AudioFormat::M4a, QualityTier::Lossy),
            ("AAC", AudioFormat::Aac, QualityTier::Lossy),
            ("ogg", AudioFormat::Ogg, QualityTier::Lossy),
            ("Opus", AudioFormat::Opus, QualityTier::Lossy),
            ("WAV", AudioFormat::Wav, QualityTier::Lossless),
        ];

        let mut failures = Vec::new();
        for (input, expected_fmt, expected_tier) in cases {
            match AudioFormat::from_extension(input) {
                Some(actual) => {
                    if actual != expected_fmt {
                        failures.push(format!(
                            "{input}: got {actual:?}, expected {expected_fmt:?}"
                        ));
                    }
                    if actual.quality_tier() != expected_tier {
                        failures.push(format!(
                            "{input}: got tier {:?}, expected {expected_tier:?}",
                            actual.quality_tier()
                        ));
                    }
                }
                None => failures.push(format!("{input}: returned None")),
            }
        }
        assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
        assert!(QualityTier::Lossless > QualityTier::Lossy);
        assert!(AudioFormat::from_extension("jpg").is_none());
        assert!(AudioFormat::from_extension("").is_none());
        assert!(AudioFormat::from_extension("..mp3").is_none());
        assert!(AudioFormat::from_extension("....flac").is_none());
    }

    #[test]
    fn from_str_parses_track_disc_and_audio_format() {
        assert_eq!(" 12 ".parse::<TrackNumber>().unwrap().get(), 12);
        assert!("0".parse::<TrackNumber>().is_err());
        assert!("abc".parse::<TrackNumber>().is_err());

        assert_eq!("2".parse::<DiscNumber>().unwrap().get(), 2);
        assert!("0".parse::<DiscNumber>().is_err());
        assert!("-1".parse::<DiscNumber>().is_err());

        assert_eq!(".FLAC".parse::<AudioFormat>().unwrap(), AudioFormat::Flac);
        assert!("..mp3".parse::<AudioFormat>().is_err());
        assert!("txt".parse::<AudioFormat>().is_err());
    }

    #[test]
    fn compilation_without_embedded_artist_reports_missing_artist_tag() {
        let comp_no_artist = AudioTags {
            is_compilation: true,
            ..AudioTags::default()
        };
        assert_eq!(comp_no_artist.effective_artist(), Some("Various Artists"));
        assert!(!comp_no_artist.has_embedded_artist());
        assert_eq!(comp_no_artist.populated_core_tag_count(), 0);
        assert!(
            comp_no_artist
                .missing_core_fields()
                .contains(&CoreTagField::Artist)
        );
    }

    #[test]
    fn audio_tags_effective_artist_and_missing_core_fields() {
        let empty = AudioTags::default();
        assert_eq!(empty.effective_artist(), None);
        assert_eq!(empty.populated_core_tag_count(), 0);
        assert_eq!(
            empty.missing_core_fields(),
            vec![
                CoreTagField::Artist,
                CoreTagField::Album,
                CoreTagField::Title,
                CoreTagField::TrackNumber,
            ]
        );

        let compilation = AudioTags {
            artist: Some("Artist A".to_string()),
            album: Some("Best Of".to_string()),
            title: Some("Song".to_string()),
            track_number: Some(TrackNumber::new(1).unwrap()),
            is_compilation: true,
            ..AudioTags::default()
        };
        assert_eq!(compilation.effective_artist(), Some("Various Artists"));
        assert_eq!(compilation.populated_core_tag_count(), 4);
        assert!(compilation.missing_core_fields().is_empty());

        let with_album_artist = AudioTags {
            album_artist: Some("Album Artist".to_string()),
            artist: Some("Track Artist".to_string()),
            is_compilation: true,
            ..AudioTags::default()
        };
        assert_eq!(with_album_artist.effective_artist(), Some("Album Artist"));
    }
}
