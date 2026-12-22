use super::*;
use crate::connectors::sqlite_dependencies::sqlite_sidecar_path as sidecar_path;
use serde_json::json;
use tempfile::TempDir;

fn open_test_connection(path: &Path) -> Connection {
    Connection::open(path.to_string_lossy().as_ref()).unwrap()
}

/// Schema as observed in CLI 3000.x stores (columns the connector reads
/// plus a few it ignores).
fn create_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                title TEXT,
                working_directory TEXT,
                backend_type TEXT,
                model TEXT,
                agent_mode TEXT,
                created_at INTEGER,
                last_activity_at INTEGER,
                main_chain_id INTEGER,
                hidden INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE message_nodes (
                row_id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                node_id INTEGER NOT NULL,
                parent_node_id INTEGER,
                chat_message TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                metadata TEXT,
                UNIQUE(session_id, node_id)
            );",
    )
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn insert_session(
    conn: &Connection,
    id: &str,
    title: &str,
    cwd: &str,
    created: i64,
    last: i64,
    main_chain_id: Option<i64>,
    hidden: i64,
) {
    conn.execute_compat(
        "INSERT INTO sessions (id, title, working_directory, backend_type, model, agent_mode, \
             created_at, last_activity_at, main_chain_id, hidden) \
             VALUES (?1, ?2, ?3, 'Windsurf', 'swe-1-7', 'bypass', ?4, ?5, ?6, ?7)",
        params![id, title, cwd, created, last, main_chain_id, hidden],
    )
    .unwrap();
}

fn insert_node(
    conn: &Connection,
    node_id: i64,
    session_id: &str,
    parent: Option<i64>,
    chat_message: &serde_json::Value,
    created: i64,
) {
    conn.execute_compat(
        "INSERT INTO message_nodes (node_id, session_id, parent_node_id, chat_message, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            node_id,
            session_id,
            parent,
            chat_message.to_string(),
            created
        ],
    )
    .unwrap();
}

/// The reference fixture shape: system → user → assistant(tool_call) →
/// tool → assistant, with an abandoned branch hanging off the user turn.
fn seed_reference_store(db_path: &Path) {
    let conn = open_test_connection(db_path);
    create_schema(&conn);
    insert_session(
        &conn,
        "bald-ketch",
        "Fix the broken checks",
        "/tmp/as-agent-lab/devin/project",
        1_786_004_275,
        1_786_004_400,
        Some(5),
        0,
    );
    insert_node(
        &conn,
        1,
        "bald-ketch",
        None,
        &json!({"message_id": "m1", "role": "system", "content": "You are Devin.", "metadata": {}}),
        1_786_004_275,
    );
    insert_node(
        &conn,
        2,
        "bald-ketch",
        Some(1),
        &json!({"message_id": "m2", "role": "user", "content": "Fix the broken checks.",
                    "metadata": {"is_user_input": true}}),
        1_786_004_280,
    );
    insert_node(
        &conn,
        3,
        "bald-ketch",
        Some(2),
        &json!({"message_id": "m3", "role": "assistant", "content": "Reading the file.",
                    "thinking": {"signature": "sig", "thinking": "I should read it first."},
                    "tool_calls": [{"id": "call_1", "index": 0, "kind": "function",
                                    "name": "read_file", "arguments": {"path": "hello.py"}}],
                    "metadata": {"num_tokens": null}}),
        1_786_004_290,
    );
    insert_node(
        &conn,
        4,
        "bald-ketch",
        Some(3),
        &json!({"message_id": "m4", "role": "tool", "content": "print(\"hello\")",
                    "tool_call_id": "call_1", "metadata": {}}),
        1_786_004_300,
    );
    insert_node(
        &conn,
        5,
        "bald-ketch",
        Some(4),
        &json!({"message_id": "m5", "role": "assistant", "content": "The check passes now.",
                    "metadata": {}}),
        1_786_004_400,
    );
    // Abandoned branch (an edited/retried turn): must never be indexed.
    insert_node(
        &conn,
        6,
        "bald-ketch",
        Some(2),
        &json!({"message_id": "m6", "role": "assistant", "content": "ABANDONED BRANCH TEXT"}),
        1_786_004_285,
    );
    // A hidden (retired) session with a valid chain: excluded like `devin list`.
    insert_session(
        &conn,
        "hidden-one",
        "Old",
        "/tmp/old",
        1_700_000_000,
        1_700_000_100,
        Some(7),
        1,
    );
    insert_node(
        &conn,
        7,
        "hidden-one",
        None,
        &json!({"message_id": "h1", "role": "user", "content": "hidden prompt"}),
        1_700_000_000,
    );
    // A session with no live chain: nothing to index.
    insert_session(
        &conn,
        "no-chain",
        "Empty",
        "/tmp/e",
        1_700_000_000,
        1_700_000_100,
        None,
        0,
    );
    drop(conn);
}

#[test]
fn extract_projects_the_main_chain_only() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    seed_reference_store(&db_path);

    let convs = DevinConnector::extract_from_sqlite(&db_path, None).unwrap();
    assert_eq!(convs.len(), 1, "hidden and chainless sessions are skipped");
    let conv = &convs[0];
    assert_eq!(conv.agent_slug, "devin");
    assert_eq!(conv.external_id.as_deref(), Some("bald-ketch"));
    assert_eq!(conv.title.as_deref(), Some("Fix the broken checks"));
    assert_eq!(
        conv.workspace.as_deref(),
        Some(Path::new("/tmp/as-agent-lab/devin/project"))
    );
    assert_eq!(conv.started_at, Some(1_786_004_275_000));
    assert_eq!(conv.ended_at, Some(1_786_004_400_000));
    assert_eq!(conv.source_path, db_path.join("bald-ketch"));
    assert_eq!(conv.metadata["model"], "swe-1-7");
    assert_eq!(conv.metadata["agent_mode"], "bypass");
    assert_eq!(conv.metadata["main_chain_nodes"], 5);
    assert_eq!(conv.metadata["off_chain_nodes"], 1);

    // system node dropped; four indexable turns in reading order.
    let roles: Vec<&str> = conv.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
    let idxs: Vec<i64> = conv.messages.iter().map(|m| m.idx).collect();
    assert_eq!(idxs, [0, 1, 2, 3]);
    assert!(
        conv.messages
            .iter()
            .all(|m| !m.content.contains("ABANDONED")),
        "off-chain branch leaked into the transcript"
    );

    let user = &conv.messages[0];
    assert_eq!(user.content, "Fix the broken checks.");
    assert_eq!(user.created_at, Some(1_786_004_280_000));
    assert_eq!(user.extra["is_user_input"], true);
    assert_eq!(user.extra["message_id"], "m2");

    let assistant = &conv.messages[1];
    assert_eq!(assistant.author.as_deref(), Some("swe-1-7"));
    assert_eq!(
        assistant.content,
        "Reading the file.\n[tool_call: read_file]"
    );
    assert_eq!(assistant.extra["thinking"], "I should read it first.");
    assert_eq!(assistant.invocations.len(), 1);
    assert_eq!(assistant.invocations[0].kind, "tool");
    assert_eq!(assistant.invocations[0].name, "read_file");
    assert_eq!(assistant.invocations[0].call_id.as_deref(), Some("call_1"));
    assert_eq!(
        assistant.invocations[0].arguments,
        Some(json!({"path": "hello.py"}))
    );

    let tool = &conv.messages[2];
    assert_eq!(tool.content, "print(\"hello\")");
    assert_eq!(tool.extra["tool_call_id"], "call_1");
    assert_eq!(conv.messages[3].content, "The check passes now.");
}

// cass review 2026-11-02 F4: batched loader == reference loader.
#[test]
fn batched_main_chain_matches_reference_for_long_chains_with_branches() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    let conn = open_test_connection(&db_path);
    create_schema(&conn);
    insert_session(&conn, "long", "Long", "/tmp/p", 1, 2, Some(600), 0);
    for id in 1..=600_i64 {
        let parent = if id == 1 { None } else { Some(id - 1) };
        insert_node(
            &conn,
            id,
            "long",
            parent,
            &json!({"message_id": format!("m{id}"), "role": "user", "content": format!("turn {id}"), "metadata": {}}),
            1_786_000_000 + id,
        );
    }
    for id in 601..=800_i64 {
        insert_node(
            &conn,
            id,
            "long",
            Some(10),
            &json!({"message_id": format!("b{id}"), "role": "user", "content": "branch", "metadata": {}}),
            1_786_000_000 + id,
        );
    }
    let reference = DevinConnector::load_main_chain(&conn, "long", 600).unwrap();
    let batched = batched_chain::load_main_chain_batched(&conn, "long", 600).unwrap();
    assert_eq!(batched.off_chain_nodes, reference.off_chain_nodes);
    assert_eq!(batched.off_chain_nodes, 200);
    let pairs = |c: &DevinChain| {
        c.nodes
            .iter()
            .map(|n| (n.chat_message.clone(), n.created_at))
            .collect::<Vec<_>>()
    };
    assert_eq!(pairs(&batched), pairs(&reference));
    assert_eq!(batched.nodes.len(), 600);
}

#[test]
fn extract_honors_since_ts_on_last_activity() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    seed_reference_store(&db_path);
    assert_eq!(
        DevinConnector::extract_from_sqlite(&db_path, Some(1_786_004_401_001))
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        DevinConnector::extract_from_sqlite(&db_path, Some(1_786_004_400_000))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn extract_tolerates_a_store_without_the_hidden_column() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    let conn = open_test_connection(&db_path);
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT, title TEXT, working_directory TEXT, model TEXT, \
             agent_mode TEXT, created_at INTEGER, last_activity_at INTEGER, main_chain_id INTEGER);
             CREATE TABLE message_nodes (node_id INTEGER, session_id TEXT, parent_node_id INTEGER, \
             chat_message TEXT, created_at INTEGER);",
    )
    .unwrap();
    conn.execute_compat(
        "INSERT INTO sessions VALUES ('s', NULL, '', NULL, NULL, 10, 20, 1)",
        params![],
    )
    .unwrap();
    insert_node(
        &conn,
        1,
        "s",
        None,
        &json!({"role": "user", "content": "first line\nsecond line"}),
        10,
    );
    drop(conn);
    let convs = DevinConnector::extract_from_sqlite(&db_path, None).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(
        convs[0].title.as_deref(),
        Some("first line"),
        "title falls back to the first user line"
    );
    assert!(
        convs[0].workspace.is_none(),
        "blank working_directory is no workspace"
    );
    assert_eq!(convs[0].messages[0].author, None);
}

#[test]
fn walk_main_chain_reports_cycles_missing_parents_and_depth_as_typed_errors() {
    let parents: HashMap<i64, Option<i64>> = HashMap::from([
        (1, None),
        (2, Some(1)),
        (3, Some(2)),
        (9, Some(9)),
        (10, Some(11)),
    ]);
    assert_eq!(walk_main_chain(&parents, 3).unwrap(), vec![1, 2, 3]);
    assert_eq!(
        walk_main_chain(&parents, 9),
        Err(DevinChainIntegrityError::Cycle { node_id: 9 })
    );
    assert_eq!(
        walk_main_chain(&parents, 10),
        Err(DevinChainIntegrityError::MissingParent { node_id: 11 })
    );
    assert_eq!(
        walk_main_chain(&parents, 42),
        Err(DevinChainIntegrityError::MissingParent { node_id: 42 })
    );
    let cycle: HashMap<i64, Option<i64>> = HashMap::from([(1, Some(2)), (2, Some(1))]);
    assert_eq!(
        walk_main_chain(&cycle, 1),
        Err(DevinChainIntegrityError::Cycle { node_id: 1 })
    );

    let max_depth_i64 = i64::try_from(MAX_CHAIN_DEPTH).expect("chain depth fits i64");
    let deep: HashMap<i64, Option<i64>> = (1..=(max_depth_i64 + 1))
        .map(|node| (node, (node > 1).then_some(node - 1)))
        .collect();
    assert_eq!(
        walk_main_chain(&deep, max_depth_i64 + 1),
        Err(DevinChainIntegrityError::MaxDepthExceeded {
            max_depth: MAX_CHAIN_DEPTH
        })
    );
}

#[test]
fn chat_message_parsing_covers_images_parts_and_empties() {
    let user_with_images = json!({"role": "user", "content": "look",
            "images": [{"width": 1, "height": 1, "base64_data": "AAAA"}, {"base64_data": "BBBB"}]});
    let message = message_from_chat_message(&user_with_images.to_string(), None, None).unwrap();
    assert_eq!(message.content, "[image]\n[image]\nlook");
    assert!(
        !message.content.contains("AAAA"),
        "base64 payload must not be indexed"
    );

    let parts = json!({"role": "assistant", "content": [
            {"type": "text", "text": "part one"},
            {"type": "image_url", "image_url": {"url": "data:..."}},
            {"type": "text", "text": "part two"}]});
    let message = message_from_chat_message(&parts.to_string(), Some(5_000), Some("m")).unwrap();
    assert_eq!(message.content, "part one\n[image]\npart two");
    assert_eq!(message.created_at, Some(5_000));

    let tool_with_image = json!({"role": "tool", "tool_call_id": "c", "content": "",
            "images": [{"base64_data": "CCCC"}]});
    let message = message_from_chat_message(&tool_with_image.to_string(), None, None).unwrap();
    assert_eq!(message.content, "[image]");

    assert!(message_from_chat_message(r#"{"role":"system","content":"x"}"#, None, None).is_none());
    assert!(
        message_from_chat_message(r#"{"role":"assistant","content":""}"#, None, None).is_none()
    );
    assert!(message_from_chat_message(r#"{"role":"user"}"#, None, None).is_none());
    assert!(message_from_chat_message("not json", None, None).is_none());
    assert!(message_from_chat_message("[1,2]", None, None).is_none());

    let tool_call_only = json!({"role": "assistant", "content": null,
            "tool_calls": [{"id": "x", "name": "bash", "arguments": {"cmd": "ls"}}]});
    let message = message_from_chat_message(&tool_call_only.to_string(), None, None).unwrap();
    assert_eq!(message.content, "[tool_call: bash]");
    assert_eq!(message.invocations[0].arguments, Some(json!({"cmd": "ls"})));

    let huge = "x".repeat(MAX_TOOL_ARGUMENTS_BYTES + 1);
    let big_call =
        json!({"role": "assistant", "tool_calls": [{"name": "w", "arguments": {"blob": huge}}]});
    let message = message_from_chat_message(&big_call.to_string(), None, None).unwrap();
    let marker = message.invocations[0]
        .arguments
        .as_ref()
        .unwrap()
        .as_str()
        .unwrap();
    assert!(
        marker.starts_with("[OMITTED large JSON payload bytes="),
        "{marker}"
    );
}

#[test]
fn scan_and_discovery_resolve_the_store_from_a_scan_root() {
    let dir = TempDir::new().unwrap();
    let devin_root = dir.path().join("devin");
    let cli_dir = devin_root.join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let db_path = cli_dir.join("sessions.db");
    seed_reference_store(&db_path);
    let connector = DevinConnector::new();

    // Explicit roots: the devin data root, the cli dir, and the db file
    // all resolve to the same store, deduplicated.
    let ctx = ScanContext::with_roots(
        dir.path().join("cass-data"),
        vec![
            ScanRoot::local(devin_root.clone()),
            ScanRoot::local(cli_dir.clone()),
            ScanRoot::local(db_path.clone()),
            ScanRoot::local(dir.path().join("nothing-here")),
        ],
        None,
    );
    let convs = connector.scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    let sources = connector.discover_source_files(&ctx).unwrap();
    // The store's truth spans the db plus any -wal/-shm the engine left
    // behind, so discovery lists the whole bundle (the shelley contract):
    // the database first, then each present sidecar with its role.
    let wal_path = sidecar_path(&db_path, "-wal");
    let shm_path = sidecar_path(&db_path, "-shm");
    let expected = 1 + usize::from(wal_path.is_file()) + usize::from(shm_path.is_file());
    assert_eq!(sources.len(), expected);
    assert_eq!(sources[0].source_path, db_path);
    assert_eq!(sources[0].role, DiscoveredSourceRole::SqliteDatabase);
    assert_eq!(sources[0].scan_root, devin_root);
    if wal_path.is_file() {
        let wal = sources
            .iter()
            .find(|source| source.source_path == wal_path)
            .expect("present WAL sidecar must be discovered");
        assert_eq!(wal.role, DiscoveredSourceRole::MetadataSidecar);
        assert!(wal.required_for_reconstruction);
    }
    if shm_path.is_file() {
        let shm = sources
            .iter()
            .find(|source| source.source_path == shm_path)
            .expect("present SHM sidecar must be discovered");
        assert_eq!(shm.role, DiscoveredSourceRole::MetadataSidecar);
        assert!(!shm.required_for_reconstruction);
    }

    // Default detection with a store under data_dir scopes the scan to it.
    let scoped = ScanContext::local_default(devin_root.clone(), None);
    assert_eq!(connector.scan(&scoped).unwrap().len(), 1);
    let scoped_db = ScanContext::local_default(db_path.clone(), None);
    assert_eq!(connector.scan(&scoped_db).unwrap().len(), 1);

    // No store anywhere under the roots: empty, not an error.
    let empty = ScanContext::with_roots(
        dir.path().join("cass-data"),
        vec![ScanRoot::local(dir.path().join("nothing-here"))],
        None,
    );
    assert!(connector.scan(&empty).unwrap().is_empty());
    assert!(connector.discover_source_files(&empty).unwrap().is_empty());
}

/// A WAL-only commit — how the live CLI appends a turn while holding the
/// store open — leaves the primary file's size and mtime untouched, so a
/// completion whose reuse evidence names only the primary authorizes the
/// host's ledger to skip the store and the appended turn never reaches
/// the index (found when cass moved to the merged 0.3.11 lineage; see
/// cass agent_detection_completeness devin_ingestion). The completion
/// must carry the -wal, exactly like the shelley connector's stores.
#[test]
fn source_boundary_completion_carries_the_live_wal() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    seed_reference_store(&db_path);
    // The live-CLI shape: a second connection holds the store in WAL
    // mode with committed-but-uncheckpointed frames.
    let writer = open_test_connection(&db_path);
    writer
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    insert_session(
        &writer,
        "live-turn",
        "Live turn",
        "/work/live",
        300,
        400,
        Some(9),
        0,
    );
    insert_node(
        &writer,
        9,
        "live-turn",
        None,
        &json!({"role": "user", "content": "appended while the CLI holds the store"}),
        350,
    );
    let wal_path = sidecar_path(&db_path, "-wal");
    assert!(wal_path.is_file(), "fixture must hold a live WAL");

    let connector = DevinConnector::new();
    let ctx = ScanContext::with_roots(
        dir.path().join("cass-data"),
        vec![ScanRoot::local(db_path.clone())],
        None,
    );

    let mut completions: Vec<SourceCompletion> = Vec::new();
    let mut emitted = 0usize;
    {
        let mut on_complete = |completion: &SourceCompletion| {
            completions.push(completion.clone());
            Ok(())
        };
        let mut hooks = SourceScanHooks {
            should_scan_source: None,
            on_source_complete: Some(&mut on_complete),
        };
        connector
            .scan_with_source_boundaries(&ctx, &mut hooks, &mut |_conv| {
                emitted += 1;
                Ok(())
            })
            .unwrap();
    }

    // Both the seeded conversation and the WAL-only turn are readable
    // through the strict read-only open while the writer still holds it.
    assert_eq!(emitted, 2, "the WAL-only turn must be scanned");
    assert_eq!(completions.len(), 1, "one store => one completion");
    let completion = &completions[0];
    assert_eq!(completion.source.role, DiscoveredSourceRole::SqliteDatabase);
    assert_eq!(completion.source.source_path, db_path);
    assert_eq!(
        completion.required_sidecars.len(),
        3,
        "completion carries the full -wal/-shm/-journal lifecycle, including absent companions"
    );
    let wal = completion
        .required_sidecars
        .iter()
        .find(|source| source.source_path == wal_path)
        .expect("the -wal is the reuse evidence a WAL-only commit invalidates");
    assert_eq!(wal.role, DiscoveredSourceRole::MetadataSidecar);
    assert!(wal.required_for_reconstruction);
    assert_eq!(wal.origin, completion.source.origin);
    assert_eq!(wal.scan_root, completion.source.scan_root);
    for (suffix, required) in [("-shm", false), ("-journal", true)] {
        let expected = sidecar_path(&db_path, suffix);
        let sidecar = completion
            .required_sidecars
            .iter()
            .find(|source| source.source_path == expected)
            .unwrap_or_else(|| panic!("completion must track {suffix}"));
        assert_eq!(sidecar.required_for_reconstruction, required);
    }

    // Discovery lists the whole store bundle, so the host's pre-scan
    // dependency evidence covers the sidecars the completion names.
    let discovered = connector.discover_source_files(&ctx).unwrap();
    assert!(
        discovered
            .iter()
            .any(|source| source.role == DiscoveredSourceRole::SqliteDatabase
                && source.source_path == db_path)
    );
    let discovered_wal = discovered
        .iter()
        .find(|source| source.source_path == wal_path)
        .expect("discovery must list the live -wal");
    assert_eq!(discovered_wal.role, DiscoveredSourceRole::MetadataSidecar);
    assert!(discovered_wal.required_for_reconstruction);

    drop(writer);
}

// cass review 2026-11-02 F5
#[test]
fn scan_reports_an_unreadable_database() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    std::fs::write(&db_path, b"this is not a sqlite database").unwrap();
    let ctx = crate::connectors::scan::ScanContext::with_roots(
        dir.path().to_path_buf(),
        vec![crate::connectors::scan::ScanRoot::local(db_path.clone())],
        None,
    );
    assert!(DevinConnector::new().scan(&ctx).is_err());
}

#[test]
fn database_path_from_root_accepts_file_cli_dir_and_data_root() {
    let dir = TempDir::new().unwrap();
    let cli = dir.path().join("cli");
    std::fs::create_dir_all(&cli).unwrap();
    std::fs::write(cli.join("sessions.db"), b"").unwrap();
    assert_eq!(
        DevinConnector::database_path_from_root(dir.path()),
        cli.join("sessions.db")
    );
    assert_eq!(
        DevinConnector::database_path_from_root(&cli),
        cli.join("sessions.db")
    );
    let file = dir.path().join("other.db");
    assert_eq!(DevinConnector::database_path_from_root(&file), file);
    let missing = dir.path().join("missing");
    assert_eq!(
        DevinConnector::database_path_from_root(&missing),
        missing.join("sessions.db")
    );
}

#[test]
fn main_chain_session_is_proven_main() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    seed_reference_store(&db_path);
    let convs = DevinConnector::extract_from_sqlite(&db_path, None).unwrap();
    assert_eq!(convs.len(), 1);
    // The sessions-table main chain is provably a main session; the
    // subagent trees are a separate follow-up and never emitted here.
    assert_eq!(convs[0].metadata["is_subagent"], json!(false));
    assert!(convs[0].metadata.get("parent_id").is_none());
}

#[test]
fn cli_subagent_subtrees_become_child_conversations() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("sessions.db");
    let conn = open_test_connection(&db);
    create_schema(&conn);
    insert_session(&conn, "parent-s", "Parent", "/w", 1_000, 2_000, Some(3), 0);
    insert_node(
        &conn,
        1,
        "parent-s",
        None,
        &json!({"role": "system", "content": "main"}),
        1_000,
    );
    insert_node(
        &conn,
        2,
        "parent-s",
        Some(1),
        &json!({"role": "user", "content": "spawn a helper"}),
        1_001,
    );
    insert_node(
        &conn,
        3,
        "parent-s",
        Some(2),
        &json!({"role": "assistant", "content": "spawned"}),
        1_002,
    );
    insert_node(
        &conn,
        10,
        "parent-s",
        None,
        &json!({"role": "system", "content": "You are a subagent of Devin. Investigate"}),
        1_003,
    );
    insert_node(
        &conn,
        11,
        "parent-s",
        Some(10),
        &json!({"role": "user", "content": "investigate the bug"}),
        1_004,
    );
    insert_node(
        &conn,
        12,
        "parent-s",
        Some(11),
        &json!({"role": "assistant", "content": "found it"}),
        1_005,
    );
    drop(conn);

    let convs = DevinConnector::extract_from_sqlite(&db, None).unwrap();
    let main = convs
        .iter()
        .find(|c| c.external_id.as_deref() == Some("parent-s"))
        .unwrap();
    assert_eq!(main.metadata["is_subagent"], false);
    assert_eq!(main.messages.len(), 2);

    let sub = convs
        .iter()
        .find(|c| c.external_id.as_deref() == Some("parent-s:agent-10"))
        .unwrap();
    assert_eq!(sub.metadata["is_subagent"], true);
    assert_eq!(sub.metadata["parent_id"], "parent-s");
    assert_eq!(sub.metadata["subagent_root_node"], 10);
    assert_eq!(sub.metadata["session_id"], "parent-s");
    assert_eq!(sub.metadata["source"], "sqlite");
    assert_eq!(sub.workspace.as_deref(), Some(Path::new("/w")));
    assert_eq!(sub.title.as_deref(), Some("investigate the bug"));
    assert_eq!(sub.started_at, Some(1_003_000));
    assert_eq!(sub.ended_at, Some(1_005_000));
    let texts: Vec<_> = sub.messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(texts, vec!["investigate the bug", "found it"]);
    assert_eq!(
        sub.messages.iter().map(|m| m.idx).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert!(sub.source_path.ends_with("parent-s:agent-10"));
    assert_eq!(convs.len(), 2);
}

#[test]
fn cli_subagent_handles_legacy_schema_and_empty_or_gated_subtrees() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("sessions.db");
    let conn = open_test_connection(&db);
    // Legacy store without `row_id` or `hidden`.
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT, title TEXT, working_directory TEXT, model TEXT, \
             agent_mode TEXT, created_at INTEGER, last_activity_at INTEGER, main_chain_id INTEGER);
             CREATE TABLE message_nodes (node_id INTEGER, session_id TEXT, parent_node_id INTEGER, \
             chat_message TEXT, created_at INTEGER);",
    )
    .unwrap();
    conn.execute_compat(
        "INSERT INTO sessions VALUES ('s1', 'Main', '', NULL, NULL, 100, 200, 2)",
        params![],
    )
    .unwrap();
    insert_node(
        &conn,
        1,
        "s1",
        None,
        &json!({"role": "system", "content": "main"}),
        100,
    );
    insert_node(
        &conn,
        2,
        "s1",
        Some(1),
        &json!({"role": "user", "content": "hello"}),
        105,
    );
    // Valid subagent root without `row_id`.
    insert_node(
        &conn,
        10,
        "s1",
        None,
        &json!({"role": "system", "content": "You are a subagent of Devin"}),
        110,
    );
    insert_node(
        &conn,
        11,
        "s1",
        Some(10),
        &json!({"role": "user", "content": "legacy child"}),
        115,
    );
    // Childless marker root: ignored.
    insert_node(
        &conn,
        20,
        "s1",
        None,
        &json!({"role": "system", "content": "You are a subagent of Devin"}),
        120,
    );
    // Marker root with only a system child (no indexable messages): ignored.
    insert_node(
        &conn,
        30,
        "s1",
        None,
        &json!({"role": "system", "content": "You are a subagent of Devin"}),
        130,
    );
    insert_node(
        &conn,
        31,
        "s1",
        Some(30),
        &json!({"role": "system", "content": "still system"}),
        135,
    );
    drop(conn);

    let convs = DevinConnector::extract_from_sqlite(&db, None).unwrap();
    assert_eq!(convs.len(), 2);
    let sub = convs
        .iter()
        .find(|c| c.external_id.as_deref() == Some("s1:agent-10"))
        .unwrap();
    assert_eq!(sub.messages.len(), 1);
    assert_eq!(sub.messages[0].content, "legacy child");
    assert!(sub.workspace.is_none());

    // `since_ts` more than the one-second rounding slack beyond
    // `last_activity_at` (200s -> 200_000ms) skips both main and subagents.
    let gated = DevinConnector::extract_from_sqlite(&db, Some(201_001)).unwrap();
    assert!(gated.is_empty());
}

#[test]
fn sqlite_extract_keeps_one_snapshot_across_session_and_message_queries() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::connectors::sqlite_sync::{OpenFlags, open_with_flags};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    let writer = open_test_connection(&db_path);
    writer.execute("PRAGMA journal_mode = WAL;").unwrap();
    create_schema(&writer);
    insert_session(&writer, "s", "before", "", 100, 200, Some(1), 0);
    insert_node(
        &writer,
        1,
        "s",
        None,
        &json!({"role": "user", "content": "before", "metadata": {}}),
        100,
    );

    // Use a live read connection rather than the production opener: a
    // same-process writer can intentionally force the production opener
    // onto a private snapshot, which would mask this regression. The hook
    // commits from a peer exactly after the sessions query and before the
    // message-chain queries.
    let reader =
        open_with_flags(db_path.to_str().unwrap(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mutated = Arc::new(AtomicBool::new(false));
    let mutation_observed = Arc::clone(&mutated);
    let mutation_db_path = db_path.clone();
    let mutate_after_sessions = move || {
        if !mutation_observed.swap(true, Ordering::SeqCst) {
            let peer = rusqlite::Connection::open(&mutation_db_path).unwrap();
            peer.busy_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            peer.execute_batch(
                "UPDATE message_nodes
                     SET chat_message = '{\"role\":\"user\",\"content\":\"after\",\"metadata\":{}}'
                     WHERE session_id = 's' AND node_id = 1;",
            )
            .unwrap();
        }
    };

    let first = DevinConnector::extract_from_sqlite_connection_inner(
        &reader,
        &db_path,
        None,
        Some(&mutate_after_sessions),
    )
    .unwrap();
    assert!(mutated.load(Ordering::SeqCst));
    assert!(first.chain_failures.is_empty());
    assert_eq!(first.conversations.len(), 1);
    assert_eq!(
        first.conversations[0].messages[0].content, "before",
        "message queries must not see a commit newer than the sessions query"
    );

    // The transaction must end promptly, so the next extraction observes
    // the committed update instead of pinning the old snapshot.
    let second = DevinConnector::extract_from_sqlite_connection(&reader, &db_path, None).unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].messages[0].content, "after");
}

fn insert_user_turn(
    conn: &Connection,
    node_id: i64,
    session_id: &str,
    parent: Option<i64>,
    text: &str,
) {
    insert_node(
        conn,
        node_id,
        session_id,
        parent,
        &json!({"role": "user", "content": text, "metadata": {"is_user_input": true}}),
        1_700_000_000 + node_id,
    );
}

#[test]
fn sqlite_incremental_same_second_watermark_keeps_second_granularity_session() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    let conn = open_test_connection(&db_path);
    create_schema(&conn);
    insert_session(
        &conn,
        "same-second",
        "same second",
        "/work/devin",
        1_700_000_000,
        1_700_000_000,
        Some(1),
        0,
    );
    insert_user_turn(
        &conn,
        1,
        "same-second",
        None,
        "updated inside the watermark second",
    );
    insert_session(
        &conn,
        "outside-slack",
        "outside slack",
        "/work/devin",
        1_699_999_999,
        1_699_999_999,
        Some(2),
        0,
    );
    insert_user_turn(
        &conn,
        2,
        "outside-slack",
        None,
        "too old even with rounding slack",
    );
    drop(conn);

    // The host watermark has millisecond precision while the store rounds
    // the outer session timestamps to whole seconds.
    let convs = DevinConnector::extract_from_sqlite(&db_path, Some(1_700_000_000_500)).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].external_id.as_deref(), Some("same-second"));
}

#[test]
fn sqlite_incremental_null_outer_timestamp_falls_through_to_messages() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    let conn = open_test_connection(&db_path);
    create_schema(&conn);
    conn.execute_compat(
        "INSERT INTO sessions (id, title, working_directory, backend_type, model, agent_mode, \
             created_at, last_activity_at, main_chain_id, hidden) \
             VALUES (?1, ?2, ?3, 'Windsurf', 'swe-1-7', 'bypass', NULL, NULL, ?4, 0)",
        params!["null-outer-ts", "null timestamps", "/work/devin", 1_i64],
    )
    .unwrap();
    insert_node(
        &conn,
        1,
        "null-outer-ts",
        None,
        &json!({"role": "user", "content": "must not become epoch zero", "metadata": {"is_user_input": true}}),
        1_800_000_000,
    );
    drop(conn);

    let convs = DevinConnector::extract_from_sqlite(&db_path, Some(1_800_000_000_000)).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].external_id.as_deref(), Some("null-outer-ts"));
    assert!(
        convs[0]
            .messages
            .iter()
            .any(|message| message.content.contains("must not become epoch zero"))
    );
}

#[test]
fn sqlite_incremental_null_outer_timestamp_with_unknown_message_time_is_not_zero() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sessions.db");
    let conn = open_test_connection(&db_path);
    create_schema(&conn);
    conn.execute_compat(
        "INSERT INTO sessions (id, title, working_directory, backend_type, model, agent_mode,              created_at, last_activity_at, main_chain_id, hidden)              VALUES (?1, ?2, ?3, 'Windsurf', 'swe-1-7', 'bypass', NULL, NULL, ?4, 0)",
        params!["null-unknown", "null unknown timestamps", "/work/devin", 1_i64],
    )
    .unwrap();
    insert_node(
        &conn,
        1,
        "null-unknown",
        None,
        &json!({"role": "user", "content": "unknown time stays visible", "metadata": {"is_user_input": true}}),
        0,
    );
    drop(conn);

    let convs = DevinConnector::extract_from_sqlite(&db_path, Some(1_800_000_000_000)).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].external_id.as_deref(), Some("null-unknown"));
    assert_eq!(convs[0].messages[0].created_at, None);
}

fn seed_chain_integrity_failure_store(db_path: &Path, mode: &str) {
    let conn = open_test_connection(db_path);
    create_schema(&conn);
    insert_session(
        &conn,
        "healthy",
        "healthy sibling",
        "/work/devin",
        1_700_000_000,
        1_700_000_001,
        Some(1),
        0,
    );
    insert_user_turn(&conn, 1, "healthy", None, "healthy sibling survives");
    insert_session(
        &conn,
        "damaged",
        "damaged chain",
        "/work/devin",
        1_700_000_000,
        1_700_000_001,
        Some(10),
        0,
    );
    match mode {
        "cycle" => {
            insert_user_turn(&conn, 10, "damaged", Some(11), "cycle ten");
            insert_user_turn(&conn, 11, "damaged", Some(10), "cycle eleven");
        }
        "missing-parent" => {
            insert_user_turn(&conn, 10, "damaged", Some(99), "missing parent");
        }
        "depth" => {
            // 50k autocommitted rows would make the regression unnecessarily
            // slow. One explicit transaction still builds the exact production
            // shape: a tip whose parent chain has MAX_CHAIN_DEPTH + 1 nodes.
            let payload = r#"{"role":"user","content":"depth","metadata":{"is_user_input":true}}"#;
            let mut batch = String::from("BEGIN;");
            let mut rows = Vec::new();
            rows.push(format!("(10, 'damaged', -1, '{payload}', 1700000000)"));
            for node_id in -i64::try_from(MAX_CHAIN_DEPTH).expect("chain depth fits i64")..=-1 {
                let parent =
                    if node_id == -i64::try_from(MAX_CHAIN_DEPTH).expect("chain depth fits i64") {
                        "NULL".to_string()
                    } else {
                        (node_id - 1).to_string()
                    };
                rows.push(format!(
                    "({node_id}, 'damaged', {parent}, '{payload}', 1700000000)"
                ));
                if rows.len() == 500 {
                    batch.push_str(
                        "INSERT INTO message_nodes (node_id, session_id, parent_node_id, chat_message, created_at) VALUES ",
                    );
                    batch.push_str(&rows.join(","));
                    batch.push(';');
                    rows.clear();
                }
            }
            if !rows.is_empty() {
                batch.push_str(
                    "INSERT INTO message_nodes (node_id, session_id, parent_node_id, chat_message, created_at) VALUES ",
                );
                batch.push_str(&rows.join(","));
                batch.push(';');
            }
            batch.push_str("COMMIT;");
            conn.execute_batch(&batch).unwrap();
        }
        other => unreachable!("unknown integrity failure mode {other}"),
    }
    drop(conn);
}

#[test]
fn chain_integrity_failures_emit_siblings_but_fail_closed_without_completion() {
    for mode in ["cycle", "missing-parent", "depth"] {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("sessions.db");
        seed_chain_integrity_failure_store(&db_path, mode);
        let connector = DevinConnector::new();
        let ctx = ScanContext::with_roots(
            dir.path().join("cass-data"),
            vec![ScanRoot::local(db_path.clone())],
            None,
        );
        let mut completions = 0usize;
        let mut emitted = Vec::new();
        let scan_result = {
            let mut on_complete = |_: &SourceCompletion| {
                completions += 1;
                Ok(())
            };
            let mut hooks = SourceScanHooks {
                should_scan_source: None,
                on_source_complete: Some(&mut on_complete),
            };
            connector.scan_with_source_boundaries(&ctx, &mut hooks, &mut |conversation| {
                emitted.push(conversation.external_id.clone().unwrap_or_default());
                Ok(())
            })
        };
        let error = scan_result.unwrap_err();
        let chain = format!("{error:#}");
        assert!(
            chain.contains("Devin scan incomplete"),
            "{mode}: failure must be recorded as a scan failure: {chain}"
        );
        assert!(
            chain.contains("damaged main chain") || chain.contains("main chain"),
            "{mode}: failure must name chain reconstruction: {chain}"
        );
        assert_eq!(
            emitted,
            vec!["healthy".to_string()],
            "{mode}: the valid sibling session must still stream"
        );
        assert_eq!(
            completions, 0,
            "{mode}: a partially reconstructed store must not be certified complete"
        );
    }
}
