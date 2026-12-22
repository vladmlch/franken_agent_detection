//! A broken admitted entry must not turn a partial scan into successful EOF.
#![cfg(all(feature = "connectors", unix))]

use franken_agent_detection::{ScanContext, ScanRoot, get_connector_factories};
use std::path::Path;

fn put(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn admitted_walk_errors_are_deferred_after_healthy_sources() {
    let cases = [
        (
            "claude",
            true,
            ".claude/projects",
            "p/good.jsonl",
            "p/bad.jsonl",
            r#"{"type":"user","message":{"role":"user","content":"Healthy"}}"#,
        ),
        (
            "codex",
            true,
            ".codex",
            "sessions/rollout-good.jsonl",
            "sessions/rollout-bad.jsonl",
            r#"{"type":"response_item","payload":{"role":"user","content":"Healthy"}}"#,
        ),
        (
            "gemini",
            true,
            ".gemini/tmp",
            "p/chats/session-good.json",
            "p/chats/session-bad.json",
            r#"{"sessionId":"good","messages":[{"type":"user","content":"Healthy"}]}"#,
        ),
        (
            "qwen",
            true,
            ".qwen",
            "tmp/p/chats/session-good.json",
            "tmp/p/chats/session-bad.json",
            r#"{"sessionId":"good","messages":[{"type":"user","content":"Healthy"}]}"#,
        ),
        (
            "chatgpt",
            cfg!(feature = "chatgpt"),
            "chatgpt",
            "conversations-test/good.json",
            "conversations-test/bad.json",
            r#"{"id":"good","messages":[{"role":"user","content":"Healthy"}]}"#,
        ),
        (
            "opencode",
            cfg!(feature = "opencode"),
            "opencode/storage",
            "session/p/good.json",
            "session/p/bad.json",
            r#"{"id":"good","title":"Healthy"}"#,
        ),
    ];
    let factories = get_connector_factories();
    for (slug, expected_present, relative_root, healthy, broken, content) in cases {
        let Some((_, factory)) = factories.iter().find(|(name, _)| *name == slug) else {
            assert!(
                !expected_present,
                "expected connector factory {slug:?} to be registered"
            );
            continue;
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(relative_root);
        put(&root, healthy, content);
        if slug == "opencode" {
            put(
                &root,
                "message/good/message.json",
                r#"{"id":"message","role":"user"}"#,
            );
            put(
                &root,
                "part/message/part.json",
                r#"{"id":"part","type":"text","text":"Healthy"}"#,
            );
        }
        std::os::unix::fs::symlink(temp.path().join("missing-target"), root.join(broken)).unwrap();
        let ctx =
            ScanContext::with_roots(temp.path().join("state"), vec![ScanRoot::local(root)], None)
                .without_local_default_stores();
        let connector = factory();
        let mut conversations = Vec::new();
        let error = connector
            .scan_with_callback(&ctx, &mut |conversation| {
                conversations.push(conversation);
                Ok(())
            })
            .expect_err("walk error must remain retryable");
        assert!(
            format!("{error:#}").contains("bad.json"),
            "{slug}: {error:#}"
        );
        assert_eq!(conversations.len(), 1, "{slug} lost its healthy source");
        assert_eq!(conversations[0].messages[0].content, "Healthy", "{slug}");
        assert!(
            connector.discover_source_files(&ctx).is_err(),
            "{slug} hid a discovery error"
        );
    }
}
