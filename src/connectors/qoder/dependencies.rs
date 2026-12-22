//! Declare exactly the admitted title-store files before reading them.

use crate::connectors::checked_scan::ScanFailures;
use crate::connectors::file_modified_since;
use crate::connectors::scan::{DiscoveredSourceFile, DiscoveredSourceRole, ScanContext, ScanRoot};
use crate::connectors::sqlite_dependencies::{sqlite_sidecar_paths, sqlite_sidecars_excluded};
use crate::connectors::utils::path_is_excluded;
use std::path::{Path, PathBuf};

pub(super) fn title_store_sources(
    ctx: &ScanContext,
    root: &ScanRoot,
    transcript: &Path,
    excluded_paths: &[PathBuf],
    resolve: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Vec<DiscoveredSourceFile> {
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
    let mut candidates = vec![(db.clone(), true, DiscoveredSourceRole::SqliteDatabase)];
    candidates.extend(
        sqlite_sidecar_paths(&db)
            .into_iter()
            .map(|(path, include_when_absent)| {
                (
                    path,
                    include_when_absent,
                    DiscoveredSourceRole::MetadataSidecar,
                )
            }),
    );
    // Excluding any SQLite companion withdraws the whole optional store:
    // the SQLite reader must never discover and read that companion itself.
    // Follow a symlinked database for the primary-file check, while the
    // companion policy above watches paths beside SQLite's canonical target.
    if path_is_excluded(&db, excluded_paths)
        || sqlite_sidecars_excluded(&db, excluded_paths)
        || !std::fs::metadata(&db).is_ok_and(|metadata| metadata.is_file())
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

/// Return the exact subagent metadata sidecar and the currently present task
/// sidecars that may contribute model/description provenance. The exact
/// metadata path is returned even when absent so source-completion ledgers can
/// notice its later appearance; task sidecars are a producer-controlled small
/// JSON set in the same `subagents` directory and are inventoried only when
/// present because their task ids are not derivable from the transcript name.
pub(super) fn subagent_sidecar_paths(
    transcript: &Path,
    excluded_paths: &[PathBuf],
    failures: &mut ScanFailures,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let metadata = transcript.with_extension("meta.json");
    if !path_is_excluded(&metadata, excluded_paths) {
        paths.push(metadata);
    }

    let Some(subagents_dir) = transcript.parent() else {
        return paths;
    };
    let mut task_paths: Vec<PathBuf> =
        crate::connectors::checked_scan::read_dir_optional_entries_or_record_failure(
            failures,
            subagents_dir,
        )
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| {
            let is_task_json = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("task-"))
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
            is_task_json && !path_is_excluded(path, excluded_paths) && path.is_file()
        })
        .collect();
    task_paths.sort();
    paths.extend(task_paths);
    paths
}

pub(super) fn subagent_sources(
    root: &ScanRoot,
    transcript: &Path,
    excluded_paths: &[PathBuf],
    failures: &mut ScanFailures,
) -> Vec<DiscoveredSourceFile> {
    subagent_sidecar_paths(transcript, excluded_paths, failures)
        .into_iter()
        .map(|path| {
            DiscoveredSourceFile::new(
                "qoder",
                root,
                path,
                DiscoveredSourceRole::MetadataSidecar,
                false,
            )
            .with_fs_metadata()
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

pub(super) fn changed(before: &[DiscoveredSourceFile], after: &[DiscoveredSourceFile]) -> bool {
    crate::connectors::sqlite_dependencies::dependency_sources_changed(before, after)
}
