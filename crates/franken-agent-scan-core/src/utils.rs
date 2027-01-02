//! Shared utility functions used by all connectors.

mod capped;

use anyhow::Context;
use franken_agent_types as types;
use std::path::{Path, PathBuf};

/// Read an environment variable, trimming whitespace and treating empty strings as unset.
pub fn env_var_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

/// Read an environment variable as a filesystem path, ignoring empty strings.
pub fn env_path_nonempty(key: &str) -> Option<PathBuf> {
    env_var_nonempty(key).map(PathBuf::from)
}

/// Read `CASS_EXCLUDE_PATHS` as a comma/newline-delimited list of exact files
/// or directory prefixes to skip during connector scans.
///
/// This is intentionally implemented in the connector crate rather than in CASS
/// so source discovery and parsing stay aligned: a path excluded here is neither
/// pre-mirrored nor parsed.
///
/// Each entry is kept as written and also as an absolute
/// path (a relative entry joins the working directory) and as the canonical
/// form of its nearest existing ancestor. A symlink alias, a `..` spelling, a
/// relative spelling or (on Windows) a differently-cased spelling of the same
/// directory therefore still excludes it. These are the semantics CASS applies
/// to raw-mirror capture (`connectors::codex::path_policy::ScanExclusions`), so
/// parsing and capture agree on what an exclusion covers.
///
/// Invalid policy input is an error, never an empty policy. Relative entries
/// require a usable working directory; absolute entries do not. Entries are
/// literal filesystem paths (no shell or tilde expansion).
pub fn excluded_scan_paths_from_env() -> anyhow::Result<Vec<PathBuf>> {
    let value = match std::env::var("CASS_EXCLUDE_PATHS") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return Ok(Vec::new()),
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("CASS_EXCLUDE_PATHS must contain valid Unicode");
        }
    };
    excluded_scan_paths_from(&value, std::env::current_dir().ok().as_deref())
}

fn excluded_scan_paths_from(value: &str, cwd: Option<&Path>) -> anyhow::Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    for written in value
        .split([',', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(PathBuf::from)
    {
        let absolute = absolute_path(&written, cwd).with_context(|| {
            format!(
                "cannot resolve CASS_EXCLUDE_PATHS entry '{}' without an absolute working directory",
                written.display()
            )
        })?;
        let resolved = resolve_existing_ancestor(&absolute, ExistingPathKind::Filesystem)
            .with_context(|| {
                format!(
                    "cannot resolve CASS_EXCLUDE_PATHS entry '{}'",
                    written.display()
                )
            })?;
        push(resolved);
        push(absolute);
        push(written);
    }
    Ok(out)
}

fn absolute_path(path: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd?.join(path)
    };
    // On Windows a drive-relative path such as `C:foo` stays relative after
    // the join; do not guess another drive's working directory.
    absolute.is_absolute().then_some(absolute)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExistingPathKind {
    Filesystem,
    VirtualSource,
}

/// Canonicalize the nearest existing ancestor of `path` and re-append the
/// missing remainder, folding `.` and `..` only after the existing part is
/// resolved (a symlink followed by `..` names the target's parent).
///
/// Source identities may append a session ID to a regular database file. That
/// virtual suffix is opaque, while policy entries must remain filesystem paths.
fn resolve_existing_ancestor(path: &Path, kind: ExistingPathKind) -> std::io::Result<PathBuf> {
    use std::path::Component;
    // Prevent Darwin/BSD realpath bypass on virtual file/.. paths (CAND-FAD-01 / a3e6ac0a60):
    // for virtual source identities, if a proper ancestor is a regular file, resolve that
    // backing file directly and preserve the opaque suffix without letting `..` pop the file.
    if kind == ExistingPathKind::VirtualSource {
        for ancestor in path.ancestors().skip(1) {
            if std::fs::metadata(ancestor).is_ok_and(|meta| meta.is_file()) {
                let resolved_ancestor = std::fs::canonicalize(ancestor)?;
                let remainder = path.strip_prefix(ancestor).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "exclusion path is not under its own ancestor",
                    )
                })?;
                return Ok(resolved_ancestor.join(remainder));
            }
        }
    }
    for ancestor in path.ancestors() {
        match std::fs::canonicalize(ancestor) {
            Ok(resolved_ancestor) => {
                let remainder = path.strip_prefix(ancestor).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "exclusion path is not under its own ancestor",
                    )
                })?;
                if kind == ExistingPathKind::VirtualSource
                    && !remainder.as_os_str().is_empty()
                    && std::fs::metadata(&resolved_ancestor)?.is_file()
                {
                    return Ok(resolved_ancestor.join(remainder));
                }
                let mut resolved = PathBuf::new();
                for component in resolved_ancestor.join(remainder).components() {
                    match component {
                        Component::CurDir => {}
                        Component::ParentDir => {
                            resolved.pop();
                        }
                        other => resolved.push(other.as_os_str()),
                    }
                }
                return Ok(resolved);
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || (kind == ExistingPathKind::VirtualSource
                        && error.kind() == std::io::ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "exclusion path has no existing ancestor",
    ))
}

/// Return true when `path` should be skipped because it equals or is under one
/// of the configured exclusions (see [`excluded_scan_paths_from_env`]).
///
/// The path as given is compared first, without touching the filesystem.
/// Otherwise the path is resolved the same way the entries were and compared
/// again. With exclusions configured, a source whose location cannot be
/// resolved is treated as excluded: failing to establish where it lives is no
/// evidence that it is outside every excluded directory.
#[must_use]
pub fn path_is_excluded(path: &Path, excluded_paths: &[PathBuf]) -> bool {
    if excluded_paths.is_empty() {
        return false;
    }
    if excluded_paths
        .iter()
        .any(|excluded| path.starts_with(excluded))
    {
        return true;
    }
    let cwd = if path.is_absolute() {
        None
    } else {
        std::env::current_dir().ok()
    };
    let Some(absolute) = absolute_path(path, cwd.as_deref()) else {
        return true;
    };
    resolve_existing_ancestor(&absolute, ExistingPathKind::VirtualSource).map_or(true, |resolved| {
        excluded_paths
            .iter()
            .any(|excluded| resolved.starts_with(excluded))
    })
}

/// Maximum session-store file size connectors will read into memory
/// (100 MiB), matching the chatgpt connector's policy.
pub const MAX_SCAN_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// Read a session-store file to a string under the project's size cap.
///
/// Metadata on the opened file rejects known oversized sources cheaply. The
/// read itself consumes at most [`MAX_SCAN_FILE_BYTES`] plus one probe byte,
/// including when metadata fails or the source grows during the read. Returns
/// `Ok(None)` when the file exceeds the cap; callers decide how to log it.
pub fn read_capped(path: &Path) -> std::io::Result<Option<String>> {
    capped::read_capped(path)
}

/// Apply the same opened-file byte limit before decrypting a binary store.
pub fn read_capped_bytes(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    capped::read_capped_bytes(path)
}

/// Wrap a streaming reader in the shared scan byte budget.
pub const fn capped_scan_reader<R: std::io::Read>(reader: R) -> capped::CappedReader<R> {
    capped::CappedReader::new(reader, MAX_SCAN_FILE_BYTES)
}

/// Verify that an already-opened [`std::fs::File`] descriptor refers to a
/// regular file, rejecting directories, FIFOs, sockets, and device nodes.
pub fn ensure_regular_file_fd(file: &std::fs::File) -> std::io::Result<()> {
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(())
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

/// Open `path` for reading without following a symlink at the final path
/// component, and verify the opened descriptor is a regular file.
///
/// Rejects symlinks (via `O_NOFOLLOW` on supported Unix targets, closing the
/// open-time TOCTOU window) as well as directories, FIFOs, sockets, and device
/// nodes. Pre-checking `symlink_metadata` avoids blocking on a FIFO or
/// triggering device-open side effects before the kernel opens the path.
pub fn open_regular_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let link_meta = std::fs::symlink_metadata(path)?;
    let link_type = link_meta.file_type();
    #[cfg(unix)]
    let has_o_nofollow = unix_o_nofollow().is_some();
    #[cfg(not(unix))]
    let has_o_nofollow = false;

    if link_type.is_symlink() {
        if !has_o_nofollow {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing symlink",
            ));
        }
    } else if !link_type.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }

    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;

        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        if let Some(o_nofollow) = unix_o_nofollow() {
            opts.custom_flags(o_nofollow);
        }
        opts.open(path)?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path)?;

    ensure_regular_file_fd(&file)?;
    #[cfg(unix)]
    if !has_o_nofollow {
        use std::os::unix::fs::MetadataExt;
        let fd_meta = file.metadata()?;
        if fd_meta.dev() != link_meta.dev() || fd_meta.ino() != link_meta.ino() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path changed during open",
            ));
        }
    }
    Ok(file)
}

/// True when a user message is harness-injected context rather than a
/// human-authored prompt (`# AGENTS.md instructions …`,
/// `<environment_context>`, `<session_context>`, `<user_instructions>`,
/// `<recommended_plugins>`, `<INSTRUCTIONS>`, `<skill>`, `<turn_aborted>`,
/// `<subagent_notification>`, `<goal_context>`, `<codex_internal_context`).
///
/// Used for TITLE selection only: the records stay in the timeline, but
/// letting them seed a conversation title yields boilerplate for a large
/// share of real sessions (3/12 recently-modified codex sessions sampled).
#[must_use]
pub fn is_injected_context_message(content: &str) -> bool {
    const PREFIXES: [&str; 11] = [
        "# AGENTS.md instructions",
        "<environment_context>",
        "<session_context>",
        "<user_instructions>",
        "<recommended_plugins>",
        "<INSTRUCTIONS>",
        "<skill>",
        "<turn_aborted>",
        "<subagent_notification>",
        "<goal_context>",
        "<codex_internal_context",
    ];
    let trimmed = content.trim_start();
    PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
}

/// Build a deduplication key for hot scan loops without paying the full
/// `canonicalize()` syscall cost on every ordinary file.
///
/// Most indexed session files are not symlinks. A full canonicalization on each
/// one walks every path component and triggers a storm of `readlink` probes that
/// dominate no-op incremental scans. We only resolve leaf symlinks here; callers
/// that need stronger root-level normalization should canonicalize the much
/// smaller root set separately.
#[must_use]
pub fn dedupe_path_key(path: &std::path::Path) -> PathBuf {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

/// Canonical filesystem identity used when aliases must not duplicate a
/// scan. Unix device+inode covers hard links and symlinked ancestors; other
/// platforms (or an unreadable path) fall back to canonical path identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileIdentityKey {
    #[cfg(unix)]
    Unix {
        dev: u64,
        ino: u64,
    },
    Path(PathBuf),
}

#[must_use]
pub fn file_identity_key(path: &std::path::Path) -> FileIdentityKey {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = std::fs::metadata(path) {
            return FileIdentityKey::Unix {
                dev: metadata.dev(),
                ino: metadata.ino(),
            };
        }
    }
    FileIdentityKey::Path(std::fs::canonicalize(path).unwrap_or_else(|_| dedupe_path_key(path)))
}

/// Minimal percent-decoding for URI path components (RFC 3986).
///
/// Decodes `%XX` byte escapes and leaves every other byte untouched;
/// malformed escapes (`%` not followed by two hex digits) pass through
/// verbatim. Invalid UTF-8 in decoded output is replaced per
/// [`String::from_utf8_lossy`], which is acceptable for workspace-path
/// best-effort inference.
#[must_use]
pub fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos] == b'%'
            && pos + 2 < bytes.len()
            && bytes[pos + 1].is_ascii_hexdigit()
            && bytes[pos + 2].is_ascii_hexdigit()
        {
            let hi = (bytes[pos + 1] as char).to_digit(16).unwrap_or(0);
            let lo = (bytes[pos + 2] as char).to_digit(16).unwrap_or(0);
            // Both digits passed `is_ascii_hexdigit`, so the value is at
            // most 0xFF; the fallback is unreachable.
            out.push(u8::try_from(hi * 16 + lo).unwrap_or_default());
            pos += 3;
        } else {
            out.push(bytes[pos]);
            pos += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Check if a file was modified since the given timestamp.
/// Returns true if the file should be processed (modified since timestamp or no timestamp given).
#[must_use]
pub fn file_modified_since(path: &std::path::Path, since_ts: Option<i64>) -> bool {
    since_ts.is_none_or(|ts| {
        let threshold = ts.saturating_sub(1_000);
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map_or(true, |mt| {
                mt.duration_since(std::time::UNIX_EPOCH).map_or(true, |d| {
                    i64::try_from(d.as_millis()).unwrap_or(i64::MAX) >= threshold
                })
            })
    })
}

/// Parse a timestamp from either i64 milliseconds or ISO-8601 string.
/// Returns milliseconds since Unix epoch, or None if unparseable.
#[must_use]
/// Normalize an integer Unix timestamp (seconds, ms, µs, or ns) to milliseconds.
/// Handles negative (pre-1970) timestamps symmetrically via `unsigned_abs()`.
fn normalize_epoch_i64(ts: i64) -> i64 {
    if ts < 0 {
        ts
    } else if ts < 100_000_000_000 {
        ts.saturating_mul(1000)
    } else if ts <= 100_000_000_000_000 {
        ts
    } else if ts <= 100_000_000_000_000_000 {
        // Microsecond epoch: 1e14..=1e17 µs
        ts / 1000
    } else {
        // Nanosecond epoch: >1e17 ns
        ts / 1_000_000
    }
}

/// Normalize a finite floating-point Unix timestamp (seconds, ms, µs, or ns) to milliseconds.
/// Uses strict `< 2^63` post-scaling bounds to avoid `i64::MAX as f64` rounding up to `2^63`.
fn normalize_epoch_f64(f: f64) -> Option<i64> {
    const I64_UPPER_EXCL: f64 = 9_223_372_036_854_775_808.0; // 2^63
    if !f.is_finite() {
        return None;
    }
    let scaled = if f < 0.0 {
        f
    } else if f < 100_000_000_000.0 {
        f * 1000.0
    } else if f <= 100_000_000_000_000.0 {
        f
    } else if f <= 100_000_000_000_000_000.0 {
        f / 1000.0
    } else {
        f / 1_000_000.0
    };
    let rounded = scaled.round();
    if !rounded.is_finite() || rounded < -I64_UPPER_EXCL || rounded >= I64_UPPER_EXCL {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(rounded as i64)
}

pub fn parse_timestamp(val: &serde_json::Value) -> Option<i64> {
    if let Some(ts) = val.as_i64() {
        return Some(normalize_epoch_i64(ts));
    }
    if val.is_number() {
        if let Some(f) = val.as_f64() {
            return normalize_epoch_f64(f);
        }
    }
    if let Some(s) = val.as_str() {
        if let Ok(num) = s.parse::<i64>() {
            return Some(normalize_epoch_i64(num));
        }
        if let Ok(num) = s.parse::<f64>() {
            return normalize_epoch_f64(num);
        }
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
            return Some(dt.timestamp_millis());
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.fZ") {
            return Some(dt.and_utc().timestamp_millis());
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%SZ") {
            return Some(dt.and_utc().timestamp_millis());
        }
    }
    None
}

#[cfg(test)]
mod exclusion_tests {
    use super::{excluded_scan_paths_from, path_is_excluded};
    use std::path::Path;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        for file in [
            "projects/secret/a.jsonl",
            "projects/open/b.jsonl",
            "sessions/c.jsonl",
        ] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}").unwrap();
        }
        dir
    }

    fn excludes(value: &str, cwd: &Path, source: &Path) -> bool {
        path_is_excluded(source, &excluded_scan_paths_from(value, Some(cwd)).unwrap())
    }

    #[test]
    fn no_exclusions_match_nothing() {
        assert!(
            excluded_scan_paths_from(" ,\n , ", None)
                .unwrap()
                .is_empty()
        );
        assert!(!path_is_excluded(Path::new("/nonexistent/a.jsonl"), &[]));
    }

    #[test]
    fn relative_policy_requires_an_absolute_working_directory() {
        for cwd in [None, Some(Path::new("relative-cwd"))] {
            let error = excluded_scan_paths_from("private", cwd).unwrap_err();
            assert!(error.to_string().contains("CASS_EXCLUDE_PATHS"));
            assert!(error.to_string().contains("working directory"));
        }
        let dir = tree();
        let mixed = format!("{},private", dir.path().display());
        assert!(excluded_scan_paths_from(&mixed, None).is_err());
    }

    #[test]
    fn absolute_policy_remains_effective_without_a_working_directory() {
        let dir = tree();
        let private = dir.path().join("projects/secret");
        let excluded = excluded_scan_paths_from(private.to_str().unwrap(), None).unwrap();
        assert!(path_is_excluded(&private.join("a.jsonl"), &excluded));
        assert!(!path_is_excluded(
            &dir.path().join("projects/open/b.jsonl"),
            &excluded
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unresolvable_policy_is_an_error_not_a_partial_policy() {
        let dir = tree();
        let alias = dir.path().join("loop");
        std::os::unix::fs::symlink(&alias, &alias).unwrap();
        let mixed = format!(
            "{},{}",
            dir.path().join("projects/secret").display(),
            alias.display()
        );
        assert!(excluded_scan_paths_from(&mixed, Some(dir.path())).is_err());
    }

    #[test]
    fn entries_match_whole_components_not_string_prefixes() {
        let dir = tree();
        let root = dir.path();
        let source = root.join("sessions/c.jsonl");
        assert!(!excludes(
            &root.join("sess").display().to_string(),
            root,
            &source
        ));
        assert!(excludes(
            &root.join("sessions").display().to_string(),
            root,
            &source
        ));
        assert!(excludes(&source.display().to_string(), root, &source));
    }

    #[test]
    fn a_missing_entry_still_matches_as_written() {
        let dir = tree();
        let gone = dir.path().join("gone/dir");
        assert!(excludes(
            &gone.display().to_string(),
            dir.path(),
            &gone.join("x.jsonl")
        ));
        assert!(!excludes(
            &gone.display().to_string(),
            dir.path(),
            &dir.path().join("projects/open/b.jsonl")
        ));
    }

    #[test]
    fn virtual_database_sources_only_match_related_exclusions() {
        let dir = tree();
        let root = dir.path();
        let databases = [
            "opencode/opencode.db",
            "devin/cli/sessions.db",
            "goose/sessions.db",
            "hermes/state.db",
        ];
        for database in databases {
            let db = root.join(database);
            std::fs::create_dir_all(db.parent().unwrap()).unwrap();
            std::fs::write(&db, "database fixture").unwrap();
            let source = db.join("ses_example");
            for unrelated in [root.join("projects/secret"), root.join("missing-private")] {
                assert!(
                    !excludes(unrelated.to_str().unwrap(), root, &source),
                    "unrelated {unrelated:?} must not exclude virtual source {source:?}"
                );
            }
            for related in [&db, db.parent().unwrap()] {
                assert!(excludes(related.to_str().unwrap(), root, &source));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_policy_entries_cannot_have_children_under_regular_files() {
        let dir = tree();
        let invalid = dir.path().join("projects/secret/a.jsonl/child");
        let policy = format!(
            "{},{}",
            dir.path().join("sessions").display(),
            invalid.display()
        );
        assert!(excluded_scan_paths_from(&policy, Some(dir.path())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn virtual_database_sources_resolve_file_and_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tree();
        let root = dir.path();
        let db = root.join("projects/secret/opencode.db");
        std::fs::write(&db, "database fixture").unwrap();
        let file_alias = root.join("database-alias");
        let directory_alias = root.join("directory-alias");
        symlink(&db, &file_alias).unwrap();
        symlink(db.parent().unwrap(), &directory_alias).unwrap();
        for source in [
            file_alias.join("ses_example"),
            directory_alias.join("opencode.db/ses_example"),
            file_alias.join(".."),
        ] {
            for excluded in [&db, db.parent().unwrap(), &file_alias, &directory_alias] {
                assert!(
                    excludes(excluded.to_str().unwrap(), root, &source),
                    "{excluded:?} must exclude virtual source {source:?}"
                );
            }
            assert!(!excludes("projects/open", root, &source));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unresolved_virtual_sources_still_fail_closed() {
        let dir = tree();
        let alias = dir.path().join("loop");
        std::os::unix::fs::symlink(&alias, &alias).unwrap();
        assert!(excludes(
            "projects/open",
            dir.path(),
            &alias.join("ses_example")
        ));
    }

    #[test]
    fn dotdot_and_relative_spellings_exclude_the_same_directory() {
        let dir = tree();
        let root = dir.path();
        let secret = root.join("projects/secret/a.jsonl");
        let open = root.join("projects/open/b.jsonl");
        let dotdot = root
            .join("projects/../projects/secret")
            .display()
            .to_string();
        for value in [
            dotdot.as_str(),
            "projects/secret",
            "./projects/open/../secret",
        ] {
            assert!(
                excludes(value, root, &secret),
                "{value} must exclude {secret:?}"
            );
            assert!(
                !excludes(value, root, &open),
                "{value} must not exclude {open:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_alias_on_either_side_excludes_the_target() {
        let dir = tree();
        let root = dir.path();
        std::os::unix::fs::symlink(root.join("projects/secret"), root.join("alias")).unwrap();
        let secret = root.join("projects/secret/a.jsonl");
        let open = root.join("projects/open/b.jsonl");
        let alias = root.join("alias").display().to_string();
        assert!(excludes(&alias, root, &secret));
        assert!(!excludes(&alias, root, &open));
        // A source reached through the alias is under the real directory.
        let real = root.join("projects/secret").display().to_string();
        assert!(excludes(&real, root, &root.join("alias/a.jsonl")));
    }
}

#[cfg(test)]
mod dedupe_tests {
    use super::dedupe_path_key;

    #[test]
    fn dedupe_path_key_keeps_regular_file_paths_stable() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("session.jsonl");
        std::fs::write(&file, "hello").unwrap();

        assert_eq!(dedupe_path_key(&file), file);
    }

    #[cfg(unix)]
    #[test]
    fn dedupe_path_key_canonicalizes_symlink_leaf() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("target.jsonl");
        let link = dir.path().join("link.jsonl");
        std::fs::write(&target, "hello").unwrap();
        symlink(&target, &link).unwrap();

        assert_eq!(
            dedupe_path_key(&link),
            std::fs::canonicalize(&target).unwrap()
        );
    }
}

/// Flatten content that may be a string or array of content blocks.
/// Extracts text from text blocks and tool names from `tool_use` blocks.
#[must_use]
pub fn flatten_content(val: &serde_json::Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_string();
    }

    if let Some(arr) = val.as_array() {
        let mut result = String::new();
        for item in arr {
            if let Some(text) = extract_content_part(item) {
                if text.is_empty() {
                    continue;
                }
                if !result.is_empty() {
                    result.push('\n');
                }
                result.push_str(&text);
            }
        }
        return result;
    }

    String::new()
}

/// Extract text content from a single content block item.
fn extract_content_part(item: &serde_json::Value) -> Option<String> {
    if let Some(text) = item.as_str() {
        return Some(text.to_string());
    }

    let item_type = item.get("type").and_then(|v| v.as_str());

    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
        // `output_text` is the modern Codex/Responses-API assistant text block;
        // `input_text` is the user/developer counterpart. Both, like a plain
        // `text` block, carry rendered text we want to surface.
        if item_type.is_none()
            || item_type == Some("text")
            || item_type == Some("input_text")
            || item_type == Some("output_text")
        {
            return Some(text.to_string());
        }
    }

    if item_type == Some("tool_use") {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let desc = item
            .get("input")
            .and_then(|i| i.get("description"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                item.get("input")
                    .and_then(|i| i.get("file_path"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        if desc.is_empty() {
            return Some(format!("[Tool: {name}]"));
        }
        return Some(format!("[Tool: {name} - {desc}]"));
    }

    None
}

/// Local fix (cass review 2026-11-02, F2): lets a connector add its own block
/// types while reusing the shared per-block projection unchanged.
pub fn projection_content_part(item: &serde_json::Value) -> Option<String> {
    extract_content_part(item)
}

/// Extract structured invocations from a Claude API-style content block array.
///
/// Emits every `tool_use` block as `kind: "tool"`. Connector-specific
/// unwrapping (e.g. Amp's skill wrapper) should be applied separately via
/// [`unwrap_skill_invocations`].
///
/// Works for any connector that stores content as an array of typed blocks:
/// amp, `claude_code`, codex, cline, factory.
#[must_use]
pub fn extract_invocations_from_content_blocks(
    val: &serde_json::Value,
) -> Vec<types::NormalizedInvocation> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };

    let mut invocations = Vec::new();
    for item in arr {
        let item_type = item.get("type").and_then(|v| v.as_str());
        if item_type != Some("tool_use") {
            continue;
        }

        let Some(raw_name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let call_id = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string);
        let input = item.get("input");

        invocations.push(types::NormalizedInvocation {
            kind: "tool".to_string(),
            name: raw_name.to_string(),
            raw_name: None,
            call_id,
            arguments: input.cloned(),
        });
    }

    invocations
}

/// Skill-wrapper tools across agents (Amp `skill`/`load_skill`, Claude Code `Skill`, etc.)
/// that should be unwrapped to their inner skill name.
const SKILL_WRAPPERS: &[(&str, &[&str])] = &[
    // (tool_name, candidate_input_keys_for_real_name)
    ("skill", &["name", "skill"]),
    ("Skill", &["skill", "name"]),
    ("load_skill", &["name", "skill"]),
    ("use_skill", &["name", "skill"]),
];

/// Unwrap skill-wrapper invocations in place.
///
/// Tools like `skill`, `Skill`, `load_skill`, and `use_skill` are wrappers whose real
/// skill name lives inside the `input` / `arguments` object (`name` or `skill`). This rewrites
/// matching invocations to `kind: "skill"` with the inner name, preserving `raw_name` for
/// traceability. Non-matching invocations are left unchanged.
pub fn unwrap_skill_invocations(invocations: &mut [types::NormalizedInvocation]) {
    for inv in invocations.iter_mut() {
        if let Some((_, keys)) = SKILL_WRAPPERS.iter().find(|(name, _)| *name == inv.name)
            && let Some(inner_name) = inv.arguments.as_ref().and_then(|args| {
                keys.iter()
                    .find_map(|key| args.get(*key).and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
        {
            let inner_name = inner_name.to_string();
            inv.raw_name = Some(inv.name.clone());
            inv.name = inner_name;
            inv.kind = "skill".to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // --- parse_timestamp tests ---

    #[test]
    fn parse_timestamp_i64_milliseconds() {
        let val = json!(1_700_000_000_000_i64);
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_000));
    }

    #[test]
    fn parse_timestamp_i64_seconds() {
        let val = json!(1_700_000_000_i64);
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_000));
    }

    #[test]
    fn is_injected_context_message_detects_known_wrappers() {
        assert!(is_injected_context_message(
            "# AGENTS.md instructions for /data/projects/demo\nDo the thing"
        ));
        assert!(is_injected_context_message(
            "<environment_context>macos</environment_context>"
        ));
        assert!(is_injected_context_message("<session_context>\n…"));
        assert!(is_injected_context_message("  <user_instructions>…"));
        assert!(is_injected_context_message(
            "<recommended_plugins>\nfoo\n</recommended_plugins>"
        ));
        assert!(is_injected_context_message(
            "\n  <INSTRUCTIONS>\nFollow rules\n</INSTRUCTIONS>"
        ));
        assert!(is_injected_context_message(
            "  <skill><name>demo</name></skill>"
        ));
        assert!(is_injected_context_message(
            "<turn_aborted>User interrupted</turn_aborted>"
        ));
        assert!(is_injected_context_message(
            "\t<subagent_notification>done</subagent_notification>"
        ));
        assert!(is_injected_context_message(
            "<goal_context>Keep working</goal_context>"
        ));
        assert!(is_injected_context_message(
            "<codex_internal_context source=\"goal\">Continue</codex_internal_context>"
        ));
        assert!(is_injected_context_message(
            "<codex_internal_context>Continue</codex_internal_context>"
        ));
    }

    #[test]
    fn is_injected_context_message_allows_real_prompts() {
        assert!(!is_injected_context_message("Fix the flaky test in it.rs"));
        assert!(!is_injected_context_message(""));
        assert!(!is_injected_context_message("   \n\t  "));
        // Wrapper text appearing mid-message is not an injection header.
        for snippet in [
            "<session_context>",
            "<recommended_plugins>",
            "<INSTRUCTIONS>",
            "<skill>",
            "<turn_aborted>",
            "<subagent_notification>",
            "<goal_context>",
            "<codex_internal_context source=\"goal\">",
        ] {
            let prompt = format!("please inspect the {snippet} block");
            assert!(
                !is_injected_context_message(&prompt),
                "mid-sentence {snippet} must not be flagged"
            );
        }
        // Case-exact matching per agentsview: lowercase/mismatched-case tags are user text.
        assert!(!is_injected_context_message(
            "<instructions>hello</instructions>"
        ));
        assert!(!is_injected_context_message("<Skill>hello</Skill>"));
        assert!(!is_injected_context_message("<RECOMMENDED_PLUGINS>"));
    }

    #[test]
    fn open_regular_no_follow_accepts_regular_file_and_rejects_non_regular() {
        use std::io::Read;

        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("session.jsonl");
        std::fs::write(&file_path, "{\"ok\":true}\n").unwrap();

        let mut file = open_regular_no_follow(&file_path).unwrap();
        let mut contents = String::new();
        file.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "{\"ok\":true}\n");

        let dir_err = open_regular_no_follow(dir.path()).unwrap_err();
        assert_eq!(dir_err.kind(), std::io::ErrorKind::InvalidInput);

        let missing_err = open_regular_no_follow(&dir.path().join("missing.jsonl")).unwrap_err();
        assert_eq!(missing_err.kind(), std::io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_no_follow_rejects_symlinks_but_allows_symlinked_ancestors() {
        use std::io::Read;
        use std::os::unix::fs::symlink;

        let dir = tempfile::TempDir::new().unwrap();
        let real_dir = dir.path().join("real");
        std::fs::create_dir(&real_dir).unwrap();
        let target = real_dir.join("session.jsonl");
        std::fs::write(&target, "payload").unwrap();

        let leaf_link = dir.path().join("leaf-link.jsonl");
        symlink(&target, &leaf_link).unwrap();
        assert!(open_regular_no_follow(&leaf_link).is_err());

        let dangling = dir.path().join("dangling.jsonl");
        symlink(dir.path().join("does-not-exist"), &dangling).unwrap();
        assert!(open_regular_no_follow(&dangling).is_err());

        let ancestor_link = dir.path().join("dir-link");
        symlink(&real_dir, &ancestor_link).unwrap();
        let mut via_ancestor =
            open_regular_no_follow(&ancestor_link.join("session.jsonl")).unwrap();
        let mut text = String::new();
        via_ancestor.read_to_string(&mut text).unwrap();
        assert_eq!(text, "payload");
    }

    #[test]
    fn ensure_regular_file_fd_accepts_file_and_rejects_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("regular.txt");
        std::fs::write(&file_path, "data").unwrap();
        let file = std::fs::File::open(&file_path).unwrap();
        ensure_regular_file_fd(&file).unwrap();

        if let Ok(dir_fd) = std::fs::File::open(dir.path()) {
            let err = ensure_regular_file_fd(&dir_fd).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn read_capped_enforces_size_cap() {
        let dir = tempfile::TempDir::new().unwrap();
        let small = dir.path().join("small.txt");
        std::fs::write(&small, "tiny").unwrap();
        assert_eq!(read_capped(&small).unwrap().as_deref(), Some("tiny"));

        // Sparse file: reports as over the cap without materializing 100MB.
        let big = dir.path().join("big.txt");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(MAX_SCAN_FILE_BYTES + 1).unwrap();
        drop(file);
        assert!(read_capped(&big).unwrap().is_none());
    }

    #[test]
    fn parse_timestamp_i64_microseconds() {
        // 1_700_000_000_000_000 µs == 1_700_000_000_000 ms.
        let val = json!(1_700_000_000_000_000_i64);
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_000));
    }

    #[test]
    fn parse_timestamp_float_microseconds() {
        let val = json!(1_700_000_000_500_000.0_f64);
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_500));
    }

    #[test]
    fn parse_timestamp_numeric_string_microseconds() {
        let val = json!("1700000000000000");
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_000));
    }

    #[test]
    fn parse_timestamp_numeric_string_seconds() {
        let val = json!("1700000000");
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_000));
    }

    #[test]
    fn parse_timestamp_numeric_string_millis() {
        let val = json!("1700000000000");
        assert_eq!(parse_timestamp(&val), Some(1_700_000_000_000));
    }

    #[test]
    fn parse_timestamp_iso8601_with_fractional() {
        let val = json!("2025-11-12T18:31:32.217Z");
        let ts = parse_timestamp(&val).unwrap();
        assert!(ts > 0);
        // Verify it round-trips correctly through chrono
        let expected = chrono::DateTime::parse_from_rfc3339("2025-11-12T18:31:32.217Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(ts, expected);
    }

    #[test]
    fn parse_timestamp_iso8601_without_fractional() {
        let val = json!("2025-11-12T18:31:32Z");
        let ts = parse_timestamp(&val).unwrap();
        assert!(ts > 0);
    }

    #[test]
    fn parse_timestamp_rfc3339_with_offset() {
        let val = json!("2025-11-12T18:31:32+00:00");
        assert!(parse_timestamp(&val).is_some());
    }

    #[test]
    fn parse_timestamp_null_returns_none() {
        let val = json!(null);
        assert_eq!(parse_timestamp(&val), None);
    }

    #[test]
    fn parse_timestamp_invalid_string_returns_none() {
        let val = json!("not-a-timestamp");
        assert_eq!(parse_timestamp(&val), None);
    }

    #[test]
    fn parse_timestamp_empty_string_returns_none() {
        let val = json!("");
        assert_eq!(parse_timestamp(&val), None);
    }

    #[test]
    fn parse_timestamp_object_returns_none() {
        let val = json!({"time": 123});
        assert_eq!(parse_timestamp(&val), None);
    }

    #[test]
    fn parse_timestamp_negative_i64() {
        let val = json!(-1000);
        assert_eq!(parse_timestamp(&val), Some(-1000));
    }

    #[test]
    fn parse_timestamp_zero() {
        let val = json!(0);
        assert_eq!(parse_timestamp(&val), Some(0));
    }

    // --- flatten_content tests ---

    #[test]
    fn flatten_content_plain_string() {
        let val = json!("Hello, world!");
        assert_eq!(flatten_content(&val), "Hello, world!");
    }

    #[test]
    fn flatten_content_text_block_array() {
        let val = json!([
            {"type": "text", "text": "Line 1"},
            {"type": "text", "text": "Line 2"}
        ]);
        assert_eq!(flatten_content(&val), "Line 1\nLine 2");
    }

    #[test]
    fn flatten_content_tool_use_block() {
        let val = json!([
            {"type": "tool_use", "name": "Read", "input": {"file_path": "/src/main.rs"}}
        ]);
        assert_eq!(flatten_content(&val), "[Tool: Read - /src/main.rs]");
    }

    #[test]
    fn flatten_content_mixed_blocks() {
        let val = json!([
            {"type": "text", "text": "Hello"},
            {"type": "tool_use", "name": "Write", "input": {"description": "writing file"}}
        ]);
        assert_eq!(flatten_content(&val), "Hello\n[Tool: Write - writing file]");
    }

    #[test]
    fn flatten_content_input_text_block() {
        let val = json!([{"type": "input_text", "text": "Codex input"}]);
        assert_eq!(flatten_content(&val), "Codex input");
    }

    #[test]
    fn flatten_content_output_text_block() {
        // Modern Codex assistant messages encode text as `output_text` blocks.
        let val = json!([{"type": "output_text", "text": "Codex assistant output"}]);
        assert_eq!(flatten_content(&val), "Codex assistant output");
    }

    #[test]
    fn flatten_content_null_returns_empty() {
        let val = json!(null);
        assert_eq!(flatten_content(&val), "");
    }

    #[test]
    fn flatten_content_empty_array() {
        let val = json!([]);
        assert_eq!(flatten_content(&val), "");
    }

    #[test]
    fn flatten_content_plain_string_array() {
        let val = json!(["Hello", "World"]);
        assert_eq!(flatten_content(&val), "Hello\nWorld");
    }

    #[test]
    fn flatten_content_empty_string() {
        let val = json!("");
        assert_eq!(flatten_content(&val), "");
    }

    #[test]
    fn flatten_content_number_returns_empty() {
        let val = json!(42);
        assert_eq!(flatten_content(&val), "");
    }

    #[test]
    fn flatten_content_whitespace_only() {
        let val = json!("   ");
        assert_eq!(flatten_content(&val), "   ");
    }

    // --- extract_invocations_from_content_blocks tests ---

    #[test]
    fn extract_invocations_plain_tool_use() {
        let val = json!([
            {"type": "text", "text": "Let me read that file."},
            {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"path": "/src/main.rs"}}
        ]);
        let invocations = extract_invocations_from_content_blocks(&val);
        assert_eq!(invocations.len(), 1);
        assert_eq!(invocations[0].kind, "tool");
        assert_eq!(invocations[0].name, "Read");
        assert!(invocations[0].raw_name.is_none());
        assert_eq!(invocations[0].call_id.as_deref(), Some("toolu_1"));
        assert_eq!(
            invocations[0].arguments.as_ref().unwrap()["path"],
            "/src/main.rs"
        );
    }

    #[test]
    fn extract_invocations_skill_not_unwrapped_by_shared_helper() {
        // The shared helper should NOT unwrap skill wrappers -- that's Amp-specific.
        let val = json!([
            {"type": "tool_use", "id": "toolu_2", "name": "skill", "input": {"name": "github-prs"}}
        ]);
        let invocations = extract_invocations_from_content_blocks(&val);
        assert_eq!(invocations.len(), 1);
        assert_eq!(invocations[0].kind, "tool");
        assert_eq!(invocations[0].name, "skill");
        assert!(invocations[0].raw_name.is_none());
    }

    #[test]
    fn extract_invocations_multiple_tools() {
        let val = json!([
            {"type": "tool_use", "name": "Read", "input": {"path": "a.rs"}},
            {"type": "text", "text": "Now editing..."},
            {"type": "tool_use", "name": "edit_file", "input": {"path": "a.rs", "old_str": "x", "new_str": "y"}},
            {"type": "tool_use", "name": "skill", "input": {"name": "git"}}
        ]);
        let invocations = extract_invocations_from_content_blocks(&val);
        assert_eq!(invocations.len(), 3);
        assert_eq!(invocations[0].name, "Read");
        assert_eq!(invocations[1].name, "edit_file");
        assert_eq!(invocations[2].name, "skill");
    }

    #[test]
    fn extract_invocations_no_tool_use_blocks() {
        let val = json!([
            {"type": "text", "text": "Just plain text."}
        ]);
        assert!(extract_invocations_from_content_blocks(&val).is_empty());
    }

    #[test]
    fn extract_invocations_string_content_returns_empty() {
        let val = json!("plain string");
        assert!(extract_invocations_from_content_blocks(&val).is_empty());
    }

    #[test]
    fn extract_invocations_null_returns_empty() {
        let val = json!(null);
        assert!(extract_invocations_from_content_blocks(&val).is_empty());
    }

    #[test]
    fn extract_invocations_tool_use_missing_name_skipped() {
        let val = json!([
            {"type": "tool_use", "input": {"path": "a.rs"}}
        ]);
        assert!(extract_invocations_from_content_blocks(&val).is_empty());
    }

    // --- unwrap_skill_invocations tests ---

    #[test]
    fn unwrap_skill_invocations_rewrites_skill_wrapper() {
        let mut invocations = vec![types::NormalizedInvocation {
            kind: "tool".to_string(),
            name: "skill".to_string(),
            raw_name: None,
            call_id: Some("toolu_1".to_string()),
            arguments: Some(json!({"name": "github-prs"})),
        }];
        unwrap_skill_invocations(&mut invocations);
        assert_eq!(invocations[0].kind, "skill");
        assert_eq!(invocations[0].name, "github-prs");
        assert_eq!(invocations[0].raw_name.as_deref(), Some("skill"));
    }

    #[test]
    fn unwrap_skill_invocations_rewrites_load_skill_wrapper() {
        let mut invocations = vec![types::NormalizedInvocation {
            kind: "tool".to_string(),
            name: "load_skill".to_string(),
            raw_name: None,
            call_id: None,
            arguments: Some(json!({"name": "git"})),
        }];
        unwrap_skill_invocations(&mut invocations);
        assert_eq!(invocations[0].kind, "skill");
        assert_eq!(invocations[0].name, "git");
        assert_eq!(invocations[0].raw_name.as_deref(), Some("load_skill"));
    }

    #[test]
    fn unwrap_skill_invocations_leaves_non_wrappers_unchanged() {
        let mut invocations = vec![types::NormalizedInvocation {
            kind: "tool".to_string(),
            name: "Read".to_string(),
            raw_name: None,
            call_id: None,
            arguments: Some(json!({"path": "/src/main.rs"})),
        }];
        unwrap_skill_invocations(&mut invocations);
        assert_eq!(invocations[0].kind, "tool");
        assert_eq!(invocations[0].name, "Read");
        assert!(invocations[0].raw_name.is_none());
    }

    #[test]
    fn unwrap_skill_invocations_no_inner_name_leaves_unchanged() {
        let mut invocations = vec![types::NormalizedInvocation {
            kind: "tool".to_string(),
            name: "skill".to_string(),
            raw_name: None,
            call_id: None,
            arguments: Some(json!({"arguments": "something"})),
        }];
        unwrap_skill_invocations(&mut invocations);
        // No "name" key in arguments -- should remain as tool "skill"
        assert_eq!(invocations[0].kind, "tool");
        assert_eq!(invocations[0].name, "skill");
        assert!(invocations[0].raw_name.is_none());
    }
}

#[cfg(test)]
mod n93_a10_005_tests {
    use super::*;

    #[test]
    fn n93_resolve_existing_ancestor_virtual_source_file_preserves_child() {
        // Kills line 138 EQ_TO_NE: kind == ExistingPathKind::VirtualSource.
        let dir = tempfile::tempdir().expect("tempdir");
        let db_file = dir.path().join("store.sqlite");
        std::fs::write(&db_file, b"sqlite").expect("write db file");
        let canonical_db = std::fs::canonicalize(&db_file).expect("canonicalize db");

        let virtual_child = db_file.join("session-1");
        let resolved = resolve_existing_ancestor(&virtual_child, ExistingPathKind::VirtualSource)
            .expect("virtual child under existing file must resolve");
        assert_eq!(resolved, canonical_db.join("session-1"));
    }

    #[test]
    fn n93_resolve_existing_ancestor_virtual_source_dir_still_normalizes_dotdot() {
        // Kills line 140 BOOL_AND_OR: `&& std::fs::metadata(&resolved_ancestor)?.is_file()`.
        // When resolved_ancestor is a directory (is_file() == false) and remainder is non-empty
        // ("sub/.."), mutating the trailing `&&` to `||` triggers the early return and leaves
        // `..` un-normalized.
        let dir = tempfile::tempdir().expect("tempdir");
        let canonical_dir = std::fs::canonicalize(dir.path()).expect("canonicalize dir");
        let unnormalized = dir.path().join("sub").join("..");

        let resolved = resolve_existing_ancestor(&unnormalized, ExistingPathKind::VirtualSource)
            .expect("directory with sub/.. must resolve");
        assert!(
            !resolved
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
            "expected '..' to be normalized away, got: {}",
            resolved.display()
        );
        assert_eq!(resolved, canonical_dir);
    }

    #[test]
    fn n93_percent_decode_utf8_rejects_truncated_escape_at_exact_tail() {
        // Kills line 426 REL_LT_LE: `pos + 2 < bytes.len()` -> `<=` (panics on bytes[pos + 2]).
        assert_eq!(percent_decode_utf8("%2"), "%2");
        assert_eq!(percent_decode_utf8("abc%2"), "abc%2");
        assert_eq!(percent_decode_utf8("%"), "%");
        assert_eq!(percent_decode_utf8("%41%20B"), "A B");
    }

    #[test]
    fn n93_normalize_epoch_f64_handles_zero_and_negative_without_scaling() {
        // Covers line 488 REL_LT_LE (note: at f == 0.0, f and f * 1000.0 are both 0.0,
        // so `f < 0.0` vs `f <= 0.0` is semantically equivalent).
        assert_eq!(normalize_epoch_f64(0.0), Some(0));
        assert_eq!(normalize_epoch_f64(-0.0), Some(0));
        assert_eq!(normalize_epoch_f64(-1.5), Some(-2));
        assert_eq!(normalize_epoch_f64(1.5), Some(1_500));
    }

    #[test]
    fn n93_normalize_epoch_f64_exact_seconds_to_millis_boundary() {
        // Kills line 490 REL_LT_LE: `f < 100_000_000_000.0` -> `<=`.
        assert_eq!(
            normalize_epoch_f64(100_000_000_000.0),
            Some(100_000_000_000)
        );
        assert_eq!(
            normalize_epoch_f64(99_999_999_999.0),
            Some(99_999_999_999_000)
        );
    }

    #[test]
    fn n93_normalize_epoch_f64_rejects_exact_i64_upper_exclusive_bound() {
        // Kills line 500 REL_GE_GT: `rounded >= I64_UPPER_EXCL` -> `>`.
        // For this IEEE-754 value, (exact_upper / 1_000_000.0).round() == 2^63.
        let exact_upper = 9_223_372_036_854_775_808.0_f64 * 1_000_000.0;
        assert_eq!(
            (exact_upper / 1_000_000.0).round(),
            9_223_372_036_854_775_808.0
        );
        assert_eq!(normalize_epoch_f64(exact_upper), None);
    }
}

#[cfg(test)]
mod n96_epoch_threshold {
    use super::parse_timestamp;
    use serde_json::json;

    #[test]
    fn floating_timestamp_keeps_exact_millisecond_cutoff() {
        assert_eq!(
            parse_timestamp(&json!(100_000_000_000_000.0)),
            Some(100_000_000_000_000),
            "N96-FAD-042 exact cutoff remains milliseconds"
        );
        assert_eq!(
            parse_timestamp(&json!(100_000_000_000_001.0)),
            Some(100_000_000_000)
        );
        assert_eq!(
            parse_timestamp(&json!("100000000000000.0")),
            Some(100_000_000_000_000)
        );
    }
}
