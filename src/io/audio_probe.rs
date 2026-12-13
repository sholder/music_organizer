use std::error::Error as _;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, ItemValue, Tag};
use thiserror::Error;

use crate::domain::audio::{AudioFormat, AudioProperties, AudioTags, DiscNumber, TrackNumber};
use crate::domain::time::TrackDuration;

/// Structured error returned by read-only audio probing.
#[derive(Debug, Error)]
pub enum AudioProbeError {
    #[error("I/O error probing audio file: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Probe(String),
}

/// Result of read-only audio probing via `lofty`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioProbeResult {
    pub properties: AudioProperties,
    pub tags: AudioTags,
}

/// Attempts to identify a supported [`AudioFormat`] from file magic bytes
/// without relying on a filename extension (used for extensionless Takeout
/// exports such as `The Innsmouth Look`).
///
/// Returns `Ok(None)` for non-audio or empty files, and `Err` only on genuine
/// filesystem I/O errors.
pub fn detect_audio_format_by_content(path: &Path) -> Result<Option<AudioFormat>, std::io::Error> {
    let file = File::open(path)?;
    match Probe::new(BufReader::new(file)).guess_file_type() {
        Ok(probe) => Ok(probe.file_type().and_then(map_lofty_file_type)),
        Err(err) if is_real_io_error(&err) => Err(err),
        Err(_) => Ok(None),
    }
}

fn map_lofty_file_type(file_type: FileType) -> Option<AudioFormat> {
    match file_type {
        FileType::Mpeg => Some(AudioFormat::Mp3),
        FileType::Flac => Some(AudioFormat::Flac),
        FileType::Mp4 => Some(AudioFormat::M4a),
        FileType::Aac => Some(AudioFormat::Aac),
        FileType::Vorbis => Some(AudioFormat::Ogg),
        FileType::Opus => Some(AudioFormat::Opus),
        FileType::Wav => Some(AudioFormat::Wav),
        _ => None,
    }
}

/// Probes an audio file read-only to extract technical properties and embedded tags.
///
/// Never modifies audio file bytes or tags.
pub fn probe_audio_file(
    path: &Path,
    expected_format: AudioFormat,
) -> Result<AudioProbeResult, AudioProbeError> {
    let file = File::open(path)?;
    let mut probe = Probe::new(BufReader::new(file));
    if let Some(ft) = lofty::file::FileType::from_ext(expected_format.extension()) {
        probe = probe.set_file_type(ft);
    }
    let probe = probe.guess_file_type().map_err(classify_probe_io_error)?;
    let tagged_file = probe.read().map_err(|err| {
        if let Some(io_err) = err
            .source()
            .and_then(|s| s.downcast_ref::<std::io::Error>())
            && is_real_io_error(io_err)
        {
            AudioProbeError::Io(std::io::Error::new(io_err.kind(), io_err.to_string()))
        } else {
            AudioProbeError::Probe(format!("failed to read audio metadata: {err}"))
        }
    })?;

    let props = tagged_file.properties();
    let bitrate_kbps = props
        .audio_bitrate()
        .filter(|&v| v > 0)
        .or_else(|| props.overall_bitrate().filter(|&v| v > 0));
    let sample_rate_hz = props.sample_rate().filter(|&v| v > 0);
    let bit_depth = props.bit_depth().filter(|&v| v > 0);
    let raw_duration = props.duration();
    let duration = if raw_duration.is_zero() {
        None
    } else {
        TrackDuration::from_std(raw_duration).ok()
    };

    if duration.is_none() && bitrate_kbps.is_none() && sample_rate_hz.is_none() {
        return Err(AudioProbeError::Probe(
            "audio file contains no readable audio stream properties".to_string(),
        ));
    }

    let properties = AudioProperties {
        format: expected_format,
        bitrate_kbps,
        sample_rate_hz,
        bit_depth,
        duration,
    };

    let tags = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag())
        .map(extract_tags)
        .unwrap_or_default();

    Ok(AudioProbeResult { properties, tags })
}

fn is_real_io_error(err: &std::io::Error) -> bool {
    err.raw_os_error().is_some()
        && !matches!(
            err.kind(),
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::InvalidData
                | std::io::ErrorKind::InvalidInput
        )
}

fn classify_probe_io_error(err: std::io::Error) -> AudioProbeError {
    if is_real_io_error(&err) {
        AudioProbeError::Io(err)
    } else {
        AudioProbeError::Probe(format!("failed to identify audio format: {err}"))
    }
}

fn extract_tags(tag: &Tag) -> AudioTags {
    let album_artist = trimmed_non_empty(tag.get_string(ItemKey::AlbumArtist));
    let artist = trimmed_non_empty(tag.get_string(ItemKey::TrackArtist))
        .or_else(|| trimmed_non_empty(tag.artist().as_deref()));
    let album = trimmed_non_empty(tag.get_string(ItemKey::AlbumTitle))
        .or_else(|| trimmed_non_empty(tag.album().as_deref()));
    let title = trimmed_non_empty(tag.get_string(ItemKey::TrackTitle))
        .or_else(|| trimmed_non_empty(tag.title().as_deref()));

    let track_number = tag
        .track()
        .and_then(|v| u16::try_from(v).ok())
        .and_then(|v| TrackNumber::new(v).ok());
    let disc_number = tag
        .disk()
        .and_then(|v| u16::try_from(v).ok())
        .and_then(|v| DiscNumber::new(v).ok());
    let total_discs = tag
        .disk_total()
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&v| v > 0);

    let is_compilation = is_compilation_flag(tag);

    AudioTags {
        album_artist,
        artist,
        album,
        title,
        track_number,
        disc_number,
        total_discs,
        is_compilation,
    }
}

fn trimmed_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_compilation_flag(tag: &Tag) -> bool {
    if let Some(raw) = tag.get_string(ItemKey::FlagCompilation) {
        let lower = raw.trim().to_ascii_lowercase();
        return matches!(lower.as_str(), "1" | "true" | "yes");
    }
    if let Some(item) = tag.get(ItemKey::FlagCompilation)
        && let ItemValue::Binary(bytes) = item.value()
    {
        return bytes.iter().any(|&b| b != 0);
    }
    false
}

#[cfg(test)]
mod tests {
    use lofty::config::WriteOptions;
    use lofty::prelude::*;
    use lofty::tag::{ItemKey, Tag, TagType};

    use super::*;
    use crate::domain::audio::{DiscNumber, TrackNumber};

    fn make_valid_mp3_bytes(frames: usize) -> Vec<u8> {
        // MPEG1 Layer 3, 128 kbps, 44100 Hz, stereo -> 417 bytes per frame.
        let mut frame = vec![0u8; 417];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x90;
        frame[3] = 0x00;
        let mut bytes = Vec::with_capacity(frames * frame.len());
        for _ in 0..frames {
            bytes.extend_from_slice(&frame);
        }
        bytes
    }

    fn make_valid_wav_bytes(sample_frames: u32) -> Vec<u8> {
        let channels: u16 = 2;
        let sample_rate: u32 = 44_100;
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * u32::from(block_align);
        let data_len = sample_frames * u32::from(block_align);
        let riff_size = 36 + data_len;

        let mut buf = Vec::with_capacity((44 + data_len) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.resize(buf.len() + data_len as usize, 0);
        buf
    }

    #[test]
    fn probe_audio_file_extracts_id3_tags_and_mp3_properties() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("track.mp3");
        std::fs::write(&path, make_valid_mp3_bytes(10)).expect("write mp3 fixture");

        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::AlbumArtist, "Pink Floyd".to_string());
        tag.insert_text(ItemKey::TrackArtist, "Pink Floyd".to_string());
        tag.insert_text(ItemKey::AlbumTitle, "Wish You Were Here".to_string());
        tag.insert_text(ItemKey::TrackTitle, "Shine On".to_string());
        tag.set_track(1);
        tag.set_disk(2);
        tag.set_disk_total(3);
        tag.insert_text(ItemKey::FlagCompilation, "1".to_string());
        tag.save_to_path(&path, WriteOptions::default())
            .expect("tag mp3 fixture");

        let before = std::fs::read(&path).unwrap();
        let probed = probe_audio_file(&path, AudioFormat::Mp3).expect("probe mp3");
        let after = std::fs::read(&path).unwrap();
        assert_eq!(before, after, "probe must never modify file bytes");

        assert_eq!(probed.properties.format, AudioFormat::Mp3);
        assert_eq!(probed.properties.bitrate_kbps, Some(128));
        assert_eq!(probed.properties.sample_rate_hz, Some(44_100));
        assert!(probed.properties.duration.is_some());

        assert_eq!(probed.tags.album_artist.as_deref(), Some("Pink Floyd"));
        assert_eq!(probed.tags.artist.as_deref(), Some("Pink Floyd"));
        assert_eq!(probed.tags.album.as_deref(), Some("Wish You Were Here"));
        assert_eq!(probed.tags.title.as_deref(), Some("Shine On"));
        assert_eq!(probed.tags.track_number, Some(TrackNumber::new(1).unwrap()));
        assert_eq!(probed.tags.disc_number, Some(DiscNumber::new(2).unwrap()));
        assert_eq!(probed.tags.total_discs, Some(3));
        assert!(probed.tags.is_compilation);
    }

    #[test]
    fn probe_audio_file_extracts_wav_properties_without_tags() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("silent.wav");
        std::fs::write(&path, make_valid_wav_bytes(44_100)).expect("write wav fixture");

        let probed = probe_audio_file(&path, AudioFormat::Wav).expect("probe wav");
        assert_eq!(probed.properties.format, AudioFormat::Wav);
        assert_eq!(probed.properties.sample_rate_hz, Some(44_100));
        assert_eq!(probed.properties.bit_depth, Some(16));
        assert_eq!(
            probed.properties.duration,
            Some(TrackDuration::from_millis(1000))
        );
        assert_eq!(probed.tags, AudioTags::default());
    }

    #[test]
    fn probe_audio_file_does_not_inflate_bitrate_with_embedded_cover_art() {
        use lofty::picture::{MimeType, Picture, PictureType};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("with_art.mp3");
        std::fs::write(&path, make_valid_mp3_bytes(10)).expect("write mp3 fixture");

        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::TrackTitle, "Covered Song".to_string());
        // Attach a 64 KiB synthetic cover image that would massively inflate overall_bitrate
        tag.push_picture(
            Picture::unchecked(vec![0xAA; 64 * 1024])
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Jpeg)
                .build(),
        );
        tag.save_to_path(&path, WriteOptions::default())
            .expect("tag mp3 with cover art");

        let probed = probe_audio_file(&path, AudioFormat::Mp3).expect("probe mp3 with art");
        assert_eq!(probed.properties.bitrate_kbps, Some(128));
    }

    #[test]
    fn is_compilation_flag_handles_single_and_multibyte_binary_values() {
        use lofty::tag::TagItem;

        let mut tag_one = Tag::new(TagType::Id3v2);
        tag_one.insert(TagItem::new(
            ItemKey::FlagCompilation,
            ItemValue::Binary(vec![1]),
        ));
        assert!(is_compilation_flag(&tag_one));

        let mut tag_be_one = Tag::new(TagType::Id3v2);
        tag_be_one.insert(TagItem::new(
            ItemKey::FlagCompilation,
            ItemValue::Binary(vec![0, 1]),
        ));
        assert!(is_compilation_flag(&tag_be_one));

        let mut tag_zero = Tag::new(TagType::Id3v2);
        tag_zero.insert(TagItem::new(
            ItemKey::FlagCompilation,
            ItemValue::Binary(vec![0, 0]),
        ));
        assert!(!is_compilation_flag(&tag_zero));
    }

    #[test]
    fn probe_audio_file_distinguishes_probe_and_io_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let corrupt = dir.path().join("corrupt.mp3");
        std::fs::write(&corrupt, b"not an mp3 file at all").expect("write corrupt fixture");
        let corrupt_res = probe_audio_file(&corrupt, AudioFormat::Mp3);
        assert!(
            matches!(corrupt_res, Err(AudioProbeError::Probe(_))),
            "expected Probe error for corrupt mp3, got {corrupt_res:?}"
        );

        let missing = dir.path().join("missing.mp3");
        assert!(matches!(
            probe_audio_file(&missing, AudioFormat::Mp3),
            Err(AudioProbeError::Io(_))
        ));
    }

    #[test]
    fn detect_audio_format_by_content_identifies_extensionless_audio_and_ignores_non_audio() {
        let dir = tempfile::tempdir().expect("tempdir");

        let extless_mp3 = dir.path().join("The Innsmouth Look");
        std::fs::write(&extless_mp3, make_valid_mp3_bytes(4)).unwrap();
        assert_eq!(
            detect_audio_format_by_content(&extless_mp3).unwrap(),
            Some(AudioFormat::Mp3)
        );

        let extless_wav = dir.path().join("Untitled Track");
        std::fs::write(&extless_wav, make_valid_wav_bytes(4_410)).unwrap();
        assert_eq!(
            detect_audio_format_by_content(&extless_wav).unwrap(),
            Some(AudioFormat::Wav)
        );

        let icon_file = dir.path().join("Icon\r");
        std::fs::write(&icon_file, b"").unwrap();
        assert_eq!(detect_audio_format_by_content(&icon_file).unwrap(), None);

        let plain_text = dir.path().join("README");
        std::fs::write(&plain_text, b"just plain text").unwrap();
        assert_eq!(detect_audio_format_by_content(&plain_text).unwrap(), None);
    }
}
