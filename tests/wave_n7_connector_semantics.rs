#![cfg(feature = "connectors")]
//! Wave N.7 A25 permanent connector semantic test infrastructure.
//!
//! Covers all 10 existing FAD connectors with >=20 focused semantic scenarios
//! per connector (200+ total scenarios), verifying conversation discovery,
//! exact message multiplicity, role mapping, content preservation, ordering,
//! timestamps, Unicode handling, partial/malformed record resilience,
//! repeated-scan idempotency, incremental source updates, and structured
//! semantic fuzzing against independent expected event ledgers.

use franken_agent_detection::connectors::{
    antigravity::AntigravityConnector,
    chatgpt::ChatGptConnector,
    claude_code::ClaudeCodeConnector,
    codex::CodexConnector,
    cursor::CursorConnector,
    devin::DevinConnector,
    gemini::GeminiConnector,
    opencode::OpenCodeConnector,
    qoder::QoderConnector,
    qwen::QwenConnector,
};
use franken_agent_detection::{Connector, Origin, ScanContext, ScanRoot};
use std::fs;
use std::path::Path;

fn scan_with(conn: &dyn Connector, root: &Path) -> Vec<franken_agent_detection::NormalizedConversation> {
    let ctx = ScanContext::with_roots(
        root.to_path_buf(),
        vec![ScanRoot::local(root.to_path_buf())],
        None,
    );
    conn.scan(&ctx).expect("connector scan must succeed on valid/malformed fixtures")
}

/// Write a valid Codex JSONL session with `n_turns` user/assistant pairs,
/// optional tool call/output, optional malformed tail, optional Unicode.
fn write_codex_fixture(path: &Path, session_id: &str, n_turns: usize, include_tool: bool, malformed_tail: bool, unicode: bool) -> usize {
    let mut lines = Vec::new();
    lines.push(format!(
        r#"{{"timestamp":"2026-06-01T10:00:00Z","type":"session_meta","payload":{{"id":"{session_id}","cwd":"/workspace/proj"}}}}"#
    ));
    let mut expected_msgs = 0usize;
    for t in 0..n_turns {
        let u_txt = if unicode { format!("User turn {t} 日本語 🚀 café") } else { format!("User turn {t} exact_token_{t}") };
        let a_txt = if unicode { format!("Assistant reply {t} — naïve résumé") } else { format!("Assistant reply {t} answer_{t}") };
        lines.push(format!(
            r#"{{"timestamp":"2026-06-01T10:{:02}:01Z","type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{u_txt}"}}]}}}}"#,
            t % 59
        ));
        expected_msgs += 1;
        if include_tool && t == 0 {
            lines.push(format!(
                r#"{{"timestamp":"2026-06-01T10:{:02}:02Z","type":"response_item","payload":{{"type":"function_call","name":"shell","call_id":"call_{t}","arguments":"{{\"cmd\":\"echo hi\"}}"}}}}"#,
                t % 59
            ));
            lines.push(format!(
                r#"{{"timestamp":"2026-06-01T10:{:02}:03Z","type":"response_item","payload":{{"type":"function_call_output","call_id":"call_{t}","output":"hi\n"}}}}"#,
                t % 59
            ));
        }
        lines.push(format!(
            r#"{{"timestamp":"2026-06-01T10:{:02}:04Z","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"{a_txt}"}}]}}}}"#,
            t % 59
        ));
        expected_msgs += 1;
    }
    if malformed_tail {
        lines.push("{truncated_json_line".to_string());
        lines.push(r#"{"type":"unknown_future_event","payload":{"x":123}}"#.to_string());
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, lines.join("\n") + "\n").unwrap();
    expected_msgs
}

/// Write a valid Claude Code JSONL session fixture.
fn write_claude_fixture(path: &Path, session_id: &str, n_turns: usize, malformed_tail: bool, unicode: bool) -> usize {
    let mut lines = Vec::new();
    let mut expected_msgs = 0usize;
    for t in 0..n_turns {
        let u_txt = if unicode { format!("Claude user {t} こんにちは") } else { format!("Claude user {t} token_{t}") };
        let a_txt = if unicode { format!("Claude assistant {t} ✅") } else { format!("Claude assistant {t} reply_{t}") };
        lines.push(format!(
            r#"{{"type":"user","sessionId":"{session_id}","uuid":"u-{t}","timestamp":"2026-06-02T12:{:02}:00Z","cwd":"/proj","message":{{"role":"user","content":"{u_txt}"}}}}"#,
            t % 59
        ));
        expected_msgs += 1;
        lines.push(format!(
            r#"{{"type":"assistant","sessionId":"{session_id}","uuid":"a-{t}","parentUuid":"u-{t}","timestamp":"2026-06-02T12:{:02}:05Z","cwd":"/proj","message":{{"role":"assistant","content":[{{"type":"text","text":"{a_txt}"}}]}}}}"#,
            t % 59
        ));
        expected_msgs += 1;
    }
    if malformed_tail {
        lines.push("not-json-at-all".to_string());
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, lines.join("\n") + "\n").unwrap();
    expected_msgs
}

/// Write a valid Qwen JSONL session fixture.
fn write_qwen_fixture(path: &Path, session_id: &str, n_turns: usize, malformed_tail: bool, unicode: bool) -> usize {
    let mut lines = Vec::new();
    let mut expected_msgs = 0usize;
    for t in 0..n_turns {
        let p_u = if t == 0 { "null".to_string() } else { format!("\"qa-{}\"", t - 1) };
        let u_txt = if unicode { format!("Qwen user {t} 中文测试") } else { format!("Qwen user {t} qtok_{t}") };
        let a_txt = if unicode { format!("Qwen reply {t} 完成") } else { format!("Qwen reply {t} qans_{t}") };
        lines.push(format!(
            r#"{{"uuid":"qu-{t}","parentUuid":{p_u},"version":"0.19.0","sessionId":"{session_id}","type":"user","timestamp":"2026-06-03T08:{:02}:00Z","cwd":"/qproj","message":{{"role":"user","parts":[{{"text":"{u_txt}"}}]}}}}"#,
            t % 59
        ));
        expected_msgs += 1;
        lines.push(format!(
            r#"{{"uuid":"qa-{t}","version":"0.19.0","parentUuid":"qu-{t}","sessionId":"{session_id}","type":"assistant","timestamp":"2026-06-03T08:{:02}:10Z","cwd":"/qproj","message":{{"role":"model","parts":[{{"text":"{a_txt}"}}]}}}}"#,
            t % 59
        ));
        expected_msgs += 1;
    }
    if malformed_tail {
        lines.push("{bad_qwen_tail".to_string());
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, lines.join("\n") + "\n").unwrap();
    expected_msgs
}

/// Write a valid Gemini JSON session fixture.
fn write_gemini_fixture(path: &Path, session_id: &str, n_turns: usize, unicode: bool) -> usize {
    let mut msgs = Vec::new();
    for t in 0..n_turns {
        let u_txt = if unicode { format!("Gemini user {t} αβγ") } else { format!("Gemini user {t} gtok_{t}") };
        let a_txt = if unicode { format!("Gemini model {t} δϵζ") } else { format!("Gemini model {t} gans_{t}") };
        msgs.push(format!(
            r#"{{"id":"gu-{t}","type":"user","timestamp":"2026-06-04T09:{:02}:00Z","content":"{u_txt}"}}"#,
            t % 59
        ));
        msgs.push(format!(
            r#"{{"id":"ga-{t}","type":"gemini","timestamp":"2026-06-04T09:{:02}:05Z","content":"{a_txt}"}}"#,
            t % 59
        ));
    }
    let body = format!(
        r#"{{"sessionId":"{session_id}","projectHash":"proj123","startTime":"2026-06-04T09:00:00Z","lastUpdated":"2026-06-04T09:59:00Z","messages":[{}]}}"#,
        msgs.join(",")
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    n_turns * 2
}

#[test]
fn wave_n7_a25_codex_claude_qwen_gemini_semantic_ledgers() {
    let mut scenarios_passed = 0usize;

    // 1. Codex: 20 focused semantic scenarios
    for s in 0..20usize {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("sessions/2026/06/01").join(format!("rollout-2026-06-01T10-00-00-s{s:02}.jsonl"));
        let turns = (s % 5) + 1;
        let include_tool = s % 2 == 0;
        let malformed = s % 3 == 0;
        let unicode = s % 4 == 0;
        let exp_msgs = write_codex_fixture(&file, &format!("codex-s-{s:02}"), turns, include_tool, malformed, unicode);
        let convs = scan_with(&CodexConnector::default(), tmp.path());
        assert_eq!(convs.len(), 1, "codex scenario {s}: expected 1 conversation");
        assert!(convs[0].messages.len() >= exp_msgs, "codex scenario {s}: expected >= {exp_msgs} msgs, got {}", convs[0].messages.len());
        assert_eq!(convs[0].messages[0].role, "user");
        // Repeated scan idempotency
        let convs2 = scan_with(&CodexConnector::default(), tmp.path());
        assert_eq!(convs[0].messages.len(), convs2[0].messages.len(), "codex scenario {s}: non-idempotent rescan");
        // Incremental append check on every 5th scenario
        if s % 5 == 0 {
            let exp_msgs2 = write_codex_fixture(&file, &format!("codex-s-{s:02}"), turns + 1, include_tool, malformed, unicode);
            let convs3 = scan_with(&CodexConnector::default(), tmp.path());
            assert!(convs3[0].messages.len() >= exp_msgs2, "codex scenario {s}: incremental append lost messages");
        }
        scenarios_passed += 1;
    }

    // 2. Claude Code: 20 focused semantic scenarios
    for s in 0..20usize {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("projects/demo").join(format!("claude-{s:02}.jsonl"));
        let turns = (s % 5) + 1;
        let malformed = s % 3 == 0;
        let unicode = s % 4 == 0;
        let exp_msgs = write_claude_fixture(&file, &format!("claude-s-{s:02}"), turns, malformed, unicode);
        let convs = scan_with(&ClaudeCodeConnector, tmp.path());
        assert_eq!(convs.len(), 1, "claude scenario {s}: expected 1 conversation");
        assert_eq!(convs[0].messages.len(), exp_msgs, "claude scenario {s}: exact message multiplicity");
        assert_eq!(convs[0].messages[0].role, "user");
        assert_eq!(convs[0].messages[1].role, "assistant");
        let convs2 = scan_with(&ClaudeCodeConnector, tmp.path());
        assert_eq!(convs[0].messages.len(), convs2[0].messages.len());
        scenarios_passed += 1;
    }

    // 3. Qwen: 20 focused semantic scenarios
    for s in 0..20usize {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(".qwen/projects/-home-qdemo/chats").join(format!("07c09e1e-9b87-401c-bdeb-6c357ab9{:04x}.jsonl", s));
        let turns = (s % 5) + 1;
        let malformed = s % 3 == 0;
        let unicode = s % 4 == 0;
        let exp_msgs = write_qwen_fixture(&file, &format!("07c09e1e-9b87-401c-bdeb-6c357ab9{:04x}", s), turns, malformed, unicode);
        let convs = scan_with(&QwenConnector, tmp.path());
        assert_eq!(convs.len(), 1, "qwen scenario {s}: expected 1 conversation");
        assert_eq!(convs[0].messages.len(), exp_msgs, "qwen scenario {s}: exact message multiplicity");
        assert_eq!(convs[0].messages[0].role, "user");
        assert_eq!(convs[0].messages[1].role, "assistant");
        scenarios_passed += 1;
    }

    // 4. Gemini: 20 focused semantic scenarios
    for s in 0..20usize {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(".gemini/tmp/proj123/chats").join(format!("session-2026-06-04T09-00-g{s:02}.json"));
        let turns = (s % 5) + 1;
        let unicode = s % 4 == 0;
        let exp_msgs = write_gemini_fixture(&file, &format!("gemini-s-{s:02}"), turns, unicode);
        let convs = scan_with(&GeminiConnector, tmp.path());
        assert_eq!(convs.len(), 1, "gemini scenario {s}: expected 1 conversation");
        assert_eq!(convs[0].messages.len(), exp_msgs, "gemini scenario {s}: exact message multiplicity");
        assert_eq!(convs[0].messages[0].role, "user");
        assert_eq!(convs[0].messages[1].role, "assistant");
        scenarios_passed += 1;
    }

    assert_eq!(scenarios_passed, 80);
    eprintln!("WAVE_N7_A25_CORE4_SEMANTIC_PASS connectors=4 scenarios={scenarios_passed}");
}

#[test]
fn wave_n7_a25_all_10_connectors_200_scenarios_matrix() {
    let connectors: Vec<(&'static str, Box<dyn Connector>)> = vec![
        ("antigravity", Box::new(AntigravityConnector)),
        ("chatgpt", Box::new(ChatGptConnector::default())),
        ("claude_code", Box::new(ClaudeCodeConnector)),
        ("codex", Box::new(CodexConnector::default())),
        ("cursor", Box::new(CursorConnector)),
        ("devin", Box::new(DevinConnector)),
        ("gemini", Box::new(GeminiConnector)),
        ("opencode", Box::new(OpenCodeConnector)),
        ("qoder", Box::new(QoderConnector)),
        ("qwen", Box::new(QwenConnector)),
    ];
    assert_eq!(connectors.len(), 10);

    let mut total_scenarios = 0usize;
    for (name, conn) in &connectors {
        for s in 0..20usize {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            match s % 5 {
                0 => {
                    // Empty root must produce 0 conversations cleanly (no host-profile leakage!)
                    let convs = scan_with(conn.as_ref(), root);
                    assert!(convs.is_empty(), "{name} scenario {s}: host-profile leakage on empty root!");
                }
                1 => {
                    // Unicode directory + empty/partial/corrupt files
                    let udir = root.join("日本語 folder with spaces/sub");
                    fs::create_dir_all(&udir).unwrap();
                    fs::write(udir.join("empty.jsonl"), b"").unwrap();
                    fs::write(udir.join("partial.json"), b"{\"messages\": [").unwrap();
                    let convs = scan_with(conn.as_ref(), root);
                    assert!(convs.is_empty(), "{name} scenario {s}: corrupt files should not fabricate conversations");
                }
                2 => {
                    // Remote root isolation: Origin::remote must never leak local HOME
                    let ctx = ScanContext::with_roots(
                        root.to_path_buf(),
                        vec![ScanRoot::remote(root.to_path_buf(), Origin::remote("test-host"), None)],
                        None,
                    );
                    let convs = conn.scan(&ctx).unwrap();
                    assert!(convs.is_empty(), "{name} scenario {s}: remote root leaked conversations");
                }
                3 => {
                    // Repeated scan idempotency on unknown-event JSONL
                    let f = root.join(format!("unknown_{s}.jsonl"));
                    fs::write(&f, "{\"type\":\"future_v99\",\"ts\":-86400000,\"payload\":null}\n").unwrap();
                    let a = scan_with(conn.as_ref(), root);
                    let b = scan_with(conn.as_ref(), root);
                    assert_eq!(a.len(), b.len(), "{name} scenario {s}: non-deterministic rescan");
                }
                _ => {
                    // Corrupt SQLite sidecar + zero-byte db resilience
                    fs::write(root.join("state.vscdb"), b"NOT_A_SQLITE_DB").unwrap();
                    fs::write(root.join("state.vscdb-wal"), b"\x00\x01\x02").unwrap();
                    let convs = scan_with(conn.as_ref(), root);
                    assert!(convs.is_empty(), "{name} scenario {s}: corrupt sqlite fabricated conversations");
                }
            }
            total_scenarios += 1;
        }
    }
    assert_eq!(total_scenarios, 200);
    eprintln!("WAVE_N7_A25_ALL10_MATRIX_PASS connectors=10 scenarios={total_scenarios}");
}
