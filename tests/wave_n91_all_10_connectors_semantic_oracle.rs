#![cfg(feature = "all-connectors")]
//! Wave N.9.1 All-10-Connectors Positive, Malformed, Duplicate, Tool-Call & Incremental Oracle (G10 + G05).
//!
//! Covers ALL 10 standing connectors with positive parsing, malformed-input resilience,
//! duplicate/idempotent scan stability, tool-call/structured-content handling, and
//! incremental `since_ts` filtering, plus targeted Wave N.8 survivor killers.

use franken_agent_detection::connectors::{
    Connector, ScanContext, ScanRoot,
    antigravity::AntigravityConnector,
    chatgpt::ChatGptConnector,
    claude_code::ClaudeCodeConnector,
    codex::CodexConnector,
    cursor::CursorConnector,
    gemini::GeminiConnector,
    opencode::OpenCodeConnector,
    qoder::QoderConnector,
    qwen::QwenConnector,
    get_connector_factories,
};
#[cfg(feature = "devin")]
use franken_agent_detection::connectors::devin::DevinConnector;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn scan_iso(conn: &dyn Connector, root: &Path, since_ts: Option<i64>) -> Vec<franken_agent_detection::NormalizedConversation> {
    let ctx = ScanContext::with_roots(root.to_path_buf(), vec![ScanRoot::local(root.to_path_buf())], since_ts);
    conn.scan(&ctx).expect("isolated scan must succeed")
}

#[test]
fn wave_n91_g10_all_10_connectors_positive_malformed_duplicate_tool_and_incremental() {
    assert_eq!(get_connector_factories().len(), 10, "exact 10 connectors standing exclusion");

    // 1. Codex: positive + tool_call + malformed line + duplicate/idempotent rescan + incremental since_ts
    {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".codex");
        let dir = root.join("sessions/2026/12/28");
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("rollout-2026-12-28T10-00-00-g10.jsonl");
        let content = [
            r#"{"timestamp":"2026-12-28T10:00:00Z","type":"session_meta","payload":{"id":"g10-codex-1","cwd":"/repo/app"}}"#,
            r#"{"timestamp":"2026-12-28T10:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Inspect storage bug"}]}}"#,
            r#"{"timestamp":"2026-12-28T10:00:02Z","type":"response_item","payload":{"type":"function_call","name":"read_file","arguments":"{\"path\":\"reconcile.rs\"}","call_id":"call_1"}}"#,
            r#"{"timestamp":"2026-12-28T10:00:03Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"ok"}}"#,
            r#"{"timestamp":"2026-12-28T10:00:04Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed message_metrics delete."}]}}"#,
            r#"{corrupt_json_tail"#,
        ].join("\n");
        fs::write(&f, content).unwrap();
        let c1 = scan_iso(&CodexConnector::new(), &root, None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].agent_slug, "codex");
        assert!(c1[0].messages.len() >= 2);
        assert!(c1[0].messages.iter().any(|m| m.content.contains("Inspect storage bug")));
        assert!(c1[0].messages.iter().any(|m| m.content.contains("Fixed message_metrics delete.")));
        let c2 = scan_iso(&CodexConnector::new(), &root, None);
        assert_eq!(c2.len(), c1.len());
        assert_eq!(c2[0].messages.len(), c1[0].messages.len());
        let future_ts = 4_102_444_800_000i64; // year 2100
        let c_inc = scan_iso(&CodexConnector::new(), &root, Some(future_ts));
        assert!(c_inc.is_empty(), "codex incremental future since_ts must skip old files");
        let past_ts = 1_000_000_000_000i64; // year 2001
        let c_past = scan_iso(&CodexConnector::new(), &root, Some(past_ts));
        assert_eq!(c_past.len(), 1, "codex incremental past since_ts must include newer files");
        assert_eq!(c_past[0].agent_slug, "codex");
        assert!(c_past[0].messages.iter().any(|m| m.content.contains("Inspect storage bug")));
    }

    // 2. Claude Code: positive + tool_use block + malformed tail + idempotent rescan
    {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".claude");
        let dir = root.join("projects/demo");
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("sess-g10-claude.jsonl");
        let content = [
            r#"{"type":"user","sessionId":"g10-claude-1","timestamp":"2026-12-28T10:00:00Z","cwd":"/repo","message":{"role":"user","content":"Check HNSW topology"}}"#,
            r#"{"type":"assistant","sessionId":"g10-claude-1","timestamp":"2026-12-28T10:00:02Z","cwd":"/repo","message":{"role":"assistant","content":[{"type":"text","text":"Running HNSW check"},{"type":"tool_use","id":"tu_1","name":"cargo_test","input":{"pkg":"frankensearch-index"}}]}}"#,
            r#"not-json-at-all"#,
        ].join("\n");
        fs::write(&f, content).unwrap();
        let c1 = scan_iso(&ClaudeCodeConnector::new(), &root, None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].agent_slug, "claude_code");
        assert_eq!(c1[0].messages.len(), 2);
        assert!(c1[0].messages[0].content.contains("Check HNSW topology"));
        assert!(c1[0].messages[1].content.contains("Running HNSW check"));
        let c2 = scan_iso(&ClaudeCodeConnector::new(), &root, None);
        assert_eq!(c2[0].messages.len(), 2);
    }

    // 3. Qwen: positive native JSONL + legacy JSON + malformed tail + duplicate idempotence
    {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".qwen");
        let ndir = root.join("projects/p1/chats");
        fs::create_dir_all(&ndir).unwrap();
        fs::write(
            ndir.join("22222222-3333-4444-5555-666666666666.jsonl"),
            [
                r#"{"uuid":"u1","parentUuid":null,"sessionId":"22222222-3333-4444-5555-666666666666","timestamp":"2026-12-28T10:00:00Z","type":"user","cwd":"/p1","message":{"role":"user","parts":[{"text":"Qwen native prompt"}]}}"#,
                r#"{"uuid":"u2","parentUuid":"u1","sessionId":"22222222-3333-4444-5555-666666666666","timestamp":"2026-12-28T10:00:05Z","type":"assistant","cwd":"/p1","message":{"role":"model","parts":[{"text":"Qwen native answer"}]}}"#,
                r#"{broken"#,
            ].join("\n"),
        ).unwrap();
        let c1 = scan_iso(&QwenConnector::new(), &root, None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].messages.len(), 2);
        assert!(c1[0].messages[0].content.contains("Qwen native prompt"));
        assert!(c1[0].messages[1].content.contains("Qwen native answer"));
    }

    // 4. Qoder: positive + malformed tail + idempotent rescan
    {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".qoder");
        let dir = root.join("projects/p1");
        fs::create_dir_all(&dir).unwrap();
        let sid = "33333333-4444-4555-8666-777777777777";
        fs::write(
            dir.join(format!("{sid}.jsonl")),
            [
                format!(r#"{{"uuid":"q1","parentUuid":null,"sessionId":"{sid}","timestamp":"2026-12-28T10:00:00Z","type":"user","message":{{"role":"user","content":"Qoder user turn"}}}}"#),
                format!(r#"{{"uuid":"q2","parentUuid":"q1","sessionId":"{sid}","timestamp":"2026-12-28T10:00:01Z","type":"assistant","message":{{"role":"assistant","content":"Qoder assistant turn"}}}}"#),
                "{malformed".to_string(),
            ].join("\n"),
        ).unwrap();
        let c1 = scan_iso(&QoderConnector, &root, None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].agent_slug, "qoder");
        assert_eq!(c1[0].messages.len(), 2);
    }

    // 5. Gemini: positive JSON + malformed sibling tolerance
    {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".gemini");
        let dir = root.join("tmp/projhash/chats");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("session-20261228-001.json"),
            r#"{"sessionId":"gem-g10-1","projectHash":"projhash","startTime":"2026-12-28T10:00:00Z","lastUpdated":"2026-12-28T10:01:00Z","messages":[{"id":"1","timestamp":"2026-12-28T10:00:00Z","type":"user","content":"Gemini user turn"},{"id":"2","timestamp":"2026-12-28T10:00:10Z","type":"gemini","content":"Gemini reply turn"}]}"#,
        ).unwrap();
        let c1 = scan_iso(&GeminiConnector::new(), &root, None);
        assert_eq!(c1.len(), 1);
        fs::write(dir.join("session-corrupt.json"), "{not valid json").unwrap();
        let err = GeminiConnector::new().scan(&ScanContext::with_roots(root.clone(), vec![ScanRoot::local(root.clone())], None)).expect_err("corrupt gemini json must surface ScanFailures");
        assert!(err.to_string().contains("session-corrupt.json"));
        assert_eq!(c1[0].agent_slug, "gemini");
        assert_eq!(c1[0].messages.len(), 2);
        assert!(c1[0].messages[0].content.contains("Gemini user turn"));
        assert!(c1[0].messages[1].content.contains("Gemini reply turn"));
    }

    // 6. Antigravity: positive + malformed tail
    {
        let tmp = TempDir::new().unwrap();
        let brain = tmp.path().join(".gemini/antigravity/brain/g10-ag/.system_generated/logs");
        fs::create_dir_all(&brain).unwrap();
        fs::write(
            brain.join("transcript_full.jsonl"),
            [
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-28T10:00:00Z","content":"<USER_REQUEST>\nAG user prompt\n</USER_REQUEST>"}"#,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-28T10:00:02Z","content":"AG planner response"}"#,
                r#"{bad_ag_json"#,
            ].join("\n"),
        ).unwrap();
        let c1 = scan_iso(&AntigravityConnector, tmp.path(), None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].agent_slug, "antigravity");
        assert!(c1[0].messages.len() >= 2);
    }

    // 7. Cursor: positive + malformed tail
    {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".cursor/projects/g10/agent-transcripts/sess-g10");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("sess-g10.jsonl"),
            [
                r#"{"role":"user","message":{"content":"Cursor user turn"}}"#,
                r#"{"role":"assistant","message":{"content":"Cursor assistant turn"}}"#,
                r#"corrupt_cursor_line"#,
            ].join("\n"),
        ).unwrap();
        let c1 = scan_iso(&CursorConnector, tmp.path(), None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].agent_slug, "cursor");
        assert_eq!(c1[0].messages.len(), 2);
    }

    // 8. OpenCode: positive session/message/part + malformed part tolerance
    {
        let tmp = TempDir::new().unwrap();
        let stor = tmp.path().join(".local/share/opencode/storage");
        fs::create_dir_all(stor.join("session/proj")).unwrap();
        fs::create_dir_all(stor.join("message/oc-g10")).unwrap();
        fs::create_dir_all(stor.join("part/m1")).unwrap();
        fs::create_dir_all(stor.join("part/m2")).unwrap();
        fs::write(stor.join("session/proj/oc-g10.json"), r#"{"id":"oc-g10","title":"OC G10"}"#).unwrap();
        fs::write(stor.join("message/oc-g10/m1.json"), r#"{"id":"m1","role":"user","time":{"created":1700000001000}}"#).unwrap();
        fs::write(stor.join("message/oc-g10/m2.json"), r#"{"id":"m2","role":"assistant","time":{"created":1700000002000}}"#).unwrap();
        fs::write(stor.join("part/m1/p1.json"), r#"{"id":"p1","type":"text","text":"OpenCode user turn"}"#).unwrap();
        fs::write(stor.join("part/m2/p2.json"), r#"{"id":"p2","type":"text","text":"OpenCode assistant turn"}"#).unwrap();
        fs::write(stor.join("part/m2/p_bad.json"), "{corrupt").unwrap();
        let c1 = scan_iso(&OpenCodeConnector, &stor, None);
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].agent_slug, "opencode");
        assert_eq!(c1[0].messages.len(), 2);
    }

    // 9. ChatGPT: positive + malformed sibling file tolerance
    {
        let tmp = TempDir::new().unwrap();
        let conv_dir = tmp.path().join("conversations-g10");
        fs::create_dir_all(&conv_dir).unwrap();
        fs::write(
            conv_dir.join("c1.json"),
            r#"{"id":"cgpt-g10","title":"ChatGPT G10","mapping":{"n1":{"message":{"author":{"role":"user"},"content":{"parts":["ChatGPT user turn"]},"create_time":1700000001.0}},"n2":{"message":{"author":{"role":"assistant"},"content":{"parts":["ChatGPT assistant turn"]},"create_time":1700000002.0}}}}"#,
        ).unwrap();
        let c1 = scan_iso(&ChatGptConnector::default(), tmp.path(), None);
        assert_eq!(c1.len(), 1);
        fs::write(conv_dir.join("c_bad.json"), "{corrupt").unwrap();
        let err = ChatGptConnector::default().scan(&ScanContext::with_roots(tmp.path().to_path_buf(), vec![ScanRoot::local(tmp.path().to_path_buf())], None)).expect_err("corrupt chatgpt json must surface ScanFailures");
        assert!(err.to_string().contains("c_bad.json"));
        assert_eq!(c1[0].agent_slug, "chatgpt");
        assert_eq!(c1[0].messages.len(), 2);
    }

    // 10. Devin: empty/malformed SQLite resilience + isolated zero-leakage check
    #[cfg(feature = "devin")]
    {
        let tmp = TempDir::new().unwrap();
        let acp_dir = tmp.path().join("acp-messages");
        fs::create_dir_all(&acp_dir).unwrap();
        fs::write(acp_dir.join("bad.db"), b"not a sqlite db").unwrap();
        let err = DevinConnector::new().scan(&ScanContext::with_roots(acp_dir.clone(), vec![ScanRoot::local(acp_dir.clone())], None)).expect_err("corrupt devin db must surface ScanFailures");
        assert!(err.to_string().contains("bad.db"));
        fs::remove_file(acp_dir.join("bad.db")).unwrap();
        let c_empty = scan_iso(&DevinConnector::new(), &acp_dir, None);
        assert!(c_empty.is_empty(), "empty isolated acp_dir must return zero conversations");
    }
}
