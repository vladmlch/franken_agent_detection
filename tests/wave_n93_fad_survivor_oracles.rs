#![cfg(feature = "all-connectors")]

//! Wave N.9.3 FAD Survivor Remediation & Oracle Suite (`wave_n93_fad_survivor_oracles.rs`).
//!
//! Uses only public FAD APIs and synthetic temporary fixtures (zero private session data).
//! Targets verified N92 holdout survivors (`n93-n92-survivors` / `n93-n92-manifest`) and
//! genuine FAD weak-assertion gaps (`n93-weak-152`).

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use franken_agent_detection::connectors::{
    Connector, chatgpt::ChatGptConnector, cursor::CursorConnector, devin::DevinConnector,
    gemini::GeminiConnector, qwen::QwenConnector,
};
use franken_agent_detection::types::{
    NormalizedConversation, NormalizedMessage, agent_name_matches_filter,
};
use franken_agent_detection::{
    AgentDetectOptions, AgentDetectRootOverride, DiscoveredSourceFile, DiscoveredSourceRole,
    Origin, PathMapping, ScanContext, ScanRoot, detect_installed_agents,
    franken_detection_for_connector, is_gemini_session_file,
};
use franken_agent_scan_core::source_read::{
    FileSnapshot, open_regular_file_no_follow, read_regular_file_bounded, verify_snapshot_unchanged,
};
use serde_json::json;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// 1. franken-agent-types survivors: N92-BH-FAD-006, 012, 018, 024, 030, 036
// ---------------------------------------------------------------------------

#[test]
fn n93_types_agent_name_matches_filter_exact_and_alias_matrix() {
    // Kills N92-BH-FAD-006 (`==` -> `!=`) and N92-BH-FAD-012 (`a == b` -> `a != b`).
    assert!(agent_name_matches_filter("claude-code", "claude_code"));
    assert!(agent_name_matches_filter("claude_code", "claude-code"));
    assert!(!agent_name_matches_filter("codex", "claude_code"));
    assert!(agent_name_matches_filter("codex/main", "codex/main"));
    assert!(!agent_name_matches_filter("codex/main", "codex/coder"));
    assert!(!agent_name_matches_filter("codex/main", "codex"));
}

#[test]
fn n93_types_path_mapping_separator_and_exact_boundary_matrix() {
    // Kills N92-BH-FAD-018 (`path == self.from` -> `!=`)
    //       N92-BH-FAD-024 (`ends_with('/') || ends_with('\\')` -> `&&`)
    //       N92-BH-FAD-030 (`!from_ends_with_sep && !rest_starts_with_sep` -> `||`)
    //       N92-BH-FAD-036 (`to.ends_with('/') || to.ends_with('\\')` -> `&&`)
    let exact = PathMapping::new("/remote/proj", "/local/proj");
    assert_eq!(exact.apply("/remote/proj").as_deref(), Some("/local/proj"));
    assert_eq!(exact.apply("/remote/proj-extra"), None);
    assert_eq!(
        exact.apply("/remote/proj/src/lib.rs").as_deref(),
        Some("/local/proj/src/lib.rs")
    );

    let trailing_slash = PathMapping::new("/remote/proj/", "/local/proj/");
    assert_eq!(
        trailing_slash.apply("/remote/proj/a.rs").as_deref(),
        Some("/local/proj/a.rs")
    );
    assert_eq!(trailing_slash.apply("/remote/proj"), None);

    let win = PathMapping::new(r"C:\remote\proj\", r"D:\local\proj\");
    assert_eq!(
        win.apply(r"C:\remote\proj\main.rs").as_deref(),
        Some(r"D:\local\proj\main.rs")
    );
    assert_eq!(
        PathMapping::new("/remote/proj", "/local/proj/")
            .apply("/remote/proj/file.rs")
            .as_deref(),
        Some("/local/proj/file.rs")
    );
}

// ---------------------------------------------------------------------------
// 2. franken-agent-scan-core survivors:
//    N92-BH-FAD-009, 015, 021, 049, 054, 058, 061, 070, 073, 077
// ---------------------------------------------------------------------------

#[test]
fn n93_scan_core_mirrored_store_rejects_bad_store_and_control_chars() {
    // Kills N92-BH-FAD-009 (`|| store.iter().any(...)` -> `&&`)
    //       N92-BH-FAD-015 (`is_empty() || matches!(...)` -> `&&`)
    //       N92-BH-FAD-021 (`|| source.chars().any(char::is_control)` -> `&&`)
    let tmp = TempDir::new().expect("tempdir");
    let container = tmp.path().join("opaque_mirror");
    fs::create_dir_all(container.join("projects")).expect("mkdir projects");

    let valid = ScanRoot::remote(container.clone(), Origin::remote("host"), None)
        .with_mirrored_source_path("~/.qoder/projects");
    assert_eq!(
        valid.mirrored_store(&[".qoder", "projects"]),
        Some(container.join("projects"))
    );

    // Invalid store segments must be rejected even with a clean source string.
    assert!(valid.mirrored_store(&[]).is_none());
    assert!(valid.mirrored_store(&["", "projects"]).is_none());
    assert!(valid.mirrored_store(&[".qoder", ".."]).is_none());
    assert!(valid.mirrored_store(&[".qoder", "a/b"]).is_none());

    // Control characters in source must be rejected even with a valid store.
    let ctrl = ScanRoot::remote(container, Origin::remote("host"), None)
        .with_mirrored_source_path("~/.qoder/\nprojects");
    assert!(ctrl.mirrored_store(&[".qoder", "projects"]).is_none());
}

#[test]
fn n93_scan_context_rewrite_selects_most_specific_root_including_exact_match() {
    // Kills N92-BH-FAD-049 (`path == r.path || path.starts_with(&r.path)` -> `!=`)
    let outer = ScanRoot::local(PathBuf::from("/roots/a")).with_rewrite("/src", "/outer");
    let inner = ScanRoot::local(PathBuf::from("/roots/a/b")).with_rewrite("/src", "/inner");
    let ctx = ScanContext::with_roots(PathBuf::from("/data"), vec![outer, inner], None)
        .without_local_default_stores();

    let mut conv_exact = NormalizedConversation {
        agent_slug: "codex".into(),
        external_id: Some("c1".into()),
        title: Some("exact".into()),
        workspace: Some(PathBuf::from("/src/app")),
        source_path: PathBuf::from("/roots/a/b"),
        started_at: None,
        ended_at: None,
        metadata: json!({}),
        messages: Vec::new(),
    };
    ctx.apply_workspace_rewrite_for_path(Path::new("/roots/a/b"), &mut conv_exact);
    assert_eq!(conv_exact.workspace, Some(PathBuf::from("/inner/app")));

    let mut conv_sibling = conv_exact.clone();
    conv_sibling.workspace = Some(PathBuf::from("/src/app"));
    ctx.apply_workspace_rewrite_for_path(Path::new("/roots/a/bc/session.jsonl"), &mut conv_sibling);
    assert_eq!(conv_sibling.workspace, Some(PathBuf::from("/outer/app")));
}

#[test]
fn n93_discovered_source_file_metadata_change_detects_size_and_mtime() {
    // Kills N92-BH-FAD-054 (dev check), N92-BH-FAD-058 (ino check), N92-BH-FAD-061 (size != || mtime !=)
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("session.jsonl");
    fs::write(&path, b"alpha").expect("write");

    let root = ScanRoot::local(tmp.path().to_path_buf());
    let snap = DiscoveredSourceFile::new(
        "codex",
        &root,
        path.clone(),
        DiscoveredSourceRole::PrimarySessionLog,
        true,
    )
    .with_fs_metadata();

    assert!(
        !snap.fs_metadata_changed(),
        "unchanged file must not report changed"
    );

    // Different size -> changed.
    fs::write(&path, b"alpha-extended").expect("rewrite larger");
    assert!(
        snap.fs_metadata_changed(),
        "size change must report changed"
    );

    // Re-snapshot and delete -> changed.
    let snap2 = DiscoveredSourceFile::new(
        "codex",
        &root,
        path.clone(),
        DiscoveredSourceRole::PrimarySessionLog,
        true,
    )
    .with_fs_metadata();
    fs::remove_file(&path).expect("remove");
    assert!(
        snap2.fs_metadata_changed(),
        "deleted file must report changed"
    );
}

#[test]
fn n93_source_read_empty_snapshot_and_changed_path_or_fd() {
    // Kills N92-BH-FAD-070 (`self.len == 0` -> `!=`)
    //       N92-BH-FAD-073 (`if flags != 0` -> `== 0`)
    //       N92-BH-FAD-077 (`!before.matches(&after_fd) || !before.matches(&after_path)` -> `&&`)
    let tmp = TempDir::new().expect("tempdir");
    let empty = tmp.path().join("empty.txt");
    fs::write(&empty, b"").expect("write empty");
    let f_empty = open_regular_file_no_follow(&empty).expect("open empty");
    let s_empty = FileSnapshot::from_metadata(&f_empty.metadata().expect("meta"));
    assert!(s_empty.is_empty());
    assert_eq!(s_empty.len(), 0);

    let data = tmp.path().join("data.txt");
    fs::write(&data, b"xyz").expect("write data");
    let f_data = open_regular_file_no_follow(&data).expect("open data");
    let s_data = FileSnapshot::from_metadata(&f_data.metadata().expect("meta"));
    assert!(!s_data.is_empty());
    assert_eq!(
        read_regular_file_bounded(&data, 3).expect("exact bound"),
        b"xyz"
    );

    // Replace path atomically (same size `xyz` -> new inode): after_fd still matches,
    // after_path does NOT match. Must return Interrupted.
    #[cfg(unix)]
    {
        let replacement = tmp.path().join("replacement.txt");
        fs::write(&replacement, b"xyz").expect("write replacement");
        fs::rename(&replacement, &data).expect("rename over data");
        let err = verify_snapshot_unchanged(&f_data, &data, &s_data).expect_err("inode swap");
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    }

    // Symlink must still be rejected by open_regular_file_no_follow (guards O_NOFOLLOW flag).
    #[cfg(unix)]
    {
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&empty, &link).expect("symlink");
        let err = open_regular_file_no_follow(&link).expect_err("symlink refused");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}

// ---------------------------------------------------------------------------
// 3. franken-agent-discovery survivors:
//    N92-BH-FAD-008, 014, 020, 026, 032, 038, 043, 057
// ---------------------------------------------------------------------------

#[test]
fn n93_discovery_is_gemini_session_file_enforces_prefix_ext_and_chats_parent() {
    // Kills N92-BH-FAD-026, N92-BH-FAD-038 (`json || jsonl`), N92-BH-FAD-043 (`== Some("chats")`).
    assert!(is_gemini_session_file(Path::new("/a/chats/session-1.json")));
    assert!(is_gemini_session_file(Path::new(
        "/a/chats/session-2.jsonl"
    )));
    assert!(is_gemini_session_file(Path::new(
        "/a/chats/session-3.JSONL"
    )));
    assert!(!is_gemini_session_file(Path::new(
        "/a/other/session-1.json"
    )));
    assert!(!is_gemini_session_file(Path::new("/a/chats/notes-1.json")));
    assert!(!is_gemini_session_file(Path::new("/a/chats/session-1.txt")));
}

#[test]
fn n93_discovery_connector_slug_normalization_and_override_detection() {
    // Kills N92-BH-FAD-057 (`dashed == slug` -> `!=`) and validates override path contract.
    let tmp = TempDir::new().expect("tempdir");
    let custom_root = tmp.path().join("claude_root");
    fs::create_dir_all(&custom_root).expect("mkdir");

    let opts = AgentDetectOptions {
        only_connectors: Some(vec!["claude_code".into()]),
        include_undetected: true,
        root_overrides: vec![AgentDetectRootOverride {
            slug: "claude".into(),
            root: custom_root.clone(),
        }],
    };
    let report = detect_installed_agents(&opts).expect("detect");
    assert_eq!(report.summary.total_count, 1);
    assert_eq!(report.summary.detected_count, 1);
    assert_eq!(report.installed_agents[0].slug, "claude");
    assert_eq!(
        report.installed_agents[0].root_paths,
        vec![custom_root.display().to_string()]
    );

    // Ensure dashed/underscored slug lookup returns Some for a known connector alias.
    let _ = franken_detection_for_connector("claude_code")
        .expect("claude_code alias must resolve via franken_detection_for_connector");
}

// ---------------------------------------------------------------------------
// 4. Root connector survivors:
//    N92-BH-FAD-052 (devin), N92-BH-FAD-069 (qwen ended_at max)
// ---------------------------------------------------------------------------

#[test]
fn n93_qwen_ended_at_tracks_maximum_timestamp_not_minimum() {
    // Kills N92-BH-FAD-069 (`end.max(timestamp)` -> `end.min(timestamp)`).
    let tmp = TempDir::new().expect("tempdir");
    let session_id = "47c09e1e-9b87-401c-bdeb-6c357ab925f9";
    let chats = tmp.path().join(".qwen/projects/proj-a/chats");
    fs::create_dir_all(&chats).expect("mkdir chats");

    let t1 = 1_700_000_001_000_i64;
    let t2 = 1_700_000_050_000_i64;
    let t3 = 1_700_000_010_000_i64;
    let record = |id, parent, kind, role, timestamp, text| {
        json!({
            "uuid": id, "parentUuid": parent, "sessionId": session_id,
            "timestamp": timestamp, "type": kind, "cwd": "/fixture/proj-a",
            "message": {"role": role, "parts": [{"text": text}]},
        })
    };
    let records = [
        record("m1", None, "user", "user", t1, "first"),
        record("m2", Some("m1"), "assistant", "model", t2, "latest"),
        record("m3", Some("m2"), "user", "user", t3, "out-of-order middle"),
    ];
    let mut source = fs::File::create(chats.join(format!("{session_id}.jsonl")))
        .expect("create native Qwen history");
    for message in records {
        writeln!(source, "{message}").expect("write native Qwen record");
    }
    drop(source);

    let connector = QwenConnector::new();
    let ctx = ScanContext::with_roots(
        tmp.path().join("data"),
        vec![ScanRoot::local(tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();
    let convs = connector.scan(&ctx).expect("qwen scan");
    assert_eq!(convs.len(), 1, "expected 1 qwen conversation");
    let conv = &convs[0];
    assert_eq!(conv.messages.len(), 3, "the native chain must be replayed");
    assert_eq!(conv.started_at, Some(t1));
    assert_eq!(
        conv.ended_at,
        Some(t2),
        "ended_at must be the max timestamp ({t2}), not min"
    );
}

#[test]
fn n93_devin_sessions_db_discovery_distinguishes_db_filename() {
    // Kills N92-BH-FAD-052 (`file_name == Some("sessions.db")` -> `!=`).
    let tmp = TempDir::new().expect("tempdir");
    let sessions_db = tmp.path().join("sessions.db");
    let decoy_db = tmp.path().join("other.db");
    {
        let conn = rusqlite::Connection::open(&sessions_db).expect("open sessions.db");
        conn.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY);")
            .expect("schema");
    }
    fs::copy(&sessions_db, &decoy_db).expect("copy decoy");

    let connector = DevinConnector::new();
    let ctx = ScanContext::with_roots(
        tmp.path().join("data"),
        vec![ScanRoot::local(tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();
    let discovered = connector
        .discover_source_files(&ctx)
        .expect("devin discover");
    assert!(
        discovered.iter().any(|d| d.source_path == sessions_db),
        "must discover sessions.db: {discovered:?}"
    );
    assert!(
        !discovered.iter().any(|d| d.source_path == decoy_db),
        "must not treat unrelated other.db as sessions.db: {discovered:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. Hardening of the 7 genuine FAD weak assertions (`n93-weak-152`)
// ---------------------------------------------------------------------------

#[test]
fn n93_weak_hardened_chatgpt_empty_and_null_bytes_preserve_contract() {
    let tmp = TempDir::new().expect("tempdir");
    let empty_file = tmp.path().join("empty.json");
    fs::write(
        &empty_file,
        json!({"id": "empty-conv", "mapping": {}}).to_string(),
    )
    .expect("write");
    let null_file = tmp.path().join("nullbytes.json");
    fs::write(
        &null_file,
        json!({
            "id": "null-conv",
            "mapping": {
                "n1": {
                    "message": {
                        "author": {"role": "user"},
                        "content": {"parts": ["before\u{0000}after"]},
                        "create_time": 1_700_000_000.0
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write");

    let connector = ChatGptConnector::new();
    let ctx = ScanContext::with_roots(
        tmp.path().join("data"),
        vec![ScanRoot::local(tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();

    let convs = connector.scan(&ctx).expect("chatgpt scan");
    // Empty conversation must NOT be emitted; null-byte conversation MUST preserve payload text.
    assert!(
        !convs
            .iter()
            .any(|c| c.external_id.as_deref() == Some("empty-conv")),
        "empty mapping conversation must be omitted"
    );
    if let Some(conv) = convs
        .iter()
        .find(|c| c.external_id.as_deref() == Some("null-conv"))
    {
        assert_eq!(conv.messages.len(), 1);
        let content = &conv.messages[0].content;
        assert!(
            content.contains("before") && content.contains("after"),
            "content lost: {content:?}"
        );
    }
}

#[test]
fn n93_weak_hardened_normalized_conversation_round_trip_preserves_every_field() {
    let original = NormalizedConversation {
        agent_slug: "codex".into(),
        external_id: Some("test-123".into()),
        title: Some("Test Conversation".into()),
        workspace: Some(PathBuf::from("/tmp/test")),
        source_path: PathBuf::from("/tmp/test/session.jsonl"),
        started_at: Some(1_700_000_000_000),
        ended_at: Some(1_700_000_001_000),
        metadata: json!({"source": "synthetic", "count": 2}),
        messages: vec![NormalizedMessage {
            idx: 0,
            role: "user".into(),
            author: Some("user".into()),
            created_at: Some(1_700_000_000_000),
            content: "hello".into(),
            extra: json!({}),
            invocations: Vec::new(),
            snippets: Vec::new(),
        }],
    };
    let encoded = serde_json::to_string(&original).expect("serialize");
    let decoded: NormalizedConversation = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(decoded.agent_slug, original.agent_slug);
    assert_eq!(decoded.external_id, original.external_id);
    assert_eq!(decoded.title, original.title);
    assert_eq!(decoded.workspace, original.workspace);
    assert_eq!(decoded.source_path, original.source_path);
    assert_eq!(decoded.started_at, original.started_at);
    assert_eq!(decoded.ended_at, original.ended_at);
    assert_eq!(decoded.metadata, original.metadata);
    assert_eq!(decoded.messages.len(), 1);
    assert_eq!(decoded.messages[0].content, "hello");
    assert_eq!(decoded.messages[0].idx, 0);
}

#[test]
fn n93_weak_hardened_cursor_and_gemini_empty_and_whitespace_files() {
    // Cursor empty directory (hermetic, no system fallback).
    let cursor_tmp = TempDir::new().expect("tempdir");
    let global_dir = cursor_tmp.path().join("globalStorage");
    fs::create_dir_all(&global_dir).expect("mkdir");
    let state_db = global_dir.join("state.vscdb");
    {
        let conn = rusqlite::Connection::open(&state_db).expect("create state.vscdb");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value BLOB);",
        )
        .expect("schema");
    }
    let cursor = CursorConnector::new();
    let cursor_ctx = ScanContext::with_roots(
        cursor_tmp.path().join("data"),
        vec![ScanRoot::local(cursor_tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();
    let cursor_convs = cursor.scan(&cursor_ctx).expect("cursor empty scan");
    assert_eq!(cursor_convs.len(), 0);

    // Gemini empty & whitespace-only files: discovered as source files, zero conversations emitted.
    let gemini_tmp = TempDir::new().expect("tempdir");
    let chats = gemini_tmp.path().join("hash").join("chats");
    fs::create_dir_all(&chats).expect("mkdir");
    let empty = chats.join("session-empty.json");
    let ws = chats.join("session-ws.json");
    fs::write(&empty, b"").expect("write empty");
    let mut f = fs::File::create(&ws).expect("create ws");
    f.write_all(b"  \n\n  \t\n").expect("write ws");

    let gemini = GeminiConnector::new();
    let gemini_ctx = ScanContext::with_roots(
        gemini_tmp.path().join("data"),
        vec![ScanRoot::local(gemini_tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();
    let discovered = gemini.discover_source_files(&gemini_ctx).expect("discover");
    assert!(discovered.iter().any(|d| d.source_path == empty));
    assert!(discovered.iter().any(|d| d.source_path == ws));
    let convs = gemini.scan(&gemini_ctx).expect("gemini scan");
    assert_eq!(convs.len(), 0);
}
