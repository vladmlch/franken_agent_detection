//! Declare exactly the admitted title-store files before reading them.

use crate::connectors::file_modified_since;
use crate::connectors::scan::{DiscoveredSourceFile, DiscoveredSourceRole, ScanContext, ScanRoot};
use crate::connectors::utils::path_is_excluded;
use std::path::{Path, PathBuf};

pub(super) fn title_store_sources(
    ctx: &ScanContext,
    root: &ScanRoot,
    transcript: &Path,
    excluded_paths: &[PathBuf],
    resolve: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Vec<DiscoveredSourceFile> {
    const SIDECARS: [(&str, bool); 3] = [("-wal", true), ("-shm", false), ("-journal", true)];

    if !cfg!(any(
        feature = "cursor",
        feature = "opencode",
        feature = "devin",
        feature = "qoder-sqlite"
    )) || !ctx.allow_local_default_stores
        || root.origin.is_remote()
    {
        return Vec::new();
    }
    let Some(db) = resolve(transcript) else {
        return Vec::new();
    };
    let mut candidates = Vec::with_capacity(1 + SIDECARS.len());
    candidates.push((db.clone(), true, DiscoveredSourceRole::SqliteDatabase));
    for (suffix, include_when_absent) in SIDECARS {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        candidates.push((
            PathBuf::from(path),
            include_when_absent,
            DiscoveredSourceRole::MetadataSidecar,
        ));
    }
    // Excluding any SQLite companion withdraws the whole optional store:
    // the SQLite reader must never discover and read that companion itself.
    if candidates
        .iter()
        .any(|(path, _, _)| path_is_excluded(path, excluded_paths))
        || !std::fs::symlink_metadata(&db).is_ok_and(|metadata| metadata.is_file())
    {
        return Vec::new();
    }
    candidates
        .into_iter()
        .filter(|(path, include_when_absent, _)| *include_when_absent || path.is_file())
        .map(|(path, _, role)| {
            DiscoveredSourceFile::new("qoder", root, path, role, false).with_fs_metadata()
        })
        .collect()
}

pub(super) fn existing_sources(
    sources: Vec<DiscoveredSourceFile>,
) -> impl Iterator<Item = DiscoveredSourceFile> {
    sources
        .into_iter()
        .filter(|source| source.source_path.is_file())
}

pub(super) fn modified_since(sources: &[DiscoveredSourceFile], since: Option<i64>) -> bool {
    sources
        .iter()
        .filter(|source| source.source_path.is_file())
        .any(|source| file_modified_since(&source.source_path, since))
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
    // Absent -wal/-journal entries are kept in required_sidecars so hosts can
    // record {"absent": true} and invalidate cache hits if a sidecar appears.
    // Treating absence-to-absence as unchanged lets hooks.complete() run.
    if before.size_bytes.is_none() && before.modified_at_ms.is_none() {
        return after.size_bytes.is_some()
            || after.modified_at_ms.is_some()
            || !is_absent(&before.source_path);
    }
    before.fs_metadata_changed()
}

pub(super) fn changed(before: &[DiscoveredSourceFile], after: &[DiscoveredSourceFile]) -> bool {
    before.len() != after.len()
        || before
            .iter()
            .zip(after.iter())
            .any(|(before_source, after_source)| source_changed(before_source, after_source))
}
