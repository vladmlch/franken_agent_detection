//! Shared SQLite sidecar dependency policy for store-backed connectors.
//!
//! SQLite may read `-wal`, `-shm`, or `-journal` companions while opening or
//! querying a database. Connectors therefore must treat those companions as
//! one dependency bundle: excluded companions make the store inadmissible,
//! present companions contribute freshness evidence, and completion ledgers
//! can retain absent companions whose later appearance invalidates reuse.

use std::path::Path;
#[cfg(feature = "_sqlite-sync")]
use std::path::PathBuf;

#[cfg(feature = "_sqlite-sync")]
use super::file_modified_since;
use super::scan::DiscoveredSourceFile;
#[cfg(feature = "_sqlite-sync")]
use super::utils::path_is_excluded;

/// SQLite companion suffixes and whether they are required to reconstruct
/// committed content. `-shm` is a rebuildable index, so it is freshness and
/// change evidence rather than required reconstruction input.
#[cfg(feature = "_sqlite-sync")]
pub const SQLITE_SIDECARS: [(&str, bool); 3] =
    [("-wal", true), ("-shm", false), ("-journal", true)];

/// Path of a SQLite sidecar beside the canonical database container. SQLite
/// resolves a symlinked database and looks for companions beside the target,
/// so dependency inventory must do the same rather than watching siblings of
/// the symlink spelling.
#[cfg(feature = "_sqlite-sync")]
pub fn sqlite_sidecar_path(db: &Path, suffix: &str) -> PathBuf {
    let container = std::fs::canonicalize(db).unwrap_or_else(|_| db.to_path_buf());
    let mut raw = container.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

/// All sidecar paths in stable lifecycle order, whether present or absent.
#[cfg(feature = "_sqlite-sync")]
pub fn sqlite_sidecar_paths(db: &Path) -> Vec<(PathBuf, bool)> {
    SQLITE_SIDECARS
        .into_iter()
        .map(|(suffix, required)| (sqlite_sidecar_path(db, suffix), required))
        .collect()
}

/// Build a sidecar inventory entry from a primary source without leaking
/// the primary file's size/mtime into an absent companion. `with_fs_metadata`
/// only fills metadata for a path it can stat; therefore the metadata fields
/// must be reset before observing a sidecar whose absence is itself lifecycle
/// evidence.
#[cfg(feature = "_sqlite-sync")]
pub fn sqlite_sidecar_source(
    primary: &DiscoveredSourceFile,
    path: PathBuf,
    required_for_reconstruction: bool,
) -> DiscoveredSourceFile {
    let mut sidecar = primary.clone();
    sidecar.source_path = path;
    sidecar.role = super::scan::DiscoveredSourceRole::MetadataSidecar;
    sidecar.required_for_reconstruction = required_for_reconstruction;
    sidecar.size_bytes = None;
    sidecar.modified_at_ms = None;
    sidecar.with_fs_metadata()
}

/// Whether any companion in the SQLite dependency bundle is excluded. When
/// this is true the whole store must be skipped: the SQLite engine, not the
/// connector, decides which companions it opens during recovery and reads.
#[cfg(feature = "_sqlite-sync")]
pub fn sqlite_sidecars_excluded(db: &Path, excluded_paths: &[PathBuf]) -> bool {
    sqlite_sidecar_paths(db)
        .iter()
        .any(|(path, _)| path_is_excluded(path, excluded_paths))
}

/// Whether any existing, unexcluded companion was modified since `since_ts`.
#[cfg(feature = "_sqlite-sync")]
pub fn sqlite_sidecars_modified_since(
    db: &Path,
    since_ts: Option<i64>,
    excluded_paths: &[PathBuf],
) -> bool {
    sqlite_sidecar_paths(db).iter().any(|(path, _)| {
        !path_is_excluded(path, excluded_paths)
            && path.is_file()
            && file_modified_since(path, since_ts)
    })
}

fn is_absent(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn source_changed(before: &DiscoveredSourceFile, after: &DiscoveredSourceFile) -> bool {
    if before.source_path != after.source_path {
        return true;
    }
    // Absent dependency entries are meaningful lifecycle evidence: an
    // absence-to-appearance transition must invalidate completion, while
    // absence-to-absence must not.
    if before.size_bytes.is_none() && before.modified_at_ms.is_none() {
        return after.size_bytes.is_some()
            || after.modified_at_ms.is_some()
            || !is_absent(&before.source_path);
    }
    before.fs_metadata_changed()
}

/// Compare two same-shaped dependency inventories captured before and after
/// parsing. Callers should withhold completion when this returns true.
pub fn dependency_sources_changed(
    before: &[DiscoveredSourceFile],
    after: &[DiscoveredSourceFile],
) -> bool {
    before.len() != after.len()
        || before
            .iter()
            .zip(after.iter())
            .any(|(before_source, after_source)| source_changed(before_source, after_source))
}

#[cfg(all(test, feature = "_sqlite-sync"))]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn sidecars_follow_the_canonical_sqlite_container() {
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real.db");
        fs::write(&real, b"db").unwrap();
        #[cfg(unix)]
        {
            let link = dir.path().join("link.db");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                sqlite_sidecar_path(&link, "-wal"),
                real.with_file_name("real.db-wal")
            );
        }
        assert_eq!(
            sqlite_sidecar_path(&real, "-journal"),
            real.with_file_name("real.db-journal")
        );
    }

    #[test]
    fn exclusion_probe_does_not_require_sidecars_to_exist() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("store.db");
        fs::write(&db, b"db").unwrap();
        let wal = sqlite_sidecar_path(&db, "-wal");
        assert!(sqlite_sidecars_excluded(&db, &[wal]));
        assert!(!sqlite_sidecars_excluded(&db, std::slice::from_ref(&db)));
    }
}
