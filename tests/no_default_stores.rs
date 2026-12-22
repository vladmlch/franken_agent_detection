//! Run ambient-store checks in a subprocess so process-global environment
//! changes cannot race other connector tests.
#![cfg(all(feature = "connectors", unix))]

use franken_agent_detection::{ScanContext, ScanRoot, get_connector_factories};
use std::path::Path;

const CHILD_ROOT: &str = "FAD_NO_DEFAULT_STORES_CHILD_ROOT";

fn put(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn write_ambient_store_fixture(root: &Path) {
    use std::os::unix::fs::PermissionsExt;

    put(
        root,
        ".claude/projects/p/session.jsonl",
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"ambient\"}}\n",
    );
    put(
        root,
        ".codex/sessions/rollout-2026-01-01T00-00-00-test.jsonl",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"ambient\"}}\n",
    );
    put(
        root,
        ".qwen/tmp/p/chats/session-test.json",
        "{\"messages\":[]}",
    );
    put(
        root,
        ".gemini/tmp/p/chats/session-test.json",
        "{\"messages\":[]}",
    );
    put(
        root,
        ".gemini/antigravity/brain/test/.system_generated/logs/transcript_full.jsonl",
        "{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"ambient\"}\n",
    );
    put(root, ".local/share/devin/cli/sessions.db", "");
    put(
        root,
        ".local/share/opencode/storage/session/p/session-test.json",
        "{\"id\":\"session-test\",\"title\":\"ambient\"}",
    );
    put(
        root,
        ".local/share/opencode/storage/message/session-test/m1.json",
        "{\"id\":\"m1\",\"role\":\"user\"}",
    );
    put(
        root,
        ".local/share/opencode/storage/part/m1/p1.json",
        "{\"id\":\"p1\",\"type\":\"text\",\"text\":\"ambient\"}",
    );
    put(
        root,
        ".qoder/projects/p/11111111-1111-4111-8111-111111111111.jsonl",
        "{\"uuid\":\"u1\",\"parentUuid\":null,\"sessionId\":\"11111111-1111-4111-8111-111111111111\",\"timestamp\":\"2026-01-05T10:00:01Z\",\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"ambient\"}}\n",
    );
    put(root, ".config/Cursor/User/globalStorage/state.vscdb", "");
    put(
        root,
        "Library/Application Support/Cursor/User/globalStorage/state.vscdb",
        "",
    );
    put(
        root,
        "Library/Application Support/com.openai.chat/conversations-test/session.json",
        "{\"messages\":[]}",
    );
    put(
        root,
        ".cursor/projects/p/agent-transcripts/session/session.jsonl",
        "{\"role\":\"user\",\"message\":{\"content\":\"ambient\"}}\n",
    );
    // Ambient ChatGPT encryption key files (XRP-006): must never be read when
    // allow_local_default_stores is false, even for an explicit scan root.
    for key_rel in [
        ".config/cass/chatgpt_key.bin",
        ".cass/chatgpt_key.bin",
        "Library/Application Support/cass/chatgpt_key.bin",
    ] {
        let key_path = root.join(key_rel);
        std::fs::create_dir_all(key_path.parent().unwrap()).unwrap();
        std::fs::write(&key_path, [7u8; 32]).unwrap();
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    put(
        root,
        "explicit-chatgpt/conversations-v2-test/enc.data",
        "ciphertext",
    );
}

#[test]
fn ambient_stores_are_ignored_when_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_ambient_store_fixture(root);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "no_default_stores_child", "--nocapture"])
        .env(CHILD_ROOT, root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .env("XDG_DATA_HOME", root.join(".local/share"))
        .env("CLAUDE_CONFIG_DIR", root.join(".claude"))
        .env("CODEX_HOME", root.join(".codex"))
        .env("QWEN_RUNTIME_DIR", root.join(".qwen"))
        .env("QWEN_HOME", root.join(".qwen"))
        .env("GEMINI_HOME", root.join(".gemini/tmp"))
        .env(
            "CASS_ANTIGRAVITY_DATA_ROOT",
            root.join(".gemini/antigravity"),
        )
        .env("CASS_DEVIN_DATA_ROOT", root.join(".local/share/devin"))
        .env("CASS_CURSOR_PROJECTS_ROOT", root.join(".cursor/projects"))
        .env(
            "OPENCODE_STORAGE_ROOT",
            root.join(".local/share/opencode/storage"),
        )
        .env("QODER_HOME", root.join(".qoder"))
        .env_remove("OPENCODE_SQLITE_DB")
        .env_remove("QODER_PROJECTS_DIR")
        .env_remove("CASS_EXCLUDE_PATHS")
        .env_remove("CHATGPT_ENCRYPTION_KEY")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn no_default_stores_child() {
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let state = root.join("unrelated-state");
    std::fs::create_dir_all(&state).unwrap();
    let allowed = ScanContext::local_default(state.clone(), None);
    let denied = allowed.clone().without_local_default_stores();
    let mut seen = std::collections::HashSet::new();
    for (slug, factory) in get_connector_factories() {
        seen.insert(slug);
        let connector = factory();
        assert!(
            connector.discover_source_files(&denied).unwrap().is_empty(),
            "{slug} discovered ambient files"
        );
        assert!(
            connector.scan(&denied).unwrap().is_empty(),
            "{slug} scanned ambient files"
        );
        // Positive controls make this a regression test even on hosts without
        // installed agents. ChatGPT has a default only on macOS.
        if matches!(
            slug,
            "claude" | "codex" | "gemini" | "qwen" | "antigravity" | "qoder"
        ) || (slug == "devin" && cfg!(feature = "devin"))
            || (slug == "opencode" && cfg!(feature = "opencode"))
            || (slug == "chatgpt" && cfg!(target_os = "macos"))
        {
            assert!(
                !connector
                    .discover_source_files(&allowed)
                    .unwrap()
                    .is_empty(),
                "missing ambient control for {slug}"
            );
        }
        if slug == "chatgpt" {
            let explicit_root = root.join("explicit-chatgpt");
            let allowed_explicit =
                ScanContext::with_roots(state.clone(), vec![ScanRoot::local(explicit_root)], None);
            let denied_explicit = allowed_explicit.clone().without_local_default_stores();
            assert!(
                connector
                    .discover_source_files(&denied_explicit)
                    .unwrap()
                    .is_empty(),
                "chatgpt read ambient encryption key file when disabled"
            );
            assert!(
                !connector
                    .discover_source_files(&allowed_explicit)
                    .unwrap()
                    .is_empty(),
                "missing ambient encryption key control for chatgpt"
            );
        }
    }
    for expected in [
        "claude",
        "codex",
        "gemini",
        "qwen",
        "antigravity",
        "qoder",
        "devin",
    ] {
        assert!(
            seen.contains(expected),
            "expected connector factory {expected:?} to be tested"
        );
    }
    assert_eq!(seen.contains("opencode"), cfg!(feature = "opencode"));
    assert_eq!(seen.contains("chatgpt"), cfg!(feature = "chatgpt"));
    assert_eq!(seen.contains("cursor"), cfg!(feature = "cursor"));
}

#[cfg(feature = "chatgpt")]
fn chatgpt_key_child_mode(root: &Path, key: [u8; 32]) {
    use franken_agent_detection::Connector as _;

    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let explicit_root = root.join("explicit-chatgpt");
    let allowed = ScanContext::with_roots(state, vec![ScanRoot::local(explicit_root)], None);
    let denied = allowed.clone().without_local_default_stores();
    let default_conn = franken_agent_detection::ChatGptConnector::new();
    let explicit_conn = franken_agent_detection::ChatGptConnector::with_encryption_key(key);

    if std::env::var_os("FAD_EXPECT_ENV_KEY").is_some() {
        assert!(
            default_conn
                .discover_source_files(&denied)
                .unwrap()
                .is_empty(),
            "chatgpt used ambient CHATGPT_ENCRYPTION_KEY when disabled"
        );
        assert!(
            !default_conn
                .discover_source_files(&allowed)
                .unwrap()
                .is_empty(),
            "chatgpt ignored CHATGPT_ENCRYPTION_KEY when allowed"
        );
    } else {
        assert!(
            default_conn
                .discover_source_files(&allowed)
                .unwrap()
                .is_empty(),
            "chatgpt must not load CHATGPT_ENCRYPTION_KEY from a .env file"
        );
    }
    assert!(
        !explicit_conn
            .discover_source_files(&denied)
            .unwrap()
            .is_empty(),
        "explicitly injected encryption key must work when ambient stores are disabled"
    );
}

#[cfg(feature = "chatgpt")]
#[test]
fn chatgpt_env_and_dotenv_keys_respect_hermeticity() {
    use base64::Engine as _;
    const CHILD_ROOT: &str = "FAD_CHATGPT_KEY_HERMETIC_ROOT";
    let key = [9u8; 32];
    let key_b64 = base64::engine::general_purpose::STANDARD.encode(key);

    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = std::path::PathBuf::from(root);
        chatgpt_key_child_mode(&root, key);
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    put(
        root,
        "explicit-chatgpt/conversations-v2-test/enc.data",
        "ciphertext",
    );
    let dotenv_dir = root.join("dotenv-cwd");
    std::fs::create_dir_all(&dotenv_dir).unwrap();
    std::fs::write(
        dotenv_dir.join(".env"),
        format!("CHATGPT_ENCRYPTION_KEY={key_b64}\n"),
    )
    .unwrap();

    // Case 1: `.env` file present, process env var unset -> must NOT be read.
    let dotenv_out = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&dotenv_dir)
        .args([
            "--exact",
            "chatgpt_env_and_dotenv_keys_respect_hermeticity",
            "--nocapture",
        ])
        .env(CHILD_ROOT, root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .env_remove("CHATGPT_ENCRYPTION_KEY")
        .env_remove("FAD_EXPECT_ENV_KEY")
        .output()
        .unwrap();
    assert!(
        dotenv_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&dotenv_out.stdout),
        String::from_utf8_lossy(&dotenv_out.stderr)
    );

    // Case 2: real process env var set -> ignored when denied, used when allowed.
    let env_out = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&dotenv_dir)
        .args([
            "--exact",
            "chatgpt_env_and_dotenv_keys_respect_hermeticity",
            "--nocapture",
        ])
        .env(CHILD_ROOT, root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .env("CHATGPT_ENCRYPTION_KEY", &key_b64)
        .env("FAD_EXPECT_ENV_KEY", "1")
        .output()
        .unwrap();
    assert!(
        env_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&env_out.stdout),
        String::from_utf8_lossy(&env_out.stderr)
    );
}
