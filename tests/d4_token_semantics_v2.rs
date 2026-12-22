//! D4 canonical token-semantics v2 acceptance regressions.
//!
//! The `OpenCode` fixture is an anonymized copy of real `opencode.db` rows whose
//! cache reads exceed uncached input and whose reasoning counts exceed visible
//! output. The Codex rollout is the oracle's contrastive shape for the same
//! model usage: `OpenAI` reports inclusive input/output where `OpenCode` reports
//! uncached input and reasoning-exclusive output. Both must canonicalize to
//! exactly the same v2 token representation.

#![cfg(feature = "opencode")]

use std::fs;
use std::path::Path;

use franken_agent_detection::connectors::token_extraction::extract_tokens_for_agent;
use franken_agent_detection::{
    CodexConnector, Connector, ExtractedTokenUsage, OpenCodeConnector, ScanContext, ScanRoot,
    TokenDataSource,
};
use serde_json::Value;
use tempfile::TempDir;

const FIXTURE_DB: &[u8] = include_bytes!("fixtures/d4/opencode_d4_anonymized.db");
const ORACLE_JSON: &str = include_str!("fixtures/d4/d4_token_oracle.json");

fn oracle() -> Value {
    serde_json::from_str(ORACLE_JSON).expect("embedded D4 oracle must parse")
}

fn assert_exact_tokens(usage: &ExtractedTokenUsage, expected: &Value, label: &str) {
    assert_eq!(
        usage.input_tokens,
        expected["input_tokens_uncached"].as_i64(),
        "{label}: uncached input"
    );
    assert_eq!(
        usage.cache_read_tokens,
        expected["cache_read_tokens"].as_i64(),
        "{label}: cache read"
    );
    assert_eq!(
        usage.cache_creation_tokens,
        expected["cache_creation_tokens"].as_i64(),
        "{label}: cache creation"
    );
    assert_eq!(
        usage.output_tokens,
        expected["output_tokens_inclusive"].as_i64(),
        "{label}: inclusive output"
    );
    assert_eq!(
        usage.thinking_tokens,
        expected["thinking_tokens"].as_i64(),
        "{label}: thinking subset"
    );
    assert_eq!(
        usage.total_tokens(),
        expected["total_tokens"].as_i64(),
        "{label}: canonical total"
    );
    assert_eq!(usage.data_source, TokenDataSource::Api, "{label}");
    assert!(usage.has_token_data(), "{label}");
}

fn scan_opencode_fixture(home: &Path) -> Vec<franken_agent_detection::NormalizedConversation> {
    fs::write(home.join("opencode.db"), FIXTURE_DB).expect("write embedded opencode fixture");
    let ctx = ScanContext::with_roots(
        home.to_path_buf(),
        vec![ScanRoot::local(home.to_path_buf())],
        None,
    )
    .without_local_default_stores();
    OpenCodeConnector::new()
        .scan(&ctx)
        .expect("scan embedded opencode fixture")
}

#[test]
fn opencode_real_fixture_rows_match_the_oracle_exactly() {
    let oracle = oracle();
    let temp = TempDir::new().unwrap();
    let conversations = scan_opencode_fixture(temp.path());
    assert_eq!(conversations.len(), 3);

    for session in oracle["opencode_sessions"].as_array().unwrap() {
        let session_id = session["session_id"].as_str().unwrap();
        let conversation = conversations
            .iter()
            .find(|conversation| conversation.external_id.as_deref() == Some(session_id))
            .unwrap_or_else(|| panic!("missing scanned session {session_id}"));
        for message_case in session["messages"].as_array().unwrap() {
            let message_id = message_case["message_id"].as_str().unwrap();
            let message = conversation
                .messages
                .iter()
                .find(|message| {
                    message.extra.get("message_id").and_then(Value::as_str) == Some(message_id)
                })
                .unwrap_or_else(|| panic!("missing scanned message {message_id}"));
            let usage = extract_tokens_for_agent(
                "opencode",
                &message.extra,
                &message.content,
                &message.role,
            );
            assert_exact_tokens(&usage, &message_case["expected_d4_canonical"], message_id);
        }
    }
}

#[test]
fn codex_contrastive_rollout_converges_to_opencode_case_a() {
    let oracle = oracle();
    let codex_case = &oracle["codex_contrast_cases"][0];
    let raw_usage = &codex_case["raw_codex_last_token_usage"];

    let temp = TempDir::new().unwrap();
    let codex_home = temp.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = [
        serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-06-14T02:45:00Z",
            "payload": {"type": "message", "role": "user", "content": "Question"}
        }),
        serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-06-14T02:45:01Z",
            "payload": {"type": "message", "role": "assistant", "content": "Answer"}
        }),
        serde_json::json!({
            "type": "event_msg",
            "timestamp": "2026-06-14T02:45:02Z",
            "payload": {
                "type": "token_count",
                "info": {
                    "last_token_usage": raw_usage,
                    "total_token_usage": {"total_tokens": 12024}
                }
            }
        }),
    ]
    .iter()
    .map(serde_json::Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    fs::write(sessions.join("rollout-d4-contrast.jsonl"), rollout).unwrap();

    let conversations = CodexConnector::new()
        .scan(&ScanContext::local_default(codex_home, None))
        .expect("scan codex contrast rollout");
    assert_eq!(conversations.len(), 1);
    let assistant = conversations[0]
        .messages
        .iter()
        .find(|message| message.role == "assistant")
        .expect("assistant message in contrast rollout");
    let usage =
        extract_tokens_for_agent("codex", &assistant.extra, &assistant.content, "assistant");

    let opencode_case_a = &oracle["opencode_sessions"][0]["messages"][0]["expected_d4_canonical"];
    assert_exact_tokens(&usage, opencode_case_a, "codex contrast");
    assert_exact_tokens(
        &usage,
        &codex_case["expected_d4_canonical"],
        "codex oracle expectation",
    );
}

#[test]
fn reasoning_only_counts_are_api_data_and_are_not_reestimated() {
    for (agent, extra) in [
        (
            "codex",
            serde_json::json!({
                "cass": {"token_usage": {"reasoning_output_tokens": 111, "data_source": "api"}}
            }),
        ),
        (
            "opencode",
            serde_json::json!({
                "tokens": {"reasoning": 111}
            }),
        ),
    ] {
        let usage = extract_tokens_for_agent(agent, &extra, "", "assistant");
        assert_eq!(usage.data_source, TokenDataSource::Api, "{agent}");
        assert_eq!(usage.thinking_tokens, Some(111), "{agent}");
        assert_eq!(usage.output_tokens, Some(111), "{agent}");
        assert_eq!(usage.total_tokens(), Some(111), "{agent}");
        assert!(usage.has_token_data(), "{agent}");
    }
}

#[test]
fn explicit_opencode_total_does_not_reinterpret_uncached_input() {
    let extra = serde_json::json!({
        "tokens": {
            "input": 50,
            "output": 10,
            "reasoning": 5,
            "cache": {"read": 100, "write": 0},
            "total": 165
        }
    });
    let usage = extract_tokens_for_agent("opencode", &extra, "answer", "assistant");
    assert_eq!(usage.input_tokens, Some(50));
    assert_eq!(usage.cache_read_tokens, Some(100));
    assert_eq!(usage.output_tokens, Some(15));
    assert_eq!(usage.thinking_tokens, Some(5));
    assert_eq!(usage.total_tokens(), Some(165));
    assert_eq!(usage.data_source, TokenDataSource::Api);
}
