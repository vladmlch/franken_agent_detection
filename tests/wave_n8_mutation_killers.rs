#![cfg(feature = "connectors")]
//! Wave N.8 permanent mutation-killing behavioral test suite across FAD connectors.

use franken_agent_detection::connectors::{
    antigravity::AntigravityConnector,
    chatgpt::ChatGptConnector,
    claude_code::ClaudeCodeConnector,
    codex::CodexConnector,
    cursor::CursorConnector,
    gemini::GeminiConnector,
    opencode::OpenCodeConnector,
    qoder::QoderConnector,
    qwen::QwenConnector,
};
use franken_agent_detection::{Connector, ScanContext, ScanRoot};
use std::fs;
use std::path::Path;

fn scan_isolated(conn: &dyn Connector, root: &Path) -> Vec<franken_agent_detection::NormalizedConversation> {
    let ctx = ScanContext::with_roots(
        root.to_path_buf(),
        vec![ScanRoot::local(root.to_path_buf())],
        None,
    )
    .without_local_default_stores();
    conn.scan(&ctx).expect("connector scan should succeed")
}

#[test]
fn n8_empty_isolated_roots_return_empty_across_connectors() {
    let tmp = tempfile::tempdir().unwrap();
    let connectors: Vec<Box<dyn Connector>> = vec![
        Box::new(AntigravityConnector::new()),
        Box::new(ChatGptConnector::new()),
        Box::new(ClaudeCodeConnector::new()),
        Box::new(CodexConnector::new()),
        Box::new(CursorConnector::new()),
        Box::new(GeminiConnector::new()),
        Box::new(OpenCodeConnector::new()),
        Box::new(QoderConnector::new()),
        Box::new(QwenConnector::new()),
    ];
    for conn in connectors {
        let convs = scan_isolated(conn.as_ref(), tmp.path());
        assert!(convs.is_empty(), "empty root must yield 0 conversations");
    }
}

#[test]
fn n8_qoder_active_leaf_selects_active_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("projects").join("demo");
    fs::create_dir_all(&proj).unwrap();
    let session = proj.join("sess-branch.jsonl");
    let lines = [
        r#"{"uuid":"u1","parentUuid":null,"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"Root prompt"}}"#,
        r#"{"uuid":"a1","parentUuid":"u1","type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","content":"Dead branch reply"}}"#,
        r#"{"uuid":"a2","parentUuid":"u1","type":"assistant","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":"Active branch reply"}}"#,
    ];
    fs::write(&session, lines.join("
") + "
").unwrap();
    let convs = scan_isolated(&QoderConnector::new(), tmp.path());
    assert_eq!(convs.len(), 1);
    let texts: Vec<&str> = convs[0].messages.iter().map(|m| m.content.as_str()).collect();
    assert!(texts.contains(&"Root prompt"));
    assert!(texts.contains(&"Active branch reply"));
    assert!(!texts.contains(&"Dead branch reply"), "dead branch must be excluded");
}
