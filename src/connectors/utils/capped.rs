//! Enforce the byte budget during I/O, not after an unbounded allocation.

use std::io::{self, Read};
use std::path::Path;

use super::MAX_SCAN_FILE_BYTES;

/// Counting reader wrapper that fails as soon as more than `limit` bytes are
/// consumed. Unlike `read_capped_bytes`, this preserves streaming parsing for
/// large newline-oriented formats while enforcing the same byte budget.
pub(crate) struct CappedReader<R> {
    inner: R,
    limit: u64,
    bytes_read: u64,
}

impl<R> CappedReader<R> {
    pub(crate) const fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            limit,
            bytes_read: 0,
        }
    }
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.bytes_read = self
            .bytes_read
            .checked_add(u64::try_from(read).unwrap_or(u64::MAX))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "read byte count overflow")
            })?;
        if self.bytes_read > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("source exceeds the {} byte scan cap", self.limit),
            ));
        }
        Ok(read)
    }
}

pub(super) fn read_capped(path: &Path) -> io::Result<Option<String>> {
    decode_utf8(read_capped_bytes(path)?)
}

pub(super) fn read_capped_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = super::open_regular_no_follow(path)?;
    // Inspect the opened object, not a potentially replaced pathname. Metadata
    // is only an optimization: the reader below enforces the limit even when
    // metadata fails, underreports size, or the file grows after this check.
    if file
        .metadata()
        .is_ok_and(|metadata| metadata.len() > MAX_SCAN_FILE_BYTES)
    {
        return Ok(None);
    }
    read_limited_bytes(file, MAX_SCAN_FILE_BYTES)
}

fn read_limited_bytes(reader: impl Read, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let probe_limit = limit
        .checked_add(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "read limit overflow"))?;
    let mut bytes = Vec::new();
    reader.take(probe_limit).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn decode_utf8(bytes: Option<Vec<u8>>) -> io::Result<Option<String>> {
    // Test the byte budget before UTF-8: a probe ending within a multibyte
    // character is an oversized source, not a corrupt accepted source.
    bytes
        .map(|bytes| {
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.utf8_error()))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Cursor, Seek, Write};

    fn read_limited(reader: impl Read, limit: u64) -> io::Result<Option<String>> {
        decode_utf8(read_limited_bytes(reader, limit)?)
    }

    #[test]
    fn binary_read_preserves_non_utf8_and_enforces_the_same_budget() {
        let bytes = [0xff, 0x00, 0x80];
        assert_eq!(
            read_limited_bytes(&bytes[..], 3).unwrap(),
            Some(bytes.to_vec())
        );
        assert!(read_limited_bytes(&bytes[..], 2).unwrap().is_none());
        let mut source = Endless::default();
        assert!(read_limited_bytes(&mut source, 64).unwrap().is_none());
        assert_eq!(source.bytes_read, 65);
    }

    #[derive(Default)]
    struct Endless {
        bytes_read: usize,
    }

    impl Read for Endless {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            buffer.fill(b'x');
            self.bytes_read += buffer.len();
            Ok(buffer.len())
        }
    }

    #[test]
    fn capped_read_stops_an_endless_source_after_one_probe_byte() {
        let mut source = Endless::default();
        assert!(read_limited(&mut source, 64).unwrap().is_none());
        assert_eq!(source.bytes_read, 65);
    }

    #[test]
    fn capped_read_accepts_exact_limit_and_preserves_utf8() {
        for text in ["", "plain text", "日本語\r\n", "\u{feff}hello"] {
            assert_eq!(
                read_limited(text.as_bytes(), text.len() as u64).unwrap(),
                Some(text.to_string())
            );
        }
        assert!(read_limited("é".as_bytes(), 1).unwrap().is_none());
        assert!(read_limited(&b"x"[..], 0).unwrap().is_none());
    }

    #[test]
    fn capped_read_rejects_invalid_utf8_only_when_within_budget() {
        let error = read_limited(&b"\xff"[..], 1).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(read_limited(&b"\xffx"[..], 1).unwrap().is_none());
    }

    #[test]
    fn capped_read_propagates_failure_after_a_valid_prefix() {
        struct Failing(Cursor<Vec<u8>>);
        impl Read for Failing {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.0.position() == self.0.get_ref().len() as u64 {
                    Err(io::Error::other("injected read failure"))
                } else {
                    self.0.read(buffer)
                }
            }
        }
        let error = read_limited(Failing(Cursor::new(b"prefix".to_vec())), 64).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "injected read failure");
    }

    #[test]
    fn capped_read_retries_interrupted_reads() {
        struct Interrupted(bool);
        impl Read for Interrupted {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, false) {
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(0)
                }
            }
        }
        let text = read_limited(Interrupted(true), 8).unwrap();
        assert_eq!(text, Some(String::new()));
    }

    #[test]
    fn capped_read_bounds_a_file_that_grew_after_metadata() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("growing-session.json");
        std::fs::write(&path, b"small")?;
        let mut file = File::open(&path)?;
        assert!(file.metadata()?.len() < 8);
        let mut writer = std::fs::OpenOptions::new().append(true).open(&path)?;
        writer.write_all(&[b'x'; 128])?;
        writer.flush()?;
        // Exercise the same backstop used after the optimistic metadata check.
        assert!(read_limited(&mut file, 8)?.is_none());
        assert_eq!(file.stream_position()?, 9);
        assert_eq!(std::fs::metadata(&path)?.len(), 133);
        Ok(())
    }

    #[test]
    fn capped_read_rejects_unrepresentable_probe_limit() {
        let error = read_limited(&b""[..], u64::MAX).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn read_capped_rejects_directory_and_symlink() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let dir_err = read_capped(dir.path()).unwrap_err();
        assert_eq!(dir_err.kind(), io::ErrorKind::InvalidInput);

        #[cfg(unix)]
        {
            let target = dir.path().join("target.txt");
            std::fs::write(&target, b"hello")?;
            let link = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&target, &link)?;
            assert!(read_capped(&link).is_err());
        }
        Ok(())
    }

    #[test]
    fn capped_reader_streams_exact_limit_and_rejects_one_extra_byte() {
        use std::io::Read as _;
        for (input, limit, expect_error) in
            [(b"abc".as_slice(), 3, false), (b"abcd".as_slice(), 3, true)]
        {
            let mut reader = CappedReader::new(input, limit);
            let mut out = Vec::new();
            let result = reader.read_to_end(&mut out);
            if expect_error {
                let error = result.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("scan cap"));
            } else {
                assert_eq!(result.unwrap(), input.len());
                assert_eq!(out, input);
            }
        }
    }
}
