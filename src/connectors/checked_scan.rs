//! Local fix (cass review 2026-11-02, F5 — generalized by F9): a store that
//! cannot be read must surface as a scan error so the host keeps the
//! watermark and retries, instead of a log line plus a successful
//! (incomplete) scan. Devin's F5 module (`devin/checked_scan.rs`) is the
//! original; this generalizes it for the remaining store-style SQLite
//! connectors (`OpenCode`, `Cursor`, `Crush`, `Hermes`, `Goose`), keeping the
//! exact F5 error contract per connector.
//!
//! The one deliberate non-error (cass follow-up to F9, 2026-11-07): a store
//! that is a *valid but empty* database — a 0-byte main file with no `-wal`
//! content, or a schema with no tables at all — is a fresh install, not a
//! failure: it yields no sessions with `Ok`, logged at debug.

use std::path::Path;

use anyhow::{Result, anyhow};

#[cfg(feature = "_sqlite-sync")]
use super::sqlite_sync;
#[cfg(feature = "_sqlite-sync")]
use crate::types::NormalizedConversation;

/// The F9 empty-store rule in streaming form: whether `path` is a valid but
/// empty store that scans to `Ok` with no sessions (one debug line) instead
/// of reaching the connector's read — the same skip
/// [`collect_databases_checked`] applies before invoking `load`.
#[cfg(any(feature = "cursor", feature = "opencode", feature = "devin"))]
pub fn skip_provably_empty_store(connector: &str, path: &Path) -> bool {
    if sqlite_sync::store_is_provably_empty(path) {
        tracing::debug!(
            "{connector} sqlite: {} is an empty database; nothing to read",
            path.display()
        );
        true
    } else {
        false
    }
}

const MAX_FAILURE_SAMPLES: usize = 8;
/// Streaming sibling of `collect_databases_checked` with the same F5
/// contract, for the store connectors whose `scan_with_source_boundaries`
/// walks discovered sources (master's source-boundary scan): healthy
/// sources still emit and completion hooks still fire while failures
/// accumulate, and the scan finishes with the first typed root error wrapped
/// in a bounded summary naming failed paths so downstream recovery logic can
/// still downcast `std::io::Error` while the host keeps the watermark and
/// retries.
/// Compatibility alias for upstream `SourceReadFailures`.
pub type SourceReadFailures = ScanFailures;

pub struct ScanFailures {
    connector: &'static str,
    source_kind: &'static str,
    first_error: Option<anyhow::Error>,
    count: usize,
    samples: Vec<String>,
    omitted: usize,
}

impl ScanFailures {
    #[allow(dead_code)]
    pub const fn new(connector: &'static str) -> Self {
        Self {
            connector,
            source_kind: "database",
            first_error: None,
            count: 0,
            samples: Vec::new(),
            omitted: 0,
        }
    }

    /// File-backed connectors use the same deferred-error contract as stores.
    pub const fn sources(connector: &'static str) -> Self {
        Self {
            connector,
            source_kind: "source",
            first_error: None,
            count: 0,
            samples: Vec::new(),
            omitted: 0,
        }
    }

    pub fn record(&mut self, path: &Path, error: impl Into<anyhow::Error>) {
        let error = error.into();
        tracing::warn!(
            "{}: failed to read {}: {error:#}",
            self.connector,
            path.display()
        );
        self.record_sample(path.display().to_string());
        let should_replace = self.first_error.as_ref().is_none_or(|existing| {
            existing.downcast_ref::<std::io::Error>().is_none()
                && error.downcast_ref::<std::io::Error>().is_some()
        });
        if should_replace {
            self.first_error = Some(error);
        }
    }

    /// Fold an already-formatted failure message (e.g. the Cursor targeted
    /// lookup's open failures) into the same end-of-scan error.
    #[allow(dead_code)]
    pub fn push(&mut self, message: String) {
        tracing::warn!("{} sqlite: {message}", self.connector);
        self.record_sample(message.clone());
        if self.first_error.is_none() {
            self.first_error = Some(anyhow!(message));
        }
    }

    fn record_sample(&mut self, sample: String) {
        self.count = self.count.saturating_add(1);
        if self.samples.len() < MAX_FAILURE_SAMPLES {
            self.samples.push(sample);
        } else {
            self.omitted = self.omitted.saturating_add(1);
        }
    }

    pub fn finish(self) -> Result<()> {
        let Some(error) = self.first_error else {
            return Ok(());
        };
        let summary = if self.omitted > 0 {
            format!(
                "{} scan incomplete: {} {}(s) failed: {} (+{} more omitted)",
                self.connector,
                self.count,
                self.source_kind,
                self.samples.join("; "),
                self.omitted
            )
        } else {
            format!(
                "{} scan incomplete: {} {}(s) failed: {}",
                self.connector,
                self.count,
                self.source_kind,
                self.samples.join("; ")
            )
        };
        // Attach the bounded summary as outer context so `downcast_ref::<io::Error>()`
        // and `.chain().find_map(...)` still resolve the actual typed root error.
        Err(error.context(summary))
    }

    /// Verify that a symlink at `path` resolves to an accessible target via
    /// `std::fs::metadata`.
    ///
    /// Returns `true` when `metadata(path)` succeeds. Returns `false` and
    /// records a failure in `self` when resolving the target fails (e.g.,
    /// `NotFound` for a dangling symlink or `PermissionDenied` for an
    /// unreadable target).
    #[allow(dead_code)]
    pub fn verify_symlink_target(&mut self, path: &Path) -> bool {
        match std::fs::metadata(path) {
            Ok(_) => true,
            Err(error) => {
                let reason = match error.kind() {
                    std::io::ErrorKind::NotFound => "dangling symlink",
                    std::io::ErrorKind::PermissionDenied => "unreadable symlink target",
                    _ => "broken symlink target",
                };
                self.record(path, anyhow::Error::new(error).context(reason));
                false
            }
        }
    }

    /// Inspect a single [`walkdir::WalkDir`] iterator item, returning
    /// `Some(entry)` when healthy or recording a scan failure and returning
    /// `None` when the walk hit an I/O error or encountered a broken/dangling
    /// or unreadable symlink.
    ///
    /// Replaces `WalkDir::into_iter().flatten()`, which silently drops walk
    /// errors and leaves unfollowed broken symlink subtrees unreported as zero
    /// sessions.
    #[allow(dead_code)]
    pub fn walk_dir_entry_or_record_failure(
        &mut self,
        item: std::result::Result<walkdir::DirEntry, walkdir::Error>,
        fallback_path: &Path,
    ) -> Option<walkdir::DirEntry> {
        match item {
            Ok(entry) => {
                if entry.path_is_symlink() && !self.verify_symlink_target(entry.path()) {
                    return None;
                }
                Some(entry)
            }
            Err(error) => {
                let path = error
                    .path()
                    .map_or_else(|| fallback_path.to_path_buf(), Path::to_path_buf);
                let typed = if error.io_error().is_some() {
                    error.into_io_error().map_or_else(
                        || unreachable!("checked error.io_error().is_some()"),
                        anyhow::Error::new,
                    )
                } else {
                    anyhow::Error::new(error)
                };
                self.record(&path, typed);
                None
            }
        }
    }

    /// Check whether a direct candidate path exists as any filesystem object,
    /// recording the same dangling-symlink and stat failures as
    /// [`Self::check_candidate_file_or_record_failure`]. Scan roots may be
    /// either exact files or directories, so they need the existence check
    /// without the regular-file filter.
    #[allow(dead_code)]
    pub fn check_candidate_path_or_record_failure(&mut self, path: &Path) -> bool {
        match std::fs::metadata(path) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(path) {
                    Ok(_) => {
                        self.record(path, anyhow::Error::new(error).context("dangling symlink"));
                    }
                    Err(lstat_error) if lstat_error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(lstat_error) => {
                        self.record(
                            path,
                            anyhow::Error::new(lstat_error)
                                .context("failed to inspect symlink metadata"),
                        );
                    }
                }
                false
            }
            Err(error) => {
                self.record(
                    path,
                    anyhow::Error::new(error).context("failed to stat candidate path"),
                );
                false
            }
        }
    }

    /// Check whether a direct candidate path is a regular file, recording a
    /// scan failure when `path` is a dangling symlink (`metadata` fails with
    /// `NotFound` while `symlink_metadata` succeeds) or fails to stat for any
    /// reason other than plain absence.
    #[allow(dead_code)]
    pub fn check_candidate_file_or_record_failure(&mut self, path: &Path) -> bool {
        match std::fs::metadata(path) {
            Ok(meta) => meta.is_file(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(path) {
                    Ok(_) => {
                        self.record(path, anyhow::Error::new(error).context("dangling symlink"));
                    }
                    Err(lstat_error) if lstat_error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(lstat_error) => {
                        self.record(
                            path,
                            anyhow::Error::new(lstat_error)
                                .context("failed to inspect symlink metadata"),
                        );
                    }
                }
                false
            }
            Err(error) => {
                self.record(
                    path,
                    anyhow::Error::new(error).context("failed to stat candidate path"),
                );
                false
            }
        }
    }
}

fn collect_read_dir_entries_or_record_failures(
    failures: &mut ScanFailures,
    path: &Path,
    entries: std::fs::ReadDir,
) -> Vec<std::fs::DirEntry> {
    let mut out = Vec::new();
    for item in entries {
        match item {
            Ok(entry) => match entry.file_type() {
                Ok(kind) => {
                    if kind.is_symlink() && !failures.verify_symlink_target(&entry.path()) {
                        continue;
                    }
                    out.push(entry);
                }
                Err(error) => failures.record(
                    &entry.path(),
                    anyhow::Error::new(error).context("failed to inspect a directory entry"),
                ),
            },
            Err(error) => failures.record(
                path,
                anyhow::Error::new(error).context("failed to read a directory entry"),
            ),
        }
    }
    out
}

/// Read one required directory while retaining both open and per-entry
/// iteration failures for the final scan result. Broken symlink entries are
/// skipped after being recorded, matching [`checked_walk`].
#[cfg(any(feature = "devin", test))]
pub fn read_dir_entries_or_record_failure(
    failures: &mut ScanFailures,
    path: &Path,
) -> Vec<std::fs::DirEntry> {
    match std::fs::read_dir(path) {
        Ok(entries) => collect_read_dir_entries_or_record_failures(failures, path, entries),
        Err(error) => {
            failures.record(path, error);
            Vec::new()
        }
    }
}

/// Read one optional directory without an `exists()`/`read_dir()` race.
/// Plain absence is a healthy empty result; every other open failure is
/// retained for the final scan result exactly as in
/// [`read_dir_entries_or_record_failure`].
pub fn read_dir_optional_entries_or_record_failure(
    failures: &mut ScanFailures,
    path: &Path,
) -> Vec<std::fs::DirEntry> {
    match std::fs::read_dir(path) {
        Ok(entries) => collect_read_dir_entries_or_record_failures(failures, path, entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            failures.record(path, error);
            Vec::new()
        }
    }
}

/// Whether a path exists at least as an lstat-visible object, or cannot even
/// be inspected for a reason other than plain absence. Implicit default roots
/// use this broader admission rule than `is_dir()`: dangling symlinks and
/// permission/stat failures must reach checked traversal so they are recorded
/// as retryable scan failures instead of being silently treated as unrelated.
pub fn present_or_io_error(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Whether an unrecognized explicit root exhibits an I/O failure that a scan
/// must surface. Root recognition normally inspects content shape, but an
/// unreadable directory cannot prove that shape; admitting it lets the checked
/// `walk/read_dir` layer record the retryable error instead of silently treating
/// the explicit root as unrelated. Plain absence is not an error.
#[allow(dead_code)]
pub fn explicit_root_has_io_failure(path: &Path) -> bool {
    fn plain_absence(error: &std::io::Error) -> bool {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    }

    let lstat = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return !plain_absence(&error),
    };
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => match std::fs::read_dir(path) {
            Ok(mut entries) => entries.next().is_some_and(|entry| entry.is_err()),
            Err(error) => !plain_absence(&error),
        },
        Ok(_) => false,
        Err(error) => !plain_absence(&error) || lstat.file_type().is_symlink(),
    }
}

/// Walk admitted paths while retaining traversal failures for the final scan
/// result. Excluded subtrees are pruned before their entries are inspected.
pub fn checked_walk<'a>(
    root: &'a Path,
    max_depth: usize,
    excluded: impl Fn(&Path) -> bool + 'a,
    failures: &'a mut ScanFailures,
) -> impl Iterator<Item = walkdir::DirEntry> + 'a {
    walkdir::WalkDir::new(root)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(move |entry| !excluded(entry.path()))
        .filter_map(move |item| failures.walk_dir_entry_or_record_failure(item, root))
}

/// Free-function helper delegating to
/// [`ScanFailures::walk_dir_entry_or_record_failure`].
#[allow(dead_code)]
pub fn walk_dir_entry_or_record_failure(
    failures: &mut ScanFailures,
    item: std::result::Result<walkdir::DirEntry, walkdir::Error>,
    fallback_path: &Path,
) -> Option<walkdir::DirEntry> {
    failures.walk_dir_entry_or_record_failure(item, fallback_path)
}

/// Read every candidate database, keep the healthy results, and return
/// `Err` naming each failed path so the host keeps the watermark and
/// retries. `connector` labels the log and error messages (`OpenCode`,
/// `Cursor`, `Devin`, ...).
///
/// A store that is a valid but empty database never reaches `load`: there
/// is nothing to read, and a fresh install must not report a scan error on
/// every index run.
///
/// Retained from cass's collect-style scans even though master's streaming
/// architecture replaced every production caller (the streaming siblings
/// above carry the same F5/F9 contract, and `skip_provably_empty_store`
/// applies the same skip): the collect form is the reference implementation
/// of the shared error contract, and its tests below pin the full
/// empty-store matrix (0-byte, no-tables, schema drift, non-database) in
/// one place. Silence `dead_code` for the non-test build accordingly.
#[allow(dead_code)]
#[cfg(feature = "_sqlite-sync")]
pub fn collect_databases_checked<P: AsRef<Path>>(
    connector: &str,
    paths: impl IntoIterator<Item = P>,
    mut load: impl FnMut(&Path) -> Result<Vec<NormalizedConversation>>,
) -> Result<Vec<NormalizedConversation>> {
    let mut conversations = Vec::new();
    let mut failures = Vec::new();
    for path in paths {
        let path = path.as_ref();
        // cass follow-up to F9 (2026-11-07): a provably empty store is a
        // fresh install, not a failure — 0 sessions, one debug line, and
        // the connector is never invoked for it.
        if sqlite_sync::store_is_provably_empty(path) {
            tracing::debug!(
                "{connector} sqlite: {} is an empty database; nothing to read",
                path.display()
            );
            continue;
        }
        match load(path) {
            Ok(found) => conversations.extend(found),
            Err(error) => {
                tracing::warn!(
                    "{connector} sqlite: failed to read {}: {error:#}",
                    path.display()
                );
                failures.push(format!("{}: {error:#}", path.display()));
            }
        }
    }
    if failures.is_empty() {
        Ok(conversations)
    } else {
        Err(anyhow!(
            "{connector} scan incomplete: {} database(s) failed: {}",
            failures.len(),
            failures.join("; ")
        ))
    }
}

#[cfg(test)]
mod core_tests {
    use super::*;
    use std::io;

    #[test]
    fn preserves_typed_io_errors_and_bounds_failure_samples() {
        for kind in [
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::InvalidData,
            io::ErrorKind::FileTooLarge,
        ] {
            let mut failures = ScanFailures::sources("Codex");
            failures.record(
                Path::new("first.jsonl"),
                anyhow::Error::new(io::Error::new(kind, "root failure"))
                    .context("inner read context"),
            );
            failures.record(
                Path::new("second.jsonl"),
                anyhow::Error::new(io::Error::other("later failure")),
            );
            let err = failures.finish().unwrap_err();
            assert_eq!(
                err.downcast_ref::<io::Error>().map(io::Error::kind),
                Some(kind)
            );
            assert_eq!(
                err.chain()
                    .find_map(|cause| cause.downcast_ref::<io::Error>())
                    .map(io::Error::kind),
                Some(kind)
            );
            let rendered = format!("{err:#}");
            assert!(rendered.contains("2 source(s) failed"));
            assert!(rendered.contains("first.jsonl"));
            assert!(rendered.contains("second.jsonl"));
        }

        let mut many = ScanFailures::sources("Test");
        for idx in 0..20 {
            many.record(
                Path::new(&format!("source-{idx}.jsonl")),
                anyhow!("error body {idx}"),
            );
        }
        assert_eq!(many.count, 20);
        assert_eq!(many.samples.len(), MAX_FAILURE_SAMPLES);
        assert_eq!(many.omitted, 12);
        let rendered = format!("{:#}", many.finish().unwrap_err());
        assert!(rendered.contains("20 source(s) failed"));
        assert!(rendered.contains("(+12 more omitted)"));
        assert!(rendered.contains("source-0.jsonl"));
        assert!(rendered.contains("source-7.jsonl"));
        assert!(!rendered.contains("source-8.jsonl"));
        assert!(!rendered.contains("error body 19"));
    }

    #[cfg(unix)]
    #[test]
    fn walk_dir_error_preserves_io_error_kind() {
        let mut failures = ScanFailures::sources("WalkTest");
        let missing = Path::new("/nonexistent-path-for-checked-scan-test");
        for item in walkdir::WalkDir::new(missing) {
            assert!(
                failures
                    .walk_dir_entry_or_record_failure(item, missing)
                    .is_none()
            );
        }
        let err = failures.finish().unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn read_dir_open_error_is_recorded() {
        let mut failures = ScanFailures::sources("ReadDirTest");
        let missing = Path::new("/nonexistent-path-for-checked-read-dir-test");
        assert!(read_dir_entries_or_record_failure(&mut failures, missing).is_empty());
        let err = failures.finish().unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::NotFound)
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_dir_dangling_symlink_is_recorded_and_skipped() {
        let dir = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), dir.path().join("dangling"))
            .unwrap();
        let mut failures = ScanFailures::sources("ReadDirTest");
        assert!(read_dir_entries_or_record_failure(&mut failures, dir.path()).is_empty());
        let rendered = format!("{:#}", failures.finish().unwrap_err());
        assert!(rendered.contains("dangling symlink"));
    }

    #[test]
    fn optional_read_dir_not_found_is_empty_without_failure() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("missing");
        let mut failures = ScanFailures::sources("ReadDirTest");
        assert!(read_dir_optional_entries_or_record_failure(&mut failures, &missing).is_empty());
        failures.finish().unwrap();
    }

    #[test]
    fn optional_read_dir_not_a_directory_is_recorded() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("regular-file");
        std::fs::write(&file, b"not a directory").unwrap();
        let mut failures = ScanFailures::sources("ReadDirTest");
        assert!(read_dir_optional_entries_or_record_failure(&mut failures, &file).is_empty());
        let err = failures.finish().unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::NotADirectory)
        );
    }
}

#[cfg(all(test, feature = "_sqlite-sync"))]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use tempfile::TempDir;

    #[test]
    fn streaming_failures_pass_when_empty_and_fail_naming_every_store() {
        assert!(ScanFailures::new("Crush").finish().is_ok());

        let mut failures = ScanFailures::new("Crush");
        failures.record(Path::new("broken"), anyhow!("node 7 vanished"));
        failures.record(Path::new("gone"), anyhow!("permission denied"));
        let err = failures.finish().unwrap_err();
        let rendered = format!("{err:#}");
        assert_eq!(
            rendered,
            "Crush scan incomplete: 2 database(s) failed: broken; gone: node 7 vanished"
        );
    }

    #[test]
    fn healthy_databases_pass_and_any_failure_fails_the_scan() {
        let ok = collect_databases_checked("OpenCode", ["a", "b"], |_| Ok(Vec::new()));
        assert!(ok.unwrap().is_empty());

        let mut visited = Vec::new();
        let err = collect_databases_checked("Cursor", ["a", "broken", "c"], |path| {
            visited.push(path.display().to_string());
            if path == Path::new("broken") {
                Err(anyhow!("node 7 vanished"))
            } else {
                Ok(Vec::new())
            }
        })
        .unwrap_err();
        assert_eq!(
            visited,
            ["a", "broken", "c"],
            "all databases are still read"
        );
        assert_eq!(
            err.to_string(),
            "Cursor scan incomplete: 1 database(s) failed: broken: node 7 vanished"
        );
    }

    /// cass follow-up to F9 (2026-11-07): a store that is a *valid but empty*
    /// database — a 0-byte main file with no `-wal` content (SQLite's own
    /// semantics: an empty database; a fresh install commonly creates the
    /// store file before its first write) or a schema with no tables at all —
    /// is "nothing to read", so the connector is never even invoked for it.
    /// Schema drift (some tables, none of the connector's) and a non-database
    /// file still surface as scan errors naming each store.
    #[test]
    fn provably_empty_stores_are_skipped_without_calling_the_connector() {
        let dir = TempDir::new().unwrap();

        // A fresh install before its first write: the store file exists but
        // holds nothing.
        let zero_byte = dir.path().join("zero.db");
        std::fs::write(&zero_byte, []).unwrap();

        // A real database file whose schema holds no tables at all.
        let no_tables = dir.path().join("no_tables.db");
        {
            let conn = crate::connectors::sqlite_sync::Connection::open(
                no_tables.to_string_lossy().as_ref(),
            )
            .unwrap();
            conn.execute("CREATE TABLE schema_marker (x INTEGER);")
                .unwrap();
            conn.execute("DROP TABLE schema_marker;").unwrap();
            drop(conn);
            assert!(
                std::fs::metadata(&no_tables).unwrap().len() > 0,
                "the fixture must be a real database file, not 0 bytes"
            );
        }

        // Schema drift: some tables, none of this connector's.
        let drift = dir.path().join("drift.db");
        {
            let conn =
                crate::connectors::sqlite_sync::Connection::open(drift.to_string_lossy().as_ref())
                    .unwrap();
            conn.execute("CREATE TABLE unrelated_table (x INTEGER);")
                .unwrap();
            drop(conn);
        }

        // Not a database at all.
        let garbage = dir.path().join("garbage.db");
        std::fs::write(&garbage, b"this is not a sqlite database").unwrap();

        let mut visited = Vec::new();
        let error = collect_databases_checked(
            "OpenCode",
            [&zero_byte, &no_tables, &drift, &garbage],
            |path| {
                visited.push(path.display().to_string());
                Err(anyhow!("connector read failed"))
            },
        )
        .unwrap_err();
        assert_eq!(
            visited,
            [drift.display().to_string(), garbage.display().to_string(),],
            "only the non-empty stores reach the connector"
        );
        let chain = format!("{error:#}");
        assert!(
            chain.contains("drift.db"),
            "schema drift must surface as a scan error: {chain}"
        );
        assert!(
            chain.contains("garbage.db"),
            "a non-database file must surface as a scan error: {chain}"
        );

        // With only the provably empty stores the scan is `Ok` with nothing
        // read: the connector is never invoked.
        let empty = collect_databases_checked("OpenCode", [&zero_byte, &no_tables], |path| {
            panic!("the connector must not be called for {}", path.display())
        })
        .unwrap();
        assert!(empty.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_during_walk_is_recorded_as_scan_failure() {
        use std::os::unix::fs::symlink;
        use walkdir::WalkDir;

        let dir = TempDir::new().unwrap();
        let healthy = dir.path().join("healthy.jsonl");
        std::fs::write(&healthy, b"{}\n").unwrap();

        let broken_dir = dir.path().join("broken_subtree");
        symlink(dir.path().join("does_not_exist"), &broken_dir).unwrap();

        // Both follow_links(false) and follow_links(true) must record the
        // broken subtree rather than silently swallowing it.
        for follow in [false, true] {
            let mut failures = ScanFailures::new("TestConnector");
            let mut visited = Vec::new();
            for item in WalkDir::new(dir.path()).follow_links(follow) {
                if let Some(entry) =
                    walk_dir_entry_or_record_failure(&mut failures, item, dir.path())
                    && entry.file_type().is_file()
                {
                    visited.push(entry.path().to_path_buf());
                }
            }
            assert_eq!(visited, vec![healthy.clone()]);
            let err = failures.finish().unwrap_err();
            let rendered = format!("{err:#}");
            assert!(
                rendered.contains("broken_subtree"),
                "follow={follow}: expected broken_subtree in failure: {rendered}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_directory_and_symlink_target_are_recorded_as_scan_failures() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        use walkdir::WalkDir;

        struct RestorePermissions<'a>(&'a std::path::Path);
        impl Drop for RestorePermissions<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let dir = TempDir::new().unwrap();
        let healthy = dir.path().join("ok.jsonl");
        std::fs::write(&healthy, b"{}\n").unwrap();

        let locked = dir.path().join("locked_dir");
        std::fs::create_dir(&locked).unwrap();
        let inner_target = locked.join("secret");
        std::fs::create_dir(&inner_target).unwrap();
        let link_into_locked = dir.path().join("link_into_locked");
        symlink(&inner_target, &link_into_locked).unwrap();

        // Also include a healthy symlink that must not trigger a failure.
        let healthy_dir = dir.path().join("real_dir");
        std::fs::create_dir(&healthy_dir).unwrap();
        let healthy_link = dir.path().join("healthy_link");
        symlink(&healthy_dir, &healthy_link).unwrap();

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _restore = RestorePermissions(&locked);

        // Only run permission assertions if the current user cannot bypass 0o000.
        if std::fs::read_dir(&locked).is_err() {
            let mut failures = ScanFailures::new("TestConnector");
            let mut visited = Vec::new();
            for item in WalkDir::new(dir.path()) {
                if let Some(entry) = failures.walk_dir_entry_or_record_failure(item, dir.path())
                    && entry.file_type().is_file()
                {
                    visited.push(entry.path().to_path_buf());
                }
            }
            assert_eq!(visited, vec![healthy]);
            let err = failures.finish().unwrap_err();
            let rendered = format!("{err:#}");
            assert!(
                rendered.contains("locked_dir"),
                "expected locked_dir in failure: {rendered}"
            );
            assert!(
                rendered.contains("link_into_locked"),
                "expected link_into_locked in failure: {rendered}"
            );
            assert!(
                !rendered.contains("healthy_link"),
                "healthy_link must not be reported as failed: {rendered}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn check_candidate_file_distinguishes_absent_from_dangling_symlink() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("absent.db");
        let regular = dir.path().join("present.db");
        std::fs::write(&regular, b"x").unwrap();
        let dangling = dir.path().join("dangling.db");
        symlink(dir.path().join("missing_target.db"), &dangling).unwrap();

        let mut failures = ScanFailures::new("OpenCode");
        assert!(!failures.check_candidate_file_or_record_failure(&missing));
        assert!(failures.check_candidate_file_or_record_failure(&regular));
        assert!(
            ScanFailures::new("OpenCode").finish().is_ok(),
            "sanity check"
        );
        // Before probing dangling, failures must still be empty.
        assert!(!failures.check_candidate_file_or_record_failure(&dangling));
        let err = failures.finish().unwrap_err();
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("dangling.db"),
            "dangling symlink candidate must be recorded: {rendered}"
        );
    }

    #[test]
    fn untyped_first_error_is_superseded_by_later_io_error() {
        let mut failures = ScanFailures::sources("TestConnector");
        failures.record(Path::new("parse-bad.jsonl"), anyhow!("malformed record"));
        failures.record(
            Path::new("unreadable.jsonl"),
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        failures.record(
            Path::new("missing.jsonl"),
            std::io::Error::new(std::io::ErrorKind::NotFound, "gone"),
        );
        let err = failures.finish().unwrap_err();
        let rendered = format!("{err:#}");
        assert!(rendered.contains("parse-bad.jsonl"), "{rendered}");
        assert!(rendered.contains("unreadable.jsonl"), "{rendered}");
        assert!(rendered.contains("missing.jsonl"), "{rendered}");
        let io_err = err
            .downcast_ref::<std::io::Error>()
            .expect("later io::Error must supersede untyped first_error");
        assert_eq!(io_err.kind(), std::io::ErrorKind::PermissionDenied);
    }
}
