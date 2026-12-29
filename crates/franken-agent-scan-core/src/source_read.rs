//! Clean-room bounded regular-file reader without `cap_std` or `unsafe`.
//!
//! Guards connector reads against symlink traversal, FIFO/device open hangs,
//! open-time TOCTOU swaps, and unbounded file reads.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::Path;

/// Platform `O_NOFOLLOW` flag for supported Unix targets.
#[cfg(unix)]
const fn unix_o_nofollow() -> Option<i32> {
    if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )) {
        Some(0x0100)
    } else if cfg!(all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv64",
            target_arch = "loongarch64",
            target_arch = "s390x",
        )
    )) {
        Some(0o40_0000)
    } else if cfg!(all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "m68k",
            target_arch = "powerpc",
            target_arch = "powerpc64",
        )
    )) {
        Some(0o10_0000)
    } else {
        None
    }
}

/// Platform `O_NONBLOCK` flag so a FIFO swapped in between `symlink_metadata`
/// and `open` never hangs the scanner thread.
#[cfg(unix)]
const fn unix_o_nonblock() -> Option<i32> {
    if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )) {
        Some(0x0004)
    } else if cfg!(target_os = "linux") {
        Some(0o4000)
    } else {
        None
    }
}

/// Snapshot identity of an opened regular file.
///
/// On Unix, compares `(dev, ino)` in addition to `(len, modified)`.
#[derive(Debug, Clone)]
pub struct FileSnapshot {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileSnapshot {
    /// Capture a snapshot identity from file metadata.
    #[must_use]
    pub fn from_metadata(meta: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                dev: meta.dev(),
                ino: meta.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }

    /// Return `true` when `other` describes the same regular-file snapshot.
    #[must_use]
    pub fn matches(&self, other: &Metadata) -> bool {
        if !other.is_file() || self.len != other.len() || self.modified != other.modified().ok() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.dev == other.dev() && self.ino == other.ino()
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    /// Byte length observed when the snapshot was captured.
    #[must_use]
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Whether the snapshot length is zero bytes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Open `path` read-only without following a final symlink component,
/// rejecting FIFOs, sockets, directories, devices, and open-time TOCTOU swaps.
pub fn open_regular_file_no_follow(path: &Path) -> io::Result<File> {
    let link_meta = fs::symlink_metadata(path)?;
    let link_type = link_meta.file_type();
    if link_type.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to follow symlink source",
        ));
    }
    if !link_type.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path is not a regular file",
        ));
    }

    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;

        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        let flags = unix_o_nofollow().unwrap_or(0) | unix_o_nonblock().unwrap_or(0);
        if flags != 0 {
            opts.custom_flags(flags);
        }
        opts.open(path)?
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;

    let fd_meta = file.metadata()?;
    if !fd_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "opened descriptor is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fd_meta.dev() != link_meta.dev() || fd_meta.ino() != link_meta.ino() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "source path changed during open",
            ));
        }
    }
    Ok(file)
}

/// Verify that an opened descriptor and its filesystem path still match `before`.
pub fn verify_snapshot_unchanged(
    file: &File,
    path: &Path,
    before: &FileSnapshot,
) -> io::Result<()> {
    let after_fd = file.metadata()?;
    let after_path = fs::symlink_metadata(path)?;
    if !before.matches(&after_fd) || !before.matches(&after_path) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "source file changed while reading",
        ));
    }
    Ok(())
}

/// Streaming reader wrapper that enforces a strict cumulative byte ceiling.
///
/// Fails with [`io::ErrorKind::FileTooLarge`] as soon as total bytes read
/// exceed `limit`.
#[derive(Debug)]
pub struct BudgetReader<R> {
    inner: R,
    bytes_read: u64,
    limit: u64,
}

impl<R> BudgetReader<R> {
    /// Wrap `inner` with an upper bound of `limit` bytes.
    #[must_use]
    pub const fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            bytes_read: 0,
            limit,
        }
    }

    /// Total bytes delivered so far.
    #[must_use]
    pub const fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// Configured byte ceiling.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// Unwrap the underlying reader.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read> Read for BudgetReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.bytes_read = self.bytes_read.saturating_add(count as u64);
        if self.bytes_read > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("source read exceeded {}-byte budget", self.limit),
            ));
        }
        Ok(count)
    }
}

/// Read an entire regular file into memory under `max_bytes` without following
/// symlinks, blocking on FIFOs, or accepting mid-read mutations.
pub fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = open_regular_file_no_follow(path)?;
    let before_meta = file.metadata()?;
    if before_meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "source file ({} bytes) exceeds {max_bytes}-byte budget",
                before_meta.len()
            ),
        ));
    }
    let snapshot = FileSnapshot::from_metadata(&before_meta);
    let mut out = Vec::new();
    let mut reader = BudgetReader::new(file.try_clone()?, max_bytes);
    reader.read_to_end(&mut out)?;
    verify_snapshot_unchanged(&file, path, &snapshot)?;
    Ok(out)
}

/// UTF-8 counterpart to [`read_regular_file_bounded`].
pub fn read_regular_file_string_bounded(path: &Path, max_bytes: u64) -> io::Result<String> {
    let bytes = read_regular_file_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("source file is not valid UTF-8: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn budget_reader_allows_exact_limit_and_rejects_overflow() {
        let mut exact = BudgetReader::new(Cursor::new(b"hello"), 5);
        let mut out = Vec::new();
        exact.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello");
        assert_eq!(exact.bytes_read(), 5);

        let mut over = BudgetReader::new(Cursor::new(b"hello!"), 5);
        let mut out = Vec::new();
        let err = over.read_to_end(&mut out).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn bounded_read_accepts_regular_file_and_rejects_oversized_or_dir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ok.txt");
        fs::write(&file, "payload").unwrap();
        assert_eq!(read_regular_file_string_bounded(&file, 7).unwrap(), "payload");
        let err = read_regular_file_bounded(&file, 6).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
        let err = open_regular_file_no_follow(dir.path()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_without_following() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, "secret").unwrap();
        symlink(&target, &link).unwrap();
        let err = open_regular_file_no_follow(&link).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo should be available on unix");
        assert!(status.success());
        let err = open_regular_file_no_follow(&fifo).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn snapshot_detects_length_modification() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snap.txt");
        fs::write(&path, "abc").unwrap();
        let file = open_regular_file_no_follow(&path).unwrap();
        let snap = FileSnapshot::from_metadata(&file.metadata().unwrap());
        verify_snapshot_unchanged(&file, &path, &snap).unwrap();
        fs::write(&path, "abcdef").unwrap();
        let err = verify_snapshot_unchanged(&file, &path, &snap).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}

#[cfg(test)]
mod n93_source_read_tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn n93_open_regular_file_no_follow_accepts_regular_file() {
        let dir = std::env::temp_dir().join(format!(
            "n93-scan-reg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("sample.jsonl");
        std::fs::write(&file_path, b"ok=true\n").unwrap();
        let mut opened = open_regular_file_no_follow(&file_path).expect("regular file should open");
        let mut buf = String::new();
        opened.read_to_string(&mut buf).unwrap();
        assert_eq!(buf, "ok=true\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn n93_open_regular_file_no_follow_rejects_symlink_invalid_input() {
        let dir = std::env::temp_dir().join(format!(
            "n93-scan-sym-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.jsonl");
        let link = dir.join("link.jsonl");
        std::fs::write(&target, b"secret").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = open_regular_file_no_follow(&link).expect_err("symlink must be rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("symlink"), "unexpected error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn n93_open_regular_file_no_follow_rejects_directory_invalid_input() {
        let dir = std::env::temp_dir().join(format!(
            "n93-scan-dir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let err = open_regular_file_no_follow(&dir).expect_err("directory must be rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("not a regular file"), "unexpected error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn n93_open_regular_file_no_follow_missing_path_returns_not_found() {
        let missing = std::env::temp_dir().join(format!(
            "n93-scan-missing-{}.jsonl",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let err = open_regular_file_no_follow(&missing).expect_err("missing path must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}
