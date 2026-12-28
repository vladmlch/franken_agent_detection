#![cfg(feature = "connectors")]
//! Wave N.8 permanent mutation-killing tests for FAD shared infrastructure (usage_summary).

use franken_agent_detection::connectors::usage_summary::{
    summarize_conversation_usage, TokenTotals, TokenUsageOverflow,
};
use franken_agent_detection::{NormalizedConversation, NormalizedMessage};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn n8_token_totals_total_tokens_all_branches_and_overflow() {
    let empty = TokenTotals::default();
    assert_eq!(empty.total_tokens(), Ok(None));

    let thinking_only = TokenTotals {
        thinking_tokens: Some(500),
        ..TokenTotals::default()
    };
    assert_eq!(thinking_only.total_tokens(), Ok(None));

    let zero = TokenTotals {
        input_tokens: Some(0),
        ..TokenTotals::default()
    };
    assert_eq!(zero.total_tokens(), Ok(Some(0)));

    let mixed = TokenTotals {
        input_tokens: Some(100),
        output_tokens: Some(50),
        cache_read_tokens: Some(25),
        cache_creation_tokens: Some(10),
        thinking_tokens: Some(999),
    };
    assert_eq!(mixed.total_tokens(), Ok(Some(185)));

    let adjusted = TokenTotals {
        input_tokens: Some(100),
        output_tokens: Some(-30),
        ..TokenTotals::default()
    };
    assert_eq!(adjusted.total_tokens(), Ok(Some(70)));

    let overflow = TokenTotals {
        input_tokens: Some(i64::MAX),
        output_tokens: Some(1),
        ..TokenTotals::default()
    };
    assert_eq!(
        overflow.total_tokens(),
        Err(TokenUsageOverflow {
            scope: "total",
            field: "tokens",
        })
    );
}

#[test]
fn n8_summarize_conversation_usage_accumulates_and_reconciles_claude_replies() {
    let make_msg = |idx: i64, role: &str, extra: serde_json::Value| NormalizedMessage {
        idx,
        role: role.to_string(),
        author: Some(role.to_string()),
        created_at: Some(1_700_000_000_000 + idx * 1000),
        content: format!("msg {idx}"),
        extra,
        invocations: vec![],
        snippets: vec![],
    };

    let conv = NormalizedConversation {
        agent_slug: "claude_code".to_string(),
        external_id: Some("sess-usage-1".to_string()),
        title: Some("Usage test".to_string()),
        workspace: None,
        source_path: PathBuf::from("/tmp/sess-usage-1.jsonl"),
        started_at: Some(1_700_000_000_000),
        ended_at: Some(1_700_000_003_000),
        metadata: json!({}),
        messages: vec![
            make_msg(0, "user", json!({})),
            make_msg(
                1,
                "assistant",
                json!({
                    "requestId": "req-1",
                    "message": {
                        "id": "msg-1",
                        "model": "claude-opus-4-6",
                        "usage": {
                            "input_tokens": 120,
                            "output_tokens": 45,
                            "cache_read_input_tokens": 30,
                            "cache_creation_input_tokens": 10
                        }
                    }
                }),
            ),
            // Duplicate Claude content block for same (requestId, message.id): updates output_tokens without double-counting input_tokens
            make_msg(
                2,
                "assistant",
                json!({
                    "requestId": "req-1",
                    "message": {
                        "id": "msg-1",
                        "model": "claude-opus-4-6",
                        "usage": {
                            "input_tokens": 120,
                            "output_tokens": 60,
                            "cache_read_input_tokens": 30,
                            "cache_creation_input_tokens": 10
                        }
                    }
                }),
            ),
            make_msg(
                3,
                "assistant",
                json!({
                    "requestId": "req-2",
                    "message": {
                        "id": "msg-2",
                        "model": "claude-opus-4-6",
                        "usage": {
                            "input_tokens": 80,
                            "output_tokens": 40,
                            "cache_read_input_tokens": 10,
                            "cache_creation_input_tokens": 5
                        }
                    }
                }),
            ),
        ],
    };

    let summary = summarize_conversation_usage(&conv).expect("usage summary should succeed");
    assert_eq!(summary.api.input_tokens, Some(200));
    assert_eq!(summary.api.output_tokens, Some(100));
    assert_eq!(summary.api.cache_read_tokens, Some(40));
    assert_eq!(summary.api.cache_creation_tokens, Some(15));
    assert_eq!(summary.api.total_tokens(), Ok(Some(355)));
    assert_eq!(summary.api_records, 2);
}
