//! Empty Claude replies can still carry billable usage and explicit zero corrections.
#![cfg(feature = "connectors")]

use std::fs;

use franken_agent_detection::{
    ClaudeCodeConnector, Connector, ScanContext, ScanRoot, TokenDataSource,
    extract_tokens_for_agent, summarize_conversation_usage,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const MODEL: &str = "claude-sonnet-4-5";
const TIME: i64 = 1_730_000_000_000;

fn reply(id: &str, request: &str, usage: Value, content: Value) -> Value {
    json!({
        "type":"assistant", "sessionId":"session-1", "requestId":request,
        "timestamp":TIME, "cwd":"/project",
        "message":{"id":id, "role":"assistant", "model":MODEL, "usage":usage, "content":content}
    })
}

fn scan_jsonl(records: &[Value]) -> franken_agent_detection::NormalizedConversation {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("session.jsonl");
    let body = records.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
    fs::write(&path, body).unwrap();
    let ctx = ScanContext::with_roots(dir.path().join("state"), vec![ScanRoot::local(path)], None);
    let mut convs = ClaudeCodeConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    convs.remove(0)
}

#[test]
fn empty_and_explicit_zero_claude_replies_keep_usage_only_marker() {
    let rows = [
        reply("aborted", "req-1", json!({"input_tokens": 8, "output_tokens": 0}), json!([])),
        reply("zero", "req-2", json!({"input_tokens": 0, "output_tokens": 0}), json!(" \t ")),
        reply("empty-unmeasured", "req-3", json!({}), json!([])),
    ];
    let conv = scan_jsonl(&rows);
    assert_eq!(conv.messages.len(), 2);
    for msg in &conv.messages {
        assert!(msg.content.is_empty());
        assert_eq!(msg.extra["cass"]["usage_only"], true);
        let tokens = extract_tokens_for_agent("claude_code", &msg.extra, &msg.content, &msg.role);
        assert_eq!(tokens.data_source, TokenDataSource::Api);
    }
    let summary = summarize_conversation_usage(&conv).unwrap();
    assert_eq!(summary.api.input_tokens, Some(8));
    assert_eq!(summary.api.output_tokens, Some(0));
    assert_eq!(summary.api_records, 2);
}

#[test]
fn flat_json_snapshot_retains_usage_only_assistant_replies() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("session.json");
    let doc = json!({
        "sessionId": "session-1",
        "cwd": "/project",
        "messages": [
            {"id": "m1", "role": "assistant", "requestId": "req-1", "timestamp": TIME, "content": [], "usage": {"input_tokens": 5, "output_tokens": 2}},
            {"id": "m2", "role": "assistant", "requestId": "req-2", "timestamp": TIME, "content": [], "usage": {}}
        ]
    });
    fs::write(&path, doc.to_string()).unwrap();
    let ctx = ScanContext::with_roots(dir.path().join("state"), vec![ScanRoot::local(path)], None);
    let mut convs = ClaudeCodeConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].messages.len(), 1);
    assert_eq!(convs[0].messages[0].extra["cass"]["usage_only"], true);
}
