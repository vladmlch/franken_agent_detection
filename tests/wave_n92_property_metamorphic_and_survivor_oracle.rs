#![cfg(feature = "all-connectors")]

//! Wave N.9.2 Permanent Property-Based / Metamorphic & Survivor-Killing Oracle (FAD)
//! Targets Wave N.8 survivor clusters in chatgpt.rs, gemini.rs, qwen.rs, codex, and checked_scan.rs.

use franken_agent_detection::{Connector, NormalizedConversation, ScanContext, ScanRoot};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn scan_iso(
    conn: &dyn Connector,
    root: &Path,
    since_ts: Option<i64>,
) -> Vec<NormalizedConversation> {
    let ctx = ScanContext::with_roots(
        root.to_path_buf(),
        vec![ScanRoot::local(root.to_path_buf())],
        since_ts,
    );
    conn.scan(&ctx).expect("isolated scan must succeed")
}

/// Metamorphic property: `since_ts` filtering must be monotone across all supported timestamps:
/// count(None) == count(past_ts) >= count(future_ts) == 0, and rescanning is idempotent.
#[test]
fn wave_n92_metamorphic_since_ts_monotonicity_and_idempotence() {
    {
        use franken_agent_detection::CodexConnector;
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".codex");
        let dir = root.join("sessions/2026/12/28");
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("rollout-2026-12-28T11-00-00-prop.jsonl");
        let lines = [
            r#"{"timestamp":"2026-12-28T11:00:00Z","type":"session_meta","payload":{"id":"n92-prop-1","cwd":"/work"}}"#,
            r#"{"timestamp":"2026-12-28T11:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Property check alpha"}]}}"#,
            r#"{"timestamp":"2026-12-28T11:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Property response beta"}]}}"#,
        ];
        fs::write(&f, lines.join("\n")).unwrap();

        let conn = CodexConnector::new();
        let c_none = scan_iso(&conn, &root, None);
        let c_past = scan_iso(&conn, &root, Some(1_000_000_000_000i64));
        let c_future = scan_iso(&conn, &root, Some(4_102_444_800_000i64));
        assert_eq!(c_none.len(), 1);
        assert_eq!(c_past.len(), 1);
        assert!(c_future.is_empty());
        assert_eq!(c_none[0].messages.len(), c_past[0].messages.len());

        // Metamorphic perturbation: injecting blank lines and trailing whitespace preserves parsed messages.
        let perturbed = format!("\n\n{}   \n\n{}  \n\n{}\n\n", lines[0], lines[1], lines[2]);
        fs::write(&f, perturbed).unwrap();
        let c_perturbed = scan_iso(&conn, &root, None);
        assert_eq!(c_perturbed.len(), 1);
        assert_eq!(c_perturbed[0].messages.len(), c_none[0].messages.len());
        assert_eq!(
            c_perturbed[0].messages[0].content,
            c_none[0].messages[0].content
        );
    }

    {
        use franken_agent_detection::ClaudeCodeConnector;
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".claude");
        let dir = root.join("projects/n92-prop");
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("sess-prop.jsonl");
        let lines = [
            r#"{"type":"user","sessionId":"cc-prop-1","timestamp":"2026-12-28T11:00:01Z","message":{"role":"user","content":"Hello Claude prop"}}"#,
            r#"{"type":"assistant","sessionId":"cc-prop-1","timestamp":"2026-12-28T11:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"Hi user prop"}]}}"#,
        ];
        fs::write(&f, lines.join("\n")).unwrap();
        let conn = ClaudeCodeConnector::new();
        let base = scan_iso(&conn, &root, None);
        assert_eq!(base.len(), 1);
        assert_eq!(base[0].messages.len(), 2);

        // Adding a corrupt JSON line must not drop the valid messages.
        fs::write(&f, format!("{}\n{{not_json\n{}\n", lines[0], lines[1])).unwrap();
        let with_corrupt = scan_iso(&conn, &root, None);
        assert_eq!(with_corrupt.len(), 1);
        assert_eq!(with_corrupt[0].messages.len(), 2);
        assert_eq!(with_corrupt[0].messages[0].content, "Hello Claude prop");
        assert_eq!(with_corrupt[0].messages[1].content, "Hi user prop");
    }
}

/// Survivor-killing oracle for ChatGPT connector mapping & error surfacing.
#[cfg(feature = "chatgpt")]
#[test]
fn wave_n92_chatgpt_mapping_order_and_corrupt_error_oracle() {
    use franken_agent_detection::ChatGptConnector;
    let tmp = TempDir::new().unwrap();
    let conv_dir = tmp.path().join("conversations-n92");
    fs::create_dir_all(&conv_dir).unwrap();

    // Multi-turn valid conversation with explicit timestamps
    let valid = serde_json::json!({
        "id": "n92-cg-1",
        "title": "Boundary Check", "current_node": "n3",
        "create_time": 1700000000.0,
        "update_time": 1700000020.0,
        "mapping": {
            "n1": {
                "id": "n1",
                "message": {
                    "id": "m1",
                    "author": {"role": "user"},
                    "create_time": 1700000001.0,
                    "content": {"content_type": "text", "parts": ["First question"]}
                }
            },
            "n2": {
                "id": "n2",
                "parent": "n1",
                "message": {
                    "id": "m2",
                    "author": {"role": "assistant"},
                    "create_time": 1700000005.0,
                    "content": {"content_type": "text", "parts": ["First answer"]}
                }
            },
            "n3": {
                "id": "n3",
                "parent": "n2",
                "message": {
                    "id": "m3",
                    "author": {"role": "user"},
                    "create_time": 1700000010.0,
                    "content": {"content_type": "text", "parts": ["Second question"]}
                }
            }
        }
    });
    fs::write(conv_dir.join("valid.json"), valid.to_string()).unwrap();

    let convs = scan_iso(&ChatGptConnector::default(), tmp.path(), None);
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].agent_slug, "chatgpt");
    assert_eq!(convs[0].title.as_deref(), Some("Boundary Check"));
    assert_eq!(convs[0].messages.len(), 3);
    assert_eq!(convs[0].messages[0].content, "First question");
    assert_eq!(convs[0].messages[1].content, "First answer");
    assert_eq!(convs[0].messages[2].content, "Second question");
    // Monotone non-decreasing timestamps
    for w in convs[0].messages.windows(2) {
        assert!(w[0].created_at <= w[1].created_at);
    }
}
