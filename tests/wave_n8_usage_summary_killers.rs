#![cfg(feature = "connectors")]

use franken_agent_detection::connectors::usage_summary::{
    TokenTotals, TokenUsageOverflow, summarize_conversation_usage,
};
use franken_agent_detection::types::{NormalizedConversation, NormalizedMessage};
use serde_json::json;
use std::path::PathBuf;

fn make_msg(idx: i64, role: &str, content: &str, extra: serde_json::Value) -> NormalizedMessage {
    NormalizedMessage {
        idx,
        role: role.to_string(),
        author: None,
        created_at: None,
        content: content.to_string(),
        extra,
        invocations: Vec::new(),
        snippets: Vec::new(),
    }
}

fn make_conv(agent_slug: &str, messages: Vec<NormalizedMessage>) -> NormalizedConversation {
    NormalizedConversation {
        agent_slug: agent_slug.to_string(),
        external_id: Some("conv-n8".to_string()),
        title: None,
        workspace: None,
        source_path: PathBuf::from("/tmp/n8_usage.jsonl"),
        started_at: None,
        ended_at: None,
        metadata: json!({}),
        messages,
    }
}

#[test]
fn token_totals_sums_four_additive_buckets_and_detects_overflow() {
    let empty = TokenTotals::default();
    assert_eq!(empty.total_tokens(), Ok(None));

    let zero = TokenTotals {
        input_tokens: Some(0),
        ..Default::default()
    };
    assert_eq!(zero.total_tokens(), Ok(Some(0)));

    let full = TokenTotals {
        input_tokens: Some(11),
        output_tokens: Some(23),
        cache_read_tokens: Some(37),
        cache_creation_tokens: Some(41),
        thinking_tokens: Some(999),
    };
    // Thinking tokens are a subset of output, never added to the 4-bucket sum.
    assert_eq!(full.total_tokens(), Ok(Some(112)));

    let overflow = TokenTotals {
        input_tokens: Some(i64::MAX),
        output_tokens: Some(1),
        ..Default::default()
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
fn summarize_usage_accumulates_multiple_api_messages_and_detects_api_overflow() {
    let conv = make_conv(
        "codex",
        vec![
            make_msg(
                0,
                "assistant",
                "first",
                json!({
                    "cass": {
                        "token_usage": {
                            "input_tokens": 100,
                            "output_tokens": 25,
                            "cache_read_tokens": 10,
                            "cache_creation_tokens": 5,
                            "thinking_tokens": 7,
                            "data_source": "api"
                        }
                    }
                }),
            ),
            make_msg(
                1,
                "assistant",
                "second",
                json!({
                    "cass": {
                        "token_usage": {
                            "input_tokens": 40,
                            "output_tokens": 15,
                            "cache_read_tokens": 3,
                            "cache_creation_tokens": 2,
                            "thinking_tokens": 4,
                            "data_source": "api"
                        }
                    }
                }),
            ),
        ],
    );
    let summary = summarize_conversation_usage(&conv).expect("valid sum");
    assert_eq!(summary.api_records, 2);
    assert_eq!(summary.duplicate_records, 0);
    assert_eq!(summary.estimated_records, 0);
    assert_eq!(summary.suppressed_records, 0);
    assert_eq!(summary.unmeasured_records, 0);
    // Codex normalizes input_tokens by subtracting cache_read + cache_creation: (100-15) + (40-5) = 120.
    assert_eq!(summary.api.input_tokens, Some(120));
    assert_eq!(summary.api.output_tokens, Some(40));
    assert_eq!(summary.api.cache_read_tokens, Some(13));
    assert_eq!(summary.api.cache_creation_tokens, Some(7));
    assert_eq!(summary.api.thinking_tokens, Some(11));
    assert_eq!(summary.api.total_tokens(), Ok(Some(180)));

    let overflow_conv = make_conv(
        "codex",
        vec![
            make_msg(
                0,
                "assistant",
                "a",
                json!({"cass": {"token_usage": {"input_tokens": i64::MAX, "data_source": "api"}}}),
            ),
            make_msg(
                1,
                "assistant",
                "b",
                json!({"cass": {"token_usage": {"input_tokens": 1, "data_source": "api"}}}),
            ),
        ],
    );
    assert_eq!(
        summarize_conversation_usage(&overflow_conv),
        Err(TokenUsageOverflow {
            scope: "api",
            field: "input_tokens",
        })
    );
}

#[test]
fn summarize_usage_partitions_claude_duplicates_estimated_and_unmeasured() {
    let conv = make_conv(
        "claude_code",
        vec![
            // Block 0: assistant reply key with no usage yet (precedes block 1 carrying counters)
            make_msg(
                0,
                "assistant",
                "thinking...",
                json!({
                    "message": {"id": "msg_1"},
                    "requestId": "req_1"
                }),
            ),
            // Block 1: same reply key with API usage
            make_msg(
                1,
                "assistant",
                "answer",
                json!({
                    "message": {
                        "id": "msg_1",
                        "usage": {
                            "input_tokens": 50,
                            "output_tokens": 12,
                            "cache_read_input_tokens": 8,
                            "cache_creation_input_tokens": 4
                        }
                    },
                    "requestId": "req_1"
                }),
            ),
            // Block 2: third block of same reply -> duplicate
            make_msg(
                2,
                "assistant",
                "tail",
                json!({
                    "message": {"id": "msg_1"},
                    "requestId": "req_1"
                }),
            ),
            // User message with same IDs must not be collapsed into assistant reply; content yields estimate
            make_msg(
                3,
                "user",
                "hello there world from user prompt",
                json!({
                    "message": {"id": "msg_1"},
                    "requestId": "req_1"
                }),
            ),
            // Unmeasured empty message
            make_msg(4, "assistant", "", json!({})),
        ],
    );

    let summary = summarize_conversation_usage(&conv).expect("summary ok");
    assert_eq!(summary.api_records, 1, "one deduplicated Claude reply");
    assert_eq!(summary.duplicate_records, 2, "two duplicate blocks of msg_1");
    assert_eq!(summary.estimated_records, 1, "one content-estimated user message");
    assert_eq!(summary.unmeasured_records, 1, "one unmeasured empty message");
    assert_eq!(
        summary.api_records
            + summary.duplicate_records
            + summary.suppressed_records
            + summary.estimated_records
            + summary.unmeasured_records,
        conv.messages.len(),
        "five record counts must partition input messages"
    );
    assert_eq!(summary.api.input_tokens, Some(50));
    assert_eq!(summary.api.output_tokens, Some(12));
    assert_eq!(summary.api.cache_read_tokens, Some(8));
    assert_eq!(summary.api.cache_creation_tokens, Some(4));
    assert!(summary.estimated.input_tokens.unwrap_or(0) > 0);
}

#[test]
fn summarize_usage_counts_each_individual_token_bucket_as_measured() {
    for field in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_creation_tokens",
        "thinking_tokens",
    ] {
        let mut usage_obj = serde_json::Map::new();
        usage_obj.insert(field.to_string(), json!(17));
        usage_obj.insert("data_source".to_string(), json!("api"));
        let conv = make_conv(
            "codex",
            vec![make_msg(
                0,
                "assistant",
                "",
                json!({"cass": {"token_usage": usage_obj}}),
            )],
        );
        let summary = summarize_conversation_usage(&conv).expect("ok");
        assert_eq!(
            summary.api_records, 1,
            "single field {field} must count as measured API record"
        );
        assert_eq!(summary.unmeasured_records, 0);
    }
}

