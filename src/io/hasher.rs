use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::domain::ids::ContentHash;

/// Fixed streaming buffer size (64 KiB) for constant-memory hashing.
pub const HASH_BUFFER_SIZE: usize = 64 * 1024;

/// Computes the BLAKE3 [`ContentHash`] and exact byte count by streaming from `reader`
/// in fixed 64 KiB chunks.
pub fn hash_reader<R: Read>(reader: &mut R) -> io::Result<(ContentHash, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; HASH_BUFFER_SIZE];
    let mut total_bytes: u64 = 0;

    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(bytes_read) => {
                hasher.update(&buffer[..bytes_read]);
                total_bytes += bytes_read as u64;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }

    Ok((ContentHash::from_blake3(hasher.finalize()), total_bytes))
}

/// Computes the BLAKE3 [`ContentHash`] and exact byte count of a file opened read-only.
pub fn hash_file(path: &Path) -> io::Result<(ContentHash, u64)> {
    let mut file = File::open(path)?;
    hash_reader(&mut file)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn hash_reader_matches_blake3_across_multi_chunk_payload() {
        // Larger than 64 KiB to exercise multiple streaming iterations.
        let payload: Vec<u8> = (0..(HASH_BUFFER_SIZE * 2 + 1234))
            .map(|i| (i % 251) as u8)
            .collect();
        let expected = ContentHash::from_blake3(blake3::hash(&payload));

        let mut cursor = Cursor::new(&payload);
        let (actual, size) = hash_reader(&mut cursor).expect("stream hash");
        assert_eq!(actual, expected);
        assert_eq!(size, payload.len() as u64);
    }

    #[test]
    fn hash_reader_handles_empty_input() {
        let expected = ContentHash::from_blake3(blake3::hash(b""));
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let (actual, size) = hash_reader(&mut cursor).expect("empty hash");
        assert_eq!(actual, expected);
        assert_eq!(size, 0);
    }

    #[test]
    fn hash_reader_retries_on_interrupted_error() {
        struct InterruptOnceReader<'a> {
            data: &'a [u8],
            pos: usize,
            interrupted: bool,
        }

        impl Read for InterruptOnceReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "simulated EINTR",
                    ));
                }
                let remaining = &self.data[self.pos..];
                let n = remaining.len().min(buf.len());
                buf[..n].copy_from_slice(&remaining[..n]);
                self.pos += n;
                Ok(n)
            }
        }

        let payload = b"retry-after-eintr-payload";
        let mut reader = InterruptOnceReader {
            data: payload,
            pos: 0,
            interrupted: false,
        };
        let (actual, size) = hash_reader(&mut reader).expect("must retry on EINTR");
        assert_eq!(actual, ContentHash::from_blake3(blake3::hash(payload)));
        assert_eq!(size, payload.len() as u64);
    }

    #[test]
    fn hash_file_hashes_temp_file_read_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file_path = dir.path().join("sample.bin");
        let bytes = b"streaming-blake3-verification-payload";
        std::fs::write(&file_path, bytes).expect("write fixture");

        let (actual, size) = hash_file(&file_path).expect("hash file");
        assert_eq!(actual, ContentHash::from_blake3(blake3::hash(bytes)));
        assert_eq!(size, bytes.len() as u64);
    }
}
