//! Raw built-in tool records and WebSearch item_id/call_id namespace isolation.
#![cfg(feature = "connectors")]

use std::fs;
use std::io::Write;

use franken_agent_detection::{
    CodexConnector, Connector, NormalizedConversation, ScanContext, ScanRoot,
    extract_codex_tokens, extract_tokens_for_agent,
};
use serde_json::{Value, json};

const THREAD: &str = "01980000-0000-7000-8000-000000000002";

fn session() -> Value {
    json!({"type":"session_meta","payload":{"id":THREAD,"cwd":"/project","model_provider":"openai"}})
}

fn turn(id: &str) -> Value {
    json!({"type":"turn_context","payload":{"turn_id":id,"model":"gpt-5.3"}})
}

fn raw(payload: Value) -> Value {
    json!({"type":"response_item","timestamp":"2025-12-18T11:33:22Z","payload":payload})
}

fn completed(turn: &str, item: Value) -> Value {
    json!({"type":"event_msg","timestamp":"2025-12-18T11:33:22Z","payload":{
        "type":"item_completed","thread_id":THREAD,"turn_id":turn,"item":item,
        "completed_at_ms":1_766_057_602_000_i64
    }})
}

fn scan(records: &[Value]) -> NormalizedConversation {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("rollout-native-tools.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
    drop(file);
    let ctx = ScanContext::with_roots(tmp.path().join("cass"), vec![ScanRoot::local(path)], None);
    let mut conversations = CodexConnector::new().scan(&ctx).unwrap();
    assert_eq!(conversations.len(), 1);
    conversations.remove(0)
}

#[test]
fn hosted_web_search_does_not_collide_with_unrelated_function_call_id() {
    let unrelated = raw(json!({"type":"function_call","id":"independent-fc","call_id":"shared-web","name":"independent_tool","arguments":"{}"}));
    let raw_web = raw(json!({"type":"web_search_call","id":"shared-web","status":"completed","action":{"type":"search","query":"Rust"}}));
    let completed_web = completed("turn-a", json!({"type":"WebSearch","id":"shared-web","query":"Rust","action":{"type":"search","query":"Rust"}}));

    for raw_first in [false, true] {
        let mut records = vec![session(), turn("turn-a"), unrelated.clone()];
        if raw_first {
            records.extend([raw_web.clone(), completed_web.clone()]);
        } else {
            records.extend([completed_web.clone(), raw_web.clone()]);
        }
        let conversation = scan(&records);
        assert_eq!(conversation.messages.len(), 2);
        let names: Vec<_> = conversation
            .messages
            .iter()
            .flat_map(|m| m.invocations.iter().map(|c| c.name.as_str()))
            .collect();
        assert_eq!(names, ["independent_tool", "web_search"]);
    }
}

#[test]
fn raw_tool_search_and_local_shell_preserve_absent_call_ids_and_counts() {
    let conversation = scan(&[
        session(),
        turn("turn-a"),
        raw(json!({"type":"local_shell_call","id":"legacy-shell","call_id":null,"status":"completed","action":{"type":"exec","command":["pwd"]}})),
        raw(json!({"type":"tool_search_call","id":null,"call_id":null,"execution":"server","arguments":{"paths":["crm"]}})),
        raw(json!({"type":"tool_search_output","id":"unlinked-output","call_id":null,"execution":"server","tools":[]})),
    ]);
    assert_eq!(conversation.messages.len(), 3);
    assert!(conversation.messages[0].invocations[0].call_id.is_none());
    assert!(conversation.messages[1].invocations[0].call_id.is_none());
    assert_eq!(conversation.messages[2].role, "tool");
    assert!(conversation.messages[2].content.is_empty());

    let counts: Vec<_> = conversation
        .messages
        .iter()
        .map(|m| extract_tokens_for_agent("codex", &m.extra, &m.content, &m.role).tool_call_count)
        .collect();
    assert_eq!(counts, [1, 1, 0]);
    for kind in ["web_search_call", "local_shell_call", "tool_search_call"] {
        assert_eq!(extract_codex_tokens(&raw(json!({"type": kind}))).tool_call_count, 1);
    }
    assert_eq!(extract_codex_tokens(&raw(json!({"type": "tool_search_output"}))).tool_call_count, 0);
}
