#![cfg(feature = "connectors")]

use franken_agent_detection::connectors::antigravity::AntigravityConnector;
#[cfg(feature = "chatgpt")]
use franken_agent_detection::connectors::chatgpt::ChatGptConnector;
use franken_agent_detection::connectors::claude_code::ClaudeCodeConnector;
use franken_agent_detection::connectors::codex::CodexConnector;
use franken_agent_detection::connectors::gemini::GeminiConnector;
use franken_agent_detection::connectors::qoder::QoderConnector;
use franken_agent_detection::connectors::qwen::QwenConnector;
use franken_agent_detection::connectors::usage_summary::summarize_conversation_usage;
use franken_agent_detection::connectors::utils::parse_timestamp;
use franken_agent_detection::connectors::{Connector, ScanContext, ScanRoot};
use franken_agent_detection::{NormalizedConversation, NormalizedMessage};
use serde_json::json;
use std::path::PathBuf;

fn local_ctx(root: &std::path::Path) -> ScanContext {
    ScanContext::with_roots(
        root.to_path_buf(),
        vec![ScanRoot::local(root.to_path_buf())],
        None,
    )
}

#[test]
fn def_n6_fad_a2_01_codex_segments_order_by_filename_across_subdirs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let sessions = tmp.path().join("sessions");
    let nested = sessions.join("2026/11/13");
    std::fs::create_dir_all(&nested).unwrap();

    let a = "019a0000-0000-7000-8000-000000000001";
    let b = "019a0000-0000-7000-8000-000000000002";
    let orig = sessions.join(format!("rollout-2026-11-12T22-40-18-{a}.jsonl"));
    let cont = nested.join(format!("rollout-2026-11-13T09-00-00-{a}_{b}.jsonl"));

    std::fs::write(
        &orig,
        "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/repo/orig\"}}\n{\"type\":\"event_msg\",\"timestamp\":\"2026-11-12T22:40:19Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"first original\"}}\n",
    )
    .unwrap();
    std::fs::write(
        &cont,
        "{\"type\":\"event_msg\",\"timestamp\":\"2026-11-13T09:00:01Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"second continuation\"}}\n",
    )
    .unwrap();

    let ctx = local_ctx(tmp.path());
    let convs = CodexConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].messages.len(), 2);
    assert_eq!(convs[0].messages[0].content, "first original");
    assert_eq!(convs[0].messages[1].content, "second continuation");
}

#[test]
fn def_n6_fad_a2_02_codex_later_session_meta_without_cwd_preserves_cwd() {
    let tmp = tempfile::TempDir::new().unwrap();
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-2026-11-12T22-40-18-019a0000-0000-7000-8000-000000000003.jsonl");
    std::fs::write(
        &rollout,
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/repo/main\"}}\n",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"later-without-cwd\"}}\n",
            "{\"type\":\"event_msg\",\"timestamp\":\"2026-11-12T22:40:19Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"hello\"}}\n"
        ),
    )
    .unwrap();

    let ctx = local_ctx(tmp.path());
    let convs = CodexConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].workspace, Some(PathBuf::from("/repo/main")));
}

#[test]
fn def_n6_fad_a2_06_07_claude_nested_zero_usage_and_blank_first_line_title() {
    let tmp = tempfile::TempDir::new().unwrap();
    let proj = tmp.path().join("projects/demo");
    std::fs::create_dir_all(&proj).unwrap();
    let sess = proj.join("019a0000-0000-7000-8000-000000000020.jsonl");
    std::fs::write(
        &sess,
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-11-12T10:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"\\n\\nReal prompt line\\nsecond line\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-11-12T10:00:01Z\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}\n"
        ),
    )
    .unwrap();

    let ctx = local_ctx(tmp.path());
    let convs = ClaudeCodeConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].title.as_deref(), Some("Real prompt line"));
    assert_eq!(convs[0].messages.len(), 2);
}

#[test]
fn def_n6_fad_a2_08_gemini_blank_session_id_falls_back_to_filename() {
    let tmp = tempfile::TempDir::new().unwrap();
    let gemini_root = tmp.path().join(".gemini"); let chats = gemini_root.join("tmp/projhash/chats");
    std::fs::create_dir_all(&chats).unwrap();
    let body = r#"{"sessionId":"   ","messages":[{"type":"user","content":"hi","timestamp":"2026-11-12T10:00:00Z"}]}"#;
    std::fs::write(chats.join("session-alpha.json"), body).unwrap();
    std::fs::write(chats.join("session-beta.json"), body).unwrap();

    let ctx = local_ctx(&gemini_root);
    let mut convs = GeminiConnector::new().scan(&ctx).unwrap();
    convs.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    assert_eq!(convs.len(), 2);
    assert_eq!(convs[0].external_id.as_deref(), Some("session-alpha"));
    assert_eq!(convs[1].external_id.as_deref(), Some("session-beta"));
}

#[test]
fn def_n6_fad_a2_11_qoder_blank_custom_title_and_blank_first_line() {
    let tmp = tempfile::TempDir::new().unwrap();
    let proj = tmp.path().join("projects/demo");
    std::fs::create_dir_all(&proj).unwrap();

    std::fs::write(
        proj.join("s1.jsonl"),
        concat!(
            "{\"type\":\"custom-title\",\"customTitle\":\"   \",\"title\":\"Fallback Title\"}\n",
            "{\"type\":\"user\",\"uuid\":\"u1\",\"timestamp\":\"2026-11-12T10:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        proj.join("s2.jsonl"),
        "{\"type\":\"user\",\"uuid\":\"u2\",\"timestamp\":\"2026-11-12T10:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"\\n  Actual Question\"}}\n",
    )
    .unwrap();

    let ctx = local_ctx(tmp.path());
    let mut convs = QoderConnector::new().scan(&ctx).unwrap();
    convs.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    assert_eq!(convs.len(), 2);
    assert_eq!(convs[0].title.as_deref(), Some("Fallback Title"));
    assert_eq!(convs[1].title.as_deref(), Some("Actual Question"));
}

#[test]
fn def_n6_fad_a2_12_qwen_semantic_timestamp_merge() {
    let tmp = tempfile::TempDir::new().unwrap();
    let qwen_root = tmp.path().join(".qwen"); let chats = qwen_root.join("projects/demo/chats");
    std::fs::create_dir_all(&chats).unwrap();
    std::fs::write(
        chats.join("019a0000-0000-7000-8000-000000000020.jsonl"),
        concat!(
            "{\"uuid\":\"m1\",\"sessionId\":\"s1\",\"parentUuid\":null,\"type\":\"assistant\",\"timestamp\":\"2026-11-12T10:00:00Z\",\"message\":{\"role\":\"model\",\"parts\":[{\"text\":\"part1\"}]}}\n",
            "{\"uuid\":\"m1\",\"sessionId\":\"s1\",\"parentUuid\":null,\"type\":\"assistant\",\"timestamp\":\"2026-11-12T10:00:00.500Z\",\"message\":{\"role\":\"model\",\"parts\":[{\"text\":\"part2\"}]}}\n"
        ),
    )
    .unwrap();

    let ctx = local_ctx(&qwen_root);
    let convs = QwenConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].messages.len(), 1);
    let expected = parse_timestamp(&json!("2026-11-12T10:00:00.500Z"));
    assert_eq!(convs[0].messages[0].created_at, expected);
}

#[test]
fn def_n6_fad_a2_15_antigravity_empty_tool_calls_no_generic_tool() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agy_root = tmp.path().join(".gemini"); let conv_dir = agy_root.join("antigravity/conversations/019a0000-0000-7000-8000-000000000010");
    let logs = conv_dir.join(".system_generated/logs"); std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("transcript.jsonl"),
        "{\"source\":\"MODEL\",\"type\":\"GENERIC\",\"content\":\"plain result\",\"tool_calls\":[],\"created_at\":\"2026-11-12T10:00:00Z\"}\n",
    )
    .unwrap();

    let ctx = local_ctx(&conv_dir);
    let convs = AntigravityConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].messages.len(), 1);
    assert!(convs[0].messages[0].invocations.is_empty());
}

#[cfg(feature = "chatgpt")]
#[test]
fn def_n6_fad_a2_17_chatgpt_empty_parts_fallback_and_safe_ts() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cdir = tmp.path().join("conversations-v1-test"); std::fs::create_dir_all(&cdir).unwrap(); let export = cdir.join("conv-1.json");
    std::fs::write(
        &export,
        serde_json::to_string(&json!({
            
                "id": "conv-1",
                "title": "Demo", "current_node": "root",
                "create_time": 1700000000.0,
                "mapping": {
                    "root": {
                        "id": "root",
                        "message": {
                            "id": "m1",
                            "author": {"role": "user"},
                            "create_time": 1e30,
                            "content": {"content_type": "text", "parts": [], "text": "Recovered body"}
                        }
                    }
                }
        }))
        .unwrap(),
    )
    .unwrap();

    let ctx = local_ctx(&cdir);
    let convs = ChatGptConnector::new().scan(&ctx).unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].messages.len(), 1);
    assert_eq!(convs[0].messages[0].content, "Recovered body");
    assert_eq!(convs[0].messages[0].created_at, None);
}

#[test]
fn def_n6_fad_a2_18_parse_timestamp_nanos_and_float_bounds() {
    assert_eq!(
        parse_timestamp(&json!(1_700_000_000_000_000_000i64)),
        Some(1_700_000_000_000)
    );
    assert_eq!(parse_timestamp(&json!(0.0)), Some(0));
    assert_eq!(parse_timestamp(&json!(1e30)), None);
    assert_eq!(parse_timestamp(&json!("1e30")), None);
}

#[test]
fn def_n6_fad_a2_19_qoder_usage_summary_deduplicates_multi_block_reply() {
    let extra = json!({
        "requestId": "req_1",
        "message": {
            "id": "msg_1",
            "usage": {
                "input_tokens": 100,
                "output_tokens": 50
            }
        }
    });
    let conv = NormalizedConversation {
        agent_slug: "qoder".to_string(),
        external_id: Some("q1".to_string()),
        title: None,
        workspace: None,
        source_path: PathBuf::from("/tmp/q1.jsonl"),
        started_at: None,
        ended_at: None,
        metadata: json!({}),
        messages: vec![
            NormalizedMessage {
                idx: 0,
                role: "assistant".to_string(),
                author: None,
                created_at: None,
                content: "part 1".to_string(),
                extra: extra.clone(),
                invocations: vec![],
                snippets: vec![],
            },
            NormalizedMessage {
                idx: 1,
                role: "assistant".to_string(),
                author: None,
                created_at: None,
                content: "part 2".to_string(),
                extra,
                invocations: vec![],
                snippets: vec![],
            },
        ],
    };
    let summary = summarize_conversation_usage(&conv).unwrap();
    assert_eq!(summary.api.input_tokens, Some(100));
    assert_eq!(summary.api.output_tokens, Some(50));
}

#[test]
fn lane5_utils_parse_timestamp_negative_and_f64_consistency() {
    use franken_agent_detection::connectors::utils::parse_timestamp;
    use serde_json::json;

    // Negative integer timestamps pass through unchanged per existing FAD contract
    assert_eq!(parse_timestamp(&json!(-1)), Some(-1));
    assert_eq!(parse_timestamp(&json!("-1")), Some(-1));
    assert_eq!(parse_timestamp(&json!(1_700_000_000.5)), Some(1_700_000_000_500));
    assert_eq!(parse_timestamp(&json!("1700000000.5")), Some(1_700_000_000_500));

    // Zero epoch preserved
    assert_eq!(parse_timestamp(&json!(0)), Some(0));
    assert_eq!(parse_timestamp(&json!(0.0)), Some(0));

    // Seconds / ms / us / ns consistency between integer and float
    assert_eq!(parse_timestamp(&json!(1_700_000_000)), Some(1_700_000_000_000));
    assert_eq!(parse_timestamp(&json!(1_700_000_000.5)), Some(1_700_000_000_500));
    assert_eq!(parse_timestamp(&json!(1_700_000_000_000_i64)), Some(1_700_000_000_000));
    assert_eq!(parse_timestamp(&json!(1_700_000_000_000_000_i64)), Some(1_700_000_000_000));
    assert_eq!(parse_timestamp(&json!(1_700_000_000_000_000_000_i64)), Some(1_700_000_000_000));

    // Overflow / non-finite rejected cleanly (2^63 must not saturate)
    assert_eq!(parse_timestamp(&json!(1e30)), None);
    assert_eq!(parse_timestamp(&json!("NaN")), None);
    assert_eq!(parse_timestamp(&json!("inf")), None);
}
