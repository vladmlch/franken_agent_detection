//! Clean-room mirror/snapshot guard for read-only `rusqlite` 0.40.2 opens.
//!
//! Validates that a database file is a regular file (never a symlink/FIFO/dir),
//! stays within a caller-supplied byte budget, starts with the SQLite 3 magic
//! header, and has not mutated (including `-wal`, `-shm`, `-journal` sidecars)
//! across open/read boundaries.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::{Connection, SqliteError, open_read_only_with_snapshot_fallback};

/// Standard 16-byte SQLite database file header magic.
pub const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Errors produced while validating or guarding a mirrored SQLite database.
#[derive(Debug, thiserror::Error)]
pub enum MirrorGuardError {
    /// Underlying filesystem error.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// Underlying SQLite facade error.
    #[error(transparent)]
    Sqlite(#[from] SqliteError),
    /// Path is missing, a symlink, a directory, a FIFO, or another non-regular file.
    #[error("refusing non-regular database path '{path}': {reason}")]
    NonRegularFile { path: PathBuf, reason: &'static str },
    /// Database exceeds the configured byte budget.
    #[error("database '{path}' ({len} bytes) exceeds {max_bytes}-byte budget")]
    ExceedsBudget {
        path: PathBuf,
        len: u64,
        max_bytes: u64,
    },
    /// Database file is empty or does not begin with the SQLite 3 header magic.
    #[error("database '{path}' does not have a valid SQLite 3 header")]
    InvalidHeader { path: PathBuf },
    /// Backing database or one of its sidecars changed during the guarded window.
    #[error("database '{path}' changed while guarded ({sidecar})")]
    SnapshotChanged { path: PathBuf, sidecar: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn from_metadata(meta: &Metadata) -> Self {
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
}

/// Captured identity of a SQLite main database file and its optional sidecars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbSnapshotFingerprint {
    main: FileStamp,
    wal: Option<FileStamp>,
    shm: Option<FileStamp>,
    journal: Option<FileStamp>,
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn capture_sidecar_stamp(db_path: &Path, suffix: &str) -> Result<Option<FileStamp>, MirrorGuardError> {
    let path = sidecar_path(db_path, suffix);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(MirrorGuardError::NonRegularFile {
                    path,
                    reason: "sidecar is a symlink",
                });
            }
            if !meta.file_type().is_file() {
                return Err(MirrorGuardError::NonRegularFile {
                    path,
                    reason: "sidecar is not a regular file",
                });
            }
            Ok(Some(FileStamp::from_metadata(&meta)))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(MirrorGuardError::Io(err)),
    }
}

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

fn open_regular_no_follow(path: &Path) -> Result<File, MirrorGuardError> {
    let link_meta = fs::symlink_metadata(path)?;
    if link_meta.file_type().is_symlink() {
        return Err(MirrorGuardError::NonRegularFile {
            path: path.to_path_buf(),
            reason: "symlink refused",
        });
    }
    if !link_meta.file_type().is_file() {
        return Err(MirrorGuardError::NonRegularFile {
            path: path.to_path_buf(),
            reason: "not a regular file",
        });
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
        return Err(MirrorGuardError::NonRegularFile {
            path: path.to_path_buf(),
            reason: "opened descriptor is not a regular file",
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fd_meta.dev() != link_meta.dev() || fd_meta.ino() != link_meta.ino() {
            return Err(MirrorGuardError::SnapshotChanged {
                path: path.to_path_buf(),
                sidecar: "main".to_string(),
            });
        }
    }
    Ok(file)
}

/// Validate a SQLite database file and capture a fingerprint of it and its sidecars.
pub fn validate_sqlite_mirror_file(
    db_path: &Path,
    max_bytes: u64,
) -> Result<DbSnapshotFingerprint, MirrorGuardError> {
    let mut file = open_regular_no_follow(db_path)?;
    let meta = file.metadata()?;
    if meta.len() > max_bytes {
        return Err(MirrorGuardError::ExceedsBudget {
            path: db_path.to_path_buf(),
            len: meta.len(),
            max_bytes,
        });
    }
    if meta.len() < SQLITE_HEADER_MAGIC.len() as u64 {
        return Err(MirrorGuardError::InvalidHeader {
            path: db_path.to_path_buf(),
        });
    }
    let mut magic = [0u8; 16];
    file.read_exact(&mut magic)?;
    if &magic != SQLITE_HEADER_MAGIC {
        return Err(MirrorGuardError::InvalidHeader {
            path: db_path.to_path_buf(),
        });
    }
    Ok(DbSnapshotFingerprint {
        main: FileStamp::from_metadata(&meta),
        wal: capture_sidecar_stamp(db_path, "-wal")?,
        shm: capture_sidecar_stamp(db_path, "-shm")?,
        journal: capture_sidecar_stamp(db_path, "-journal")?,
    })
}

/// Verify that `db_path` and its sidecars still match `before`.
pub fn verify_mirror_unchanged(
    db_path: &Path,
    before: &DbSnapshotFingerprint,
) -> Result<(), MirrorGuardError> {
    let main_meta = fs::symlink_metadata(db_path)?;
    if main_meta.file_type().is_symlink() || !main_meta.file_type().is_file() {
        return Err(MirrorGuardError::NonRegularFile {
            path: db_path.to_path_buf(),
            reason: "no longer a regular file",
        });
    }
    if FileStamp::from_metadata(&main_meta) != before.main {
        return Err(MirrorGuardError::SnapshotChanged {
            path: db_path.to_path_buf(),
            sidecar: "main".to_string(),
        });
    }
    for (suffix, expected) in [
        ("-wal", &before.wal),
        ("-shm", &before.shm),
        ("-journal", &before.journal),
    ] {
        let current = capture_sidecar_stamp(db_path, suffix)?;
        if &current != expected {
            return Err(MirrorGuardError::SnapshotChanged {
                path: db_path.to_path_buf(),
                sidecar: suffix.to_string(),
            });
        }
    }
    Ok(())
}

/// Validate `db_path`, open it read-only via the zero-mutation snapshot
/// fallback policy (`rusqlite` 0.40.2), and verify the source did not change
/// while opening.
pub fn open_guarded_read_only(
    db_path: &Path,
    max_bytes: u64,
) -> Result<(Connection, DbSnapshotFingerprint), MirrorGuardError> {
    let before = validate_sqlite_mirror_file(db_path, max_bytes)?;
    let path_str = db_path.to_str().ok_or_else(|| {
        MirrorGuardError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "database path is not valid UTF-8",
        ))
    })?;
    let conn = open_read_only_with_snapshot_fallback(path_str)?;
    verify_mirror_unchanged(db_path, &before)?;
    Ok((conn, before))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_sample_db(path: &Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO items (name) VALUES ('alpha');",
        )
        .unwrap();
    }

    #[test]
    fn opens_valid_sqlite_db_and_detects_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sample.db");
        create_sample_db(&db);

        let (conn, before) = open_guarded_read_only(&db, 10 * 1024 * 1024).unwrap();
        let name: String = conn
            .inner.query_row("SELECT name FROM items WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(name, "alpha");
        verify_mirror_unchanged(&db, &before).unwrap();

        let wal = sidecar_path(&db, "-wal");
        fs::write(&wal, b"mutated").unwrap();
        let err = verify_mirror_unchanged(&db, &before).unwrap_err();
        assert!(matches!(err, MirrorGuardError::SnapshotChanged { .. }));
    }

    #[test]
    fn rejects_invalid_header_empty_file_and_over_budget() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.db");
        fs::write(&empty, b"").unwrap();
        assert!(matches!(
            validate_sqlite_mirror_file(&empty, 1024),
            Err(MirrorGuardError::InvalidHeader { .. })
        ));

        let junk = dir.path().join("junk.db");
        fs::write(&junk, b"not a sqlite database file").unwrap();
        assert!(matches!(
            validate_sqlite_mirror_file(&junk, 1024),
            Err(MirrorGuardError::InvalidHeader { .. })
        ));

        let db = dir.path().join("budget.db");
        create_sample_db(&db);
        assert!(matches!(
            validate_sqlite_mirror_file(&db, 16),
            Err(MirrorGuardError::ExceedsBudget { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_database() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("real.db");
        create_sample_db(&db);
        let link = dir.path().join("link.db");
        symlink(&db, &link).unwrap();
        assert!(matches!(
            validate_sqlite_mirror_file(&link, 10 * 1024 * 1024),
            Err(MirrorGuardError::NonRegularFile { .. })
        ));
    }
}
