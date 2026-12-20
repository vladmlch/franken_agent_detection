//! Declare exactly the admitted title-store files before reading them.

use std::path::{Path, PathBuf};
use crate::connectors::file_modified_since;
use crate::connectors::scan::{DiscoveredSourceFile, DiscoveredSourceRole, ScanContext, ScanRoot};
use crate::connectors::utils::path_is_excluded;

pub(super) fn title_store_sources(
    ctx: &ScanContext,
    root: &ScanRoot,
    transcript: &Path,
    excluded_paths: &[PathBuf],
    resolve: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Vec<DiscoveredSourceFile> {
    if !cfg!(any(feature = "cursor", feature = "opencode", feature = "devin", feature = "qoder-sqlite"))
        || !ctx.allow_local_default_stores || root.origin.is_remote()
    {
        return Vec::new();
    }
    let Some(db) = resolve(transcript) else { return Vec::new(); };
    let mut paths = vec![db.clone()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        paths.push(PathBuf::from(path));
    }
    // Excluding any SQLite companion withdraws the whole optional store:
    // the SQLite reader must never discover and read that companion itself.
    if paths.iter().any(|path| path_is_excluded(path, excluded_paths))
        || !std::fs::symlink_metadata(&db).is_ok_and(|metadata| metadata.is_file())
    {
        return Vec::new();
    }
    paths.into_iter().enumerate().filter(|(_, path)| path.is_file()).map(|(index, path)| {
        DiscoveredSourceFile::new(
            "qoder", root, path,
            if index == 0 { DiscoveredSourceRole::SqliteDatabase } else { DiscoveredSourceRole::MetadataSidecar },
            false,
        ).with_fs_metadata()
    }).collect()
}

pub(super) fn modified_since(sources: &[DiscoveredSourceFile], since: Option<i64>) -> bool {
    sources.iter().any(|source| file_modified_since(&source.source_path, since))
}

pub(super) fn changed(before: &[DiscoveredSourceFile], after: &[DiscoveredSourceFile]) -> bool {
    before.iter().map(|source| &source.source_path).ne(after.iter().map(|source| &source.source_path))
        || before.iter().any(DiscoveredSourceFile::fs_metadata_changed)
}
