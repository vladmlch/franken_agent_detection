//! Native producer contracts for Codex paginated history (`item_completed`)
//! and per-response `token_usage_record` accounting.
#![cfg(feature = "connectors")]

use std::fs;
use std::io::Write;

use franken_agent_detection::{
    CodexConnector, Connector, NormalizedConversation, ScanContext, ScanRoot, TokenDataSource,
    extract_codex_tokens, extract_tokens_for_agent,
};
use serde_json::{Value, json};

const THREAD: &str = "01980000-0000-7000-8000-000000000001";
const COMPLETED: i64 = 1_766_000_002_000;

fn session() -> Value {
    json!({"type":"session_meta","payload":{
        "id":THREAD,"cwd":"/project","model_provider":"openai","history_mode":"paginated"
    }})
}

fn turn(id: &str) -> Value {
    json!({"type":"turn_context","payload":{"turn_id":id,"model":"gpt-5.3"}})
}

fn completed(turn: &str, item: Value) -> Value {
    json!({"type":"event_msg","timestamp":"2025-12-18T11:33:22Z","payload":{
        "type":"item_completed","thread_id":THREAD,"turn_id":turn,"item":item,
        "started_at_ms":COMPLETED-1_000,"completed_at_ms":COMPLETED
    }})
}

fn response(payload: Value) -> Value {
    json!({"type":"response_item","timestamp":"2025-12-18T11:33:22Z","payload":payload})
}

fn usage(turn: &str, response_id: &str, output: i64) -> Value {
    json!({"type":"token_usage_record","payload":{
        "thread_id":THREAD,"turn_id":turn,"session_id":"session","root_turn_id":turn,
        "response_id":response_id,"model":"gpt-5.3",
        "usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":output,"reasoning_output_tokens":2,"total_tokens":100+output},
        "turn_token_usage":{"input_tokens":9900,"output_tokens":9900},
        "thread_token_usage":{"input_tokens":99999,"output_tokens":99999}
    }})
}

fn scan(records: &[Value]) -> NormalizedConversation {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("rollout-native.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    for row in records {
        writeln!(file, "{row}").unwrap();
    }
    drop(file);
    let ctx = ScanContext::with_roots(tmp.path().join("cass"), vec![ScanRoot::local(path)], None);
    let mut conversations = CodexConnector::new().scan(&ctx).unwrap();
    assert_eq!(conversations.len(), 1);
    conversations.remove(0)
}

#[test]
fn native_paginated_history_imports_completed_items_and_response_usage() {
    let rows = vec![
        session(),
        turn("turn-a"),
        completed("turn-a", json!({"type":"UserMessage","id":"user-a","content":[{"type":"text","text":"Inspect checkout"}]})),
        completed("turn-a", json!({"type":"Reasoning","id":"reason-a","summary_text":["Checking"],"raw_content":["Files"],"encrypted_content":"OPAQUE_REASONING"})),
        completed("turn-a", json!({"type":"Plan","id":"plan-a","text":"Run tests"})),
        completed("turn-a", json!({"type":"CommandExecution","id":"call-a","command":["sh","-c","echo hi"],"cwd":"/project","source":"agent","status":"completed","aggregated_output":"hi","exit_code":0})),
        usage("turn-a", "resp-a", 9),
        completed("turn-a", json!({"type":"AgentMessage","id":"msg-a","phase":"final_answer","content":[{"type":"Text","text":"Done"}]})),
        usage("turn-a", "resp-b", 11),
    ];
    let conversation = scan(&rows);
    let messages = &conversation.messages;
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[1].author.as_deref(), Some("reasoning"));
    assert_eq!(messages[2].content, "Run tests");
    assert_eq!(messages[3].invocations[0].call_id.as_deref(), Some("call-a"));
    assert_eq!(messages[4].extra["cass"]["call_id"], "call-a");
    assert_eq!(messages[5].content, "Done");
    assert!(messages.iter().all(|m| !m.content.contains("OPAQUE_")));

    let extracted: Vec<_> = messages
        .iter()
        .map(|m| extract_tokens_for_agent("codex", &m.extra, &m.content, &m.role))
        .collect();
    let api: Vec<_> = extracted
        .iter()
        .filter(|u| u.data_source == TokenDataSource::Api)
        .collect();
    assert_eq!(api.len(), 2);
    assert_eq!(api.iter().map(|u| u.output_tokens.unwrap()).sum::<i64>(), 20);
    assert!(api.iter().all(|u| u.input_tokens == Some(60) && u.cache_read_tokens == Some(40)));
}

#[test]
fn raw_and_completed_tool_projections_coalesce_in_both_orders() {
    let raw_call = response(json!({"type":"function_call","id":"fc-a","call_id":"call-a","name":"functions.exec_command","arguments":"{\"cmd\":\"echo hi\"}"}));
    let raw_result = response(json!({"type":"function_call_output","id":"output-a","call_id":"call-a","output":"hi"}));
    let native = completed("turn-a", json!({"type":"CommandExecution","id":"call-a","command":["sh","-c","echo hi"],"cwd":"/project","source":"agent","status":"completed","aggregated_output":"hi","exit_code":0}));
    for raw_first in [false, true] {
        let mut rows = vec![session(), turn("turn-a")];
        if raw_first {
            rows.extend([raw_call.clone(), raw_result.clone(), native.clone()]);
        } else {
            rows.extend([native.clone(), raw_call.clone(), raw_result.clone()]);
        }
        let conversation = scan(&rows);
        assert_eq!(conversation.messages.len(), 2);
        assert_eq!(conversation.messages[0].invocations[0].name, "functions.exec_command");
        assert_eq!(conversation.messages[1].role, "tool");
    }
}

#[test]
fn native_token_usage_record_extracts_directly_without_cumulative_totals() {
    let rec = json!({"type":"token_usage_record","payload":{
        "thread_id":"t","turn_id":"u","response_id":"r","model":"gpt-5.4",
        "usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":50,"output_tokens":10,"reasoning_output_tokens":5},
        "turn_token_usage":{"input_tokens":9000,"output_tokens":8000}
    }});
    let parsed = extract_codex_tokens(&rec);
    assert_eq!(parsed.data_source, TokenDataSource::Api);
    assert_eq!(parsed.model_name.as_deref(), Some("gpt-5.4"));
    assert_eq!(parsed.input_tokens, Some(10));
    assert_eq!(parsed.cache_read_tokens, Some(40));
    assert_eq!(parsed.cache_creation_tokens, Some(50));
    assert_eq!(parsed.output_tokens, Some(10));
    assert_eq!(parsed.thinking_tokens, Some(5));
    assert_eq!(parsed.total_tokens(), Some(110));
}
