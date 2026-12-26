//! Conversation accounting must preserve usage quality and native reply identity.
#![cfg(feature = "connectors")]

use franken_agent_detection::{
    NormalizedConversation, NormalizedMessage, TokenTotals, summarize_conversation_usage,
};
use serde_json::{Value, json};

fn msg(role: &str, content: &str, extra: Value) -> NormalizedMessage {
    NormalizedMessage {
        idx: 0,
        role: role.into(),
        author: None,
        created_at: None,
        content: content.into(),
        extra,
        snippets: Vec::new(),
        invocations: Vec::new(),
    }
}

fn conv(slug: &str, messages: Vec<NormalizedMessage>) -> NormalizedConversation {
    NormalizedConversation {
        agent_slug: slug.into(),
        external_id: Some("accounting-test".into()),
        title: None,
        workspace: None,
        source_path: "session.jsonl".into(),
        started_at: None,
        ended_at: None,
        metadata: json!({}),
        messages,
    }
}

fn claude(message_id: &str, request_id: &str, usage: Value) -> Value {
    json!({"message": {"id": message_id, "usage": usage}, "requestId": request_id})
}

fn compact_claude(message_id: &str, request_id: &str, usage: Value) -> Value {
    json!({"cass": {"message_id": message_id, "request_id": request_id, "token_usage": usage}})
}

#[test]
fn claude_aliases_reconcile_raw_and_compact_replies_once() {
    for slug in ["claude", "claude_code", "claude-code"] {
        let rows = vec![
            msg("assistant", "First", claude("m1", "r1", json!({"input_tokens": 100, "output_tokens": 50, "cache_read_input_tokens": 20, "cache_creation_input_tokens": 5}))),
            msg("assistant", "[Tool: Read]", compact_claude("m1", "r1", json!({"input_tokens": 100, "output_tokens": 50, "cache_read_tokens": 20, "cache_creation_tokens": 5}))),
            msg("assistant", "Unmeasured sibling", claude("m1", "r1", json!({}))),
            msg("assistant", "Other request", claude("m1", "r2", json!({"input_tokens": 1, "output_tokens": 2}))),
        ];
        let summary = summarize_conversation_usage(&conv(slug, rows)).unwrap();
        assert_eq!(summary.api.input_tokens, Some(101), "{slug}");
        assert_eq!(summary.api.output_tokens, Some(52), "{slug}");
        assert_eq!(summary.api.cache_read_tokens, Some(20), "{slug}");
        assert_eq!(summary.api.cache_creation_tokens, Some(5), "{slug}");
        assert_eq!(summary.api.total_tokens().unwrap(), Some(178), "{slug}");
        assert_eq!(summary.api_records, 2, "{slug}");
        assert_eq!(summary.duplicate_records, 2, "{slug}");
    }
}

#[test]
fn flat_snapshot_uses_top_level_id_but_envelope_does_not() {
    let snapshot_rows = vec![
        msg("assistant", "A", json!({"id": "reply-1", "requestId": "req-1", "usage": {"input_tokens": 10}})),
        msg("assistant", "B", json!({"cass": {"message_id": "reply-1", "request_id": "req-1", "token_usage": {"output_tokens": 4}}})),
    ];
    let summary = summarize_conversation_usage(&conv("claude_code", snapshot_rows)).unwrap();
    assert_eq!(summary.api.total_tokens().unwrap(), Some(14));
    assert_eq!(summary.api_records, 1);
    assert_eq!(summary.duplicate_records, 1);

    let envelope_rows = vec![
        msg("assistant", "A", json!({"id": "shared-env", "requestId": "req-1", "message": {"usage": {"input_tokens": 5}}})),
        msg("assistant", "B", json!({"id": "shared-env", "requestId": "req-1", "message": {"usage": {"input_tokens": 7}}})),
    ];
    let env_summary = summarize_conversation_usage(&conv("claude_code", envelope_rows)).unwrap();
    assert_eq!(env_summary.api.input_tokens, Some(12));
    assert_eq!(env_summary.api_records, 2);
    assert_eq!(env_summary.duplicate_records, 0);
}

#[test]
fn overflow_is_reported_and_thinking_is_not_added_twice() {
    let row = msg("assistant", "", claude("m", "r", json!({"input_tokens": i64::MAX, "output_tokens": 1})));
    let summary = summarize_conversation_usage(&conv("claude", vec![row])).unwrap();
    assert_eq!(summary.api.total_tokens().unwrap_err().scope, "total");

    let thinking_only = TokenTotals { thinking_tokens: Some(i64::MAX), ..Default::default() };
    assert_eq!(thinking_only.total_tokens().unwrap(), None);
}
