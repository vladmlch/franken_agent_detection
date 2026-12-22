//! Cross-provider SQLite companion dependency and exclusion regressions.
//!
//! These fixtures intentionally use invalid database bytes: the tested
//! boundary is before SQLite open/read. A companion exclusion must make the
//! whole store inadmissible, so the invalid bytes must never matter.

#![cfg(all(feature = "cursor", feature = "devin", feature = "opencode"))]

use std::path::{Path, PathBuf};
use std::process::Command;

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
    }
}

#[test]
fn discovery_includes_the_complete_sqlite_companion_lifecycle() {
    for provider in ["opencode", "cursor", "devin"] {
        let temp = TempDir::new().unwrap();
        let case = case(provider, temp.path());
        let discovered = case
            .connector
            .discover_source_files(&case.ctx)
            .unwrap_or_else(|error| panic!("{provider}: discovery failed: {error:#}"));
        assert_eq!(
            discovered.len(),
            4,
            "{provider}: db plus three existing companions must be discovered: {discovered:?}"
        );
        for (path, required) in [
            (&case.db, true),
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

#[test]
fn excluded_sqlite_companions_withdraw_the_whole_store() {
    for provider in ["opencode", "cursor", "devin"] {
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
