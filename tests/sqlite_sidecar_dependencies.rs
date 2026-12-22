//! Cross-provider SQLite companion dependency and exclusion regressions.
//!
//! These fixtures intentionally use invalid database bytes: the tested
//! boundary is before SQLite open/read. A companion exclusion must make the
//! whole store inadmissible, so the invalid bytes must never matter.

#![cfg(all(feature = "cursor", feature = "devin", feature = "opencode"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use franken_agent_detection::connectors::antigravity::AntigravityConnector;
use franken_agent_detection::connectors::cursor::CursorConnector;
use franken_agent_detection::connectors::devin::DevinConnector;
use franken_agent_detection::connectors::opencode::OpenCodeConnector;
use franken_agent_detection::connectors::scan::DiscoveredSourceRole;
use franken_agent_detection::{Connector, ScanContext, ScanRoot};
use tempfile::TempDir;

const CHILD_ROOT: &str = "FAD_SQLITE_SIDECAR_CHILD_ROOT";
const CHILD_PROVIDER: &str = "FAD_SQLITE_SIDECAR_CHILD_PROVIDER";

struct Case {
    connector: Box<dyn Connector>,
    ctx: ScanContext,
    db: PathBuf,
    wal: PathBuf,
    shm: PathBuf,
    journal: PathBuf,
    extra_sources: Vec<PathBuf>,
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut raw = db.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn write_store(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"not-read-when-sidecars-are-excluded").unwrap();
    for suffix in ["-wal", "-shm", "-journal"] {
        std::fs::write(sidecar(path, suffix), b"companion").unwrap();
    }
}

fn case(provider: &str, root: &Path) -> Case {
    let mut extra_sources = Vec::new();
    let (connector, scan_root, db): (Box<dyn Connector>, PathBuf, PathBuf) = match provider {
        "opencode" => (
            Box::new(OpenCodeConnector::new()),
            root.to_path_buf(),
            root.join("opencode.db"),
        ),
        "cursor" => (
            Box::new(CursorConnector::new()),
            root.to_path_buf(),
            root.join("globalStorage").join("state.vscdb"),
        ),
        "devin" => {
            let acp = root.join("acp-messages");
            (
                Box::new(DevinConnector::new()),
                acp.clone(),
                acp.join("11111111-1111-4111-8111-111111111111.db"),
            )
        }
        "antigravity" => {
            let uuid = "22222222-2222-4222-8222-222222222222";
            let logs = root
                .join("brain")
                .join(uuid)
                .join(".system_generated")
                .join("logs");
            std::fs::create_dir_all(&logs).unwrap();
            let transcript = logs.join("transcript.jsonl");
            std::fs::write(
                &transcript,
                concat!(
                    r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-12T00:00:00Z","content":"<USER_REQUEST>Hi</USER_REQUEST>"}"#,
                    "\\n",
                    r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-12T00:00:01Z","content":"done"}"#,
                    "
"
                ),
            )
            .unwrap();
            extra_sources.push(transcript);
            (
                Box::new(AntigravityConnector::new()),
                root.to_path_buf(),
                root.join("conversations").join(format!("{uuid}.db")),
            )
        }
        other => panic!("unknown sqlite provider {other}"),
    };
    write_store(&db);
    let ctx = ScanContext::with_roots(
        root.join("cass-state"),
        vec![ScanRoot::local(scan_root)],
        None,
    )
    .without_local_default_stores();
    Case {
        connector,
        ctx,
        wal: sidecar(&db, "-wal"),
        shm: sidecar(&db, "-shm"),
        journal: sidecar(&db, "-journal"),
        db,
        extra_sources,
    }
}

fn set_mtime(path: &Path, epoch_secs: u64) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(epoch_secs))
        .unwrap();
}

#[test]
fn discovery_includes_the_complete_sqlite_companion_lifecycle() {
    for provider in ["opencode", "cursor", "devin", "antigravity"] {
        let temp = TempDir::new().unwrap();
        let case = case(provider, temp.path());
        let discovered = case
            .connector
            .discover_source_files(&case.ctx)
            .unwrap_or_else(|error| panic!("{provider}: discovery failed: {error:#}"));
        let expected_len = if provider == "antigravity" { 5 } else { 4 };
        assert_eq!(
            discovered.len(),
            expected_len,
            "{provider}: primary plus db and three existing companions must be discovered: {discovered:?}"
        );
        for (path, required) in [
            (&case.db, provider != "antigravity"),
            (&case.wal, true),
            (&case.shm, false),
            (&case.journal, true),
        ] {
            let source = discovered
                .iter()
                .find(|source| source.source_path == *path)
                .unwrap_or_else(|| panic!("{provider}: missing {}", path.display()));
            assert_eq!(source.required_for_reconstruction, required, "{provider}");
            assert_eq!(
                source.role,
                if path == &case.db {
                    DiscoveredSourceRole::SqliteDatabase
                } else {
                    DiscoveredSourceRole::MetadataSidecar
                },
                "{provider}"
            );
        }
    }
}

#[test]
fn sqlite_sidecar_exclusion_child() {
    let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) else {
        return;
    };
    let provider = std::env::var(CHILD_PROVIDER).expect("child provider");
    let case = case(&provider, &root);
    let discovered = case
        .connector
        .discover_source_files(&case.ctx)
        .unwrap_or_else(|error| panic!("{provider}: discovery failed: {error:#}"));
    if provider == "antigravity" {
        assert!(
            !discovered
                .iter()
                .any(|source| source.role == DiscoveredSourceRole::SqliteDatabase),
            "antigravity must withdraw the SQLite store when a companion is excluded: {discovered:?}"
        );
        assert!(
            discovered
                .iter()
                .any(|source| source.role == DiscoveredSourceRole::PrimarySessionLog),
            "the independent transcript source must remain discoverable: {discovered:?}"
        );
    } else {
        assert!(
            discovered.is_empty(),
            "{provider}: an excluded SQLite companion must withdraw the whole store: {discovered:?}"
        );
        let conversations = case
            .connector
            .scan(&case.ctx)
            .unwrap_or_else(|error| panic!("{provider}: scan failed: {error:#}"));
        assert!(
            conversations.is_empty(),
            "{provider}: scan must not open a store whose SQLite companion is excluded"
        );
    }
}

#[test]
fn excluded_sqlite_companions_withdraw_the_whole_store() {
    for provider in ["opencode", "cursor", "devin", "antigravity"] {
        let temp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let case = case(provider, &root);
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sqlite_sidecar_exclusion_child", "--nocapture"])
            .env(CHILD_ROOT, &root)
            .env(CHILD_PROVIDER, provider)
            .env("CASS_EXCLUDE_PATHS", &case.wal)
            .output()
            .expect("spawn sqlite sidecar exclusion child");
        assert!(
            output.status.success(),
            "{provider} exclusion child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn wal_only_mtime_bump_marks_sqlite_store_fresh_for_incremental_discovery() {
    for provider in ["opencode", "cursor", "devin", "antigravity"] {
        let temp = TempDir::new().unwrap();
        let case = case(provider, temp.path());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let old = now.saturating_sub(7_200);
        for path in [&case.db, &case.wal, &case.shm, &case.journal]
            .into_iter()
            .chain(case.extra_sources.iter())
        {
            set_mtime(path, old);
        }
        let since_ms = i64::try_from(now.saturating_sub(3_600) * 1_000).unwrap();
        let ctx = ScanContext::with_roots(
            case.ctx.data_dir.clone(),
            case.ctx.scan_roots.clone(),
            Some(since_ms),
        )
        .without_local_default_stores();
        assert!(
            case.connector
                .discover_source_files(&ctx)
                .unwrap()
                .is_empty(),
            "{provider}: all store inputs older than since_ts must be filtered out"
        );

        set_mtime(&case.wal, now);
        let discovered = case.connector.discover_source_files(&ctx).unwrap();
        assert!(
            discovered
                .iter()
                .any(|source| source.source_path == case.db),
            "{provider}: WAL-only freshness must admit the database: {discovered:?}"
        );
        assert!(
            discovered
                .iter()
                .any(|source| source.source_path == case.wal),
            "{provider}: the fresh WAL must be in the dependency inventory: {discovered:?}"
        );
    }
}
