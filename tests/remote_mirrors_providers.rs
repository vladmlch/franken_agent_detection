#![cfg(feature = "connectors")]

use franken_agent_detection::connectors::{
    Connector, ScanContext, ScanRoot, antigravity::AntigravityConnector,
    claude_code::ClaudeCodeConnector, codex::CodexConnector, gemini::GeminiConnector,
    qoder::QoderConnector, qwen::QwenConnector,
};
use franken_agent_detection::types::{Origin, Platform};

#[test]
#[allow(clippy::too_many_lines)]
fn remote_mirrors_discover_and_scan_provider_stores() {
    struct MirrorCase {
        slug: &'static str,
        store: &'static str,
        relative: &'static str,
        content: &'static str,
        connector: Box<dyn Connector>,
    }
    let cases = vec![
        MirrorCase {
            slug: "claude_code",
            store: ".claude/projects",
            relative: "proj/sess-1.jsonl",
            content: r#"{"type":"user","timestamp":"2026-01-05T10:00:01Z","message":{"role":"user","content":"Hello"}}"#,
            connector: Box::new(ClaudeCodeConnector::new()),
        },
        MirrorCase {
            slug: "codex",
            store: ".codex/sessions",
            relative: "2026/01/05/rollout-2026-01-05T10-00-00-sess-1.jsonl",
            content: r#"{"timestamp":"2026-01-05T10:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"Hello"}}"#,
            connector: Box::new(CodexConnector::new()),
        },
        MirrorCase {
            slug: "gemini",
            store: ".gemini/tmp",
            relative: "hash/chats/session-test.json",
            content: r#"{"sessionId":"gemini-test","projectHash":"hash","messages":[{"type":"user","content":"Hello","timestamp":"2026-01-05T10:00:01Z"}]}"#,
            connector: Box::new(GeminiConnector::new()),
        },
        MirrorCase {
            slug: "antigravity",
            store: ".gemini/antigravity/brain",
            relative: "00000000-0000-0000-0000-000000000001/.system_generated/logs/transcript.jsonl",
            content: r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-01-05T10:00:01Z","content":"Hello"}"#,
            connector: Box::new(AntigravityConnector::new()),
        },
        MirrorCase {
            slug: "qoder",
            store: ".qoder/projects",
            relative: "proj/11111111-1111-4111-8111-111111111111.jsonl",
            content: r#"{"uuid":"u1","parentUuid":null,"sessionId":"11111111-1111-4111-8111-111111111111","timestamp":"2026-01-05T10:00:01Z","type":"user","message":{"role":"user","content":"Hello"}}"#,
            connector: Box::new(QoderConnector::new()),
        },
        MirrorCase {
            slug: "qwen",
            store: ".qwen/projects",
            relative: "proj/chats/0123456789abcdef0123456789abcdef.jsonl",
            content: r#"{"uuid":"u1","parentUuid":null,"sessionId":"0123456789abcdef0123456789abcdef","timestamp":"2026-01-05T10:00:01Z","type":"user","message":{"role":"user","parts":[{"text":"Hello"}]}}"#,
            connector: Box::new(QwenConnector::new()),
        },
    ];
    for MirrorCase {
        slug,
        store,
        relative,
        content,
        connector,
    } in cases
    {
        let parts: Vec<_> = store.split('/').collect();
        // Every configured ancestor: rsync, scp and SFTP retain its leaf
        // inside an opaque safe_path_hash container.
        for depth in 1..=parts.len() {
            let tmp = tempfile::tempdir().unwrap();
            let wrapper = tmp
                .path()
                .join(format!("{}_0123456789abcdef", parts[..depth].join("_")));
            let target = wrapper.join(parts[depth - 1..].join("/")).join(relative);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, content).unwrap();
            let origin = Origin::remote_with_host("laptop", "user@laptop");
            let root = ScanRoot::remote(wrapper, origin.clone(), Some(Platform::Linux))
                .with_mirrored_source_path(format!("~/{}", parts[..depth].join("/")))
                .with_rewrite("/work", "/local/work");
            assert_eq!(
                root.with_path(target.clone())
                    .rewrite_workspace("/work/project", Some(slug)),
                "/local/work/project"
            );
            let ctx = ScanContext::with_roots(
                tmp.path().join("state"),
                vec![root.clone(), root],
                None,
            );
            let discovered = connector.discover_source_files(&ctx).unwrap();
            assert_eq!(discovered.len(), 1, "{slug} at depth {depth}");
            assert_eq!(discovered[0].source_path, target);
            assert_eq!(discovered[0].origin, origin);
            assert_eq!(discovered[0].platform, Some(Platform::Linux));
            let conversations = connector.scan(&ctx).unwrap();
            assert_eq!(conversations.len(), 1, "{slug} at depth {depth}");
            assert_eq!(conversations[0].agent_slug, slug);
            assert_eq!(conversations[0].source_path, target);
        }
    }
}
