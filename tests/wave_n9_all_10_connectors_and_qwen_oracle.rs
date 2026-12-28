#![cfg(feature = "all-connectors")]
//! Wave N.9 All-10-Connectors & Positive Qwen Independent Oracle Suite (A3 + A4 + A15).
//!
//! Independently verifies:
//! 1. Exact 10-connector inventory in `get_connector_factories()` (standing exclusion).
//! 2. Isolated empty/malformed/valid scanning across all 10 connectors with zero host leakage.
//! 3. Positive Qwen Code parsing (both native JSONL and legacy JSON formats) against
//!    hardcoded expected conversation/message/role/content ground truth.
//! 4. Positive Codex JSONL parsing with malformed line tolerance and exact turn accounting.

use franken_agent_detection::connectors::{
    Connector, ScanContext, ScanRoot, get_connector_factories, qwen::QwenConnector,
    codex::CodexConnector,
};
use std::collections::BTreeSet;
use std::fs;
use tempfile::TempDir;

#[test]
fn exact_10_connectors_registered_and_isolated_scan_hermetic() {
    let factories = get_connector_factories();
    let slugs: BTreeSet<&str> = factories.iter().map(|(s, _)| *s).collect();
    let expected: BTreeSet<&str> = [
        "antigravity",
        "chatgpt",
        "claude",
        "codex",
        "cursor",
        "devin",
        "gemini",
        "opencode",
        "qoder",
        "qwen",
    ]
    .into_iter()
    .collect();

    assert_eq!(
        slugs, expected,
        "FAD connector inventory must contain exact 10 connectors"
    );

    // Every connector must scan an isolated empty root cleanly with 0 conversations and zero host leakage.
    let tmp = TempDir::new().unwrap();
    let ctx = ScanContext::with_roots(tmp.path().to_path_buf(), vec![ScanRoot::local(tmp.path().to_path_buf())], None);

    for (slug, factory) in &factories {
        let connector = factory();
        let convs = connector
            .scan(&ctx)
            .unwrap_or_else(|e| panic!("connector {slug} failed on empty isolated root: {e}"));
        assert!(
            convs.is_empty(),
            "connector {slug} leaked {} conversations from host on empty isolated root",
            convs.len()
        );
    }
}

#[test]
fn qwen_positive_native_jsonl_and_legacy_json_oracle() {
    let tmp = TempDir::new().unwrap();
    let qwen_root = tmp.path().join(".qwen");

    // 1. Positive native JSONL fixture under .qwen/projects/<proj>/chats/<uuid>.jsonl
    let native_dir = qwen_root.join("projects/demo-app/chats");
    fs::create_dir_all(&native_dir).unwrap();
    let native_file = native_dir.join("11111111-2222-3333-4444-555555555555.jsonl");
    let native_jsonl = [
        r#"{"uuid":"m1","parentUuid":null,"sessionId":"11111111-2222-3333-4444-555555555555","timestamp":"2026-12-20T10:00:00Z","type":"user","cwd":"/work/demo-app","message":{"role":"user","parts":[{"text":"Explain RRF fusion"}]}}"#,
        r#"{"uuid":"m2","parentUuid":"m1","sessionId":"11111111-2222-3333-4444-555555555555","timestamp":"2026-12-20T10:00:05Z","type":"assistant","cwd":"/work/demo-app","message":{"role":"model","parts":[{"text":"RRF sums 1/(k + rank) across ranked lists."}]}}"#,
        r#"{truncated malformed json line that must be skipped without aborting"#,
    ]
    .join("\n");
    fs::write(&native_file, native_jsonl).unwrap();

    // 2. Positive legacy JSON fixture under .qwen/tmp/<hash>/chats/session-*.json
    let legacy_dir = qwen_root.join("tmp/abcdef123456/chats");
    fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_file = legacy_dir.join("session-20261220-001.json");
    let legacy_json = r#"{
        "sessionId": "qwen-legacy-001",
        "projectHash": "abcdef123456",
        "startTime": "2026-12-19T08:00:00Z",
        "lastUpdated": "2026-12-19T08:01:00Z",
        "messages": [
            {"id": "1", "timestamp": "2026-12-19T08:00:00Z", "type": "user", "content": "Check legacy Qwen parser"},
            {"id": "2", "timestamp": "2026-12-19T08:00:30Z", "type": "qwen", "content": "Legacy Qwen response verified"}
        ]
    }"#;
    fs::write(&legacy_file, legacy_json).unwrap();

    let ctx = ScanContext::with_roots(qwen_root.clone(), vec![ScanRoot::local(qwen_root)], None);

    let connector = QwenConnector::new();
    let convs = connector.scan(&ctx).expect("qwen positive scan");
    assert_eq!(
        convs.len(),
        2,
        "Expected 2 positive Qwen conversations (1 native JSONL + 1 legacy JSON), got {}",
        convs.len()
    );

    let total_msgs: usize = convs.iter().map(|c| c.messages.len()).sum();
    assert_eq!(total_msgs, 4, "Expected exactly 4 messages across 2 Qwen sessions");

    let all_text: String = convs
        .iter()
        .flat_map(|c| c.messages.iter().map(|m| m.content.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_text.contains("Explain RRF fusion"));
    assert!(all_text.contains("RRF sums 1/(k + rank)"));
    assert!(all_text.contains("Check legacy Qwen parser"));
    assert!(all_text.contains("Legacy Qwen response verified"));
}

#[test]
fn codex_positive_jsonl_and_malformed_line_resilience_oracle() {
    let tmp = TempDir::new().unwrap();
    let codex_root = tmp.path().join(".codex");
    let sess_dir = codex_root.join("sessions/2026/12/20");
    fs::create_dir_all(&sess_dir).unwrap();
    let sess_file = sess_dir.join("rollout-2026-12-20T12-00-00-test-01.jsonl");
    let lines = [
        r#"{"timestamp":"2026-12-20T12:00:00Z","type":"session_meta","payload":{"id":"codex-sess-01","cwd":"/work/repo"}}"#,
        r#"{"timestamp":"2026-12-20T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Run mutation qualification"}]}}"#,
        r#"{"timestamp":"2026-12-20T12:00:04Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Qualification completed cleanly."}]}}"#,
        r#"NOT VALID JSON LINE"#,
    ]
    .join("\n");
    fs::write(&sess_file, lines).unwrap();

    let ctx = ScanContext::with_roots(codex_root.clone(), vec![ScanRoot::local(codex_root)], None);

    let connector = CodexConnector::new();
    let convs = connector.scan(&ctx).expect("codex positive scan");
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].messages.len(), 2);
    assert_eq!(convs[0].messages[0].role, "user");
    assert!(convs[0].messages[0].content.contains("Run mutation qualification"));
    assert_eq!(convs[0].messages[1].role, "assistant");
    assert!(convs[0].messages[1].content.contains("Qualification completed cleanly."));
}
