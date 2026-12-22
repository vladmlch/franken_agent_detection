//! Per-source scan failures stay retryable without sacrificing healthy siblings.
#![cfg(all(feature = "connectors", unix))]

use std::fs;
use std::path::{Path, PathBuf};

use franken_agent_detection::{
    Connector, GeminiConnector, NormalizedConversation, QwenConnector, ScanContext, ScanRoot,
};
use tempfile::TempDir;

const CAP_BYTES: u64 = 100 * 1024 * 1024;

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn sparse(path: &Path, len: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(path).unwrap();
    file.set_len(len).unwrap();
}

fn context(root: &Path, state: &Path) -> ScanContext {
    ScanContext::with_roots(
        state.to_path_buf(),
        vec![ScanRoot::local(root.to_path_buf())],
        None,
    )
    .without_local_default_stores()
}

fn scan_collect(
    connector: &dyn Connector,
    ctx: &ScanContext,
) -> (Vec<NormalizedConversation>, anyhow::Result<()>) {
    let mut conversations = Vec::new();
    let result = connector.scan_with_callback(ctx, &mut |conversation| {
        conversations.push(conversation);
        Ok(())
    });
    (conversations, result)
}

fn assert_failed_source_isolated(
    connector: &dyn Connector,
    ctx: &ScanContext,
    bad_name: &str,
    discovery_must_fail: bool,
) {
    let discovered = connector.discover_source_files(ctx);
    if discovery_must_fail {
        assert!(
            discovered.is_err(),
            "discovery hid a pre-parse source failure: {discovered:?}"
        );
    } else {
        assert!(
            discovered.is_ok(),
            "discovery must remain pre-parse for corrupt/capped sources: {discovered:?}"
        );
    }

    let (conversations, result) = scan_collect(connector, ctx);
    let error = result.expect_err("a failed source must keep the scan retryable");
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains(bad_name),
        "scan error must name {bad_name}: {rendered}"
    );
    assert_eq!(
        conversations.len(),
        1,
        "healthy sibling was lost alongside {bad_name}: {rendered}"
    );
    assert_eq!(conversations[0].messages[0].content, "Healthy");
}

fn assert_cap_failure(connector: &dyn Connector, ctx: &ScanContext, bad_name: &str) {
    let (conversations, result) = scan_collect(connector, ctx);
    let error = result.expect_err("an over-cap source must fail the scan");
    let rendered = format!("{error:#}").to_lowercase();
    assert!(
        rendered.contains("cap") || rendered.contains("100 mib"),
        "over-cap error must be explicit: {rendered}"
    );
    assert!(
        rendered.contains(&bad_name.to_lowercase()),
        "over-cap error must name {bad_name}: {rendered}"
    );
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].messages[0].content, "Healthy");
}

fn qwen_legacy(content: &str) -> String {
    format!(
        r#"{{"sessionId":"good","projectHash":"p","messages":[{{"type":"user","content":"{content}","timestamp":1760000000000}}]}}"#
    )
}

fn gemini_legacy(content: &str) -> String {
    format!(
        r#"{{"sessionId":"good","projectHash":"p","messages":[{{"type":"user","content":"{content}","timestamp":1760000000000}}]}}"#
    )
}

fn chatgpt_export(content: &str) -> String {
    format!(r#"{{"id":"good","messages":[{{"role":"user","content":"{content}"}}]}}"#)
}

fn qwen_root(root: &Path) -> PathBuf {
    root.join(".qwen")
}

fn write_qwen_healthy(root: &Path) {
    write(
        &root.join(".qwen/tmp/healthy/chats/session-good.json"),
        &qwen_legacy("Healthy"),
    );
}

fn gemini_root(root: &Path) -> PathBuf {
    root.join(".gemini/tmp")
}

fn write_gemini_healthy(root: &Path) {
    write(
        &root.join(".gemini/tmp/healthy/chats/session-good.json"),
        &gemini_legacy("Healthy"),
    );
}

fn write_chatgpt_healthy(root: &Path) {
    write(
        &root.join("conversations-healthy/good.json"),
        &chatgpt_export("Healthy"),
    );
}

#[test]
fn qwen_corrupt_capped_and_unreadable_sources_keep_healthy_siblings() {
    // Corrupt whole-session JSON.
    let temp = TempDir::new().unwrap();
    write_qwen_healthy(temp.path());
    write(
        &temp.path().join(".qwen/tmp/bad/chats/session-bad.json"),
        "{not-json",
    );
    let ctx = context(&qwen_root(temp.path()), &temp.path().join("state"));
    assert_failed_source_isolated(&QwenConnector::new(), &ctx, "session-bad.json", false);

    // Native JSONL is streaming, but it is still under the 100 MiB source cap.
    let temp = TempDir::new().unwrap();
    write_qwen_healthy(temp.path());
    let capped = temp
        .path()
        .join(".qwen/projects/p/chats/badbadbadbadbadbadbadbadbadbad12.jsonl");
    sparse(&capped, CAP_BYTES + 1);
    let ctx = context(&qwen_root(temp.path()), &temp.path().join("state"));
    assert_cap_failure(
        &QwenConnector::new(),
        &ctx,
        "badbadbadbadbadbadbadbadbadbad12.jsonl",
    );

    // A broken admitted symlink is an open/read failure, not an absent source.
    let temp = TempDir::new().unwrap();
    write_qwen_healthy(temp.path());
    fs::create_dir_all(temp.path().join(".qwen/tmp/bad/chats")).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("missing-target"),
        temp.path().join(".qwen/tmp/bad/chats/session-bad.json"),
    )
    .unwrap();
    let ctx = context(&qwen_root(temp.path()), &temp.path().join("state"));
    assert_failed_source_isolated(&QwenConnector::new(), &ctx, "session-bad.json", true);
}

#[test]
fn gemini_corrupt_capped_and_unreadable_sources_keep_healthy_siblings() {
    let temp = TempDir::new().unwrap();
    write_gemini_healthy(temp.path());
    write(
        &temp.path().join(".gemini/tmp/bad/chats/session-bad.json"),
        "{not-json",
    );
    let ctx = context(&gemini_root(temp.path()), &temp.path().join("state"));
    assert_failed_source_isolated(&GeminiConnector::new(), &ctx, "session-bad.json", false);

    let temp = TempDir::new().unwrap();
    write_gemini_healthy(temp.path());
    sparse(
        &temp.path().join(".gemini/tmp/bad/chats/session-bad.jsonl"),
        CAP_BYTES + 1,
    );
    let ctx = context(&gemini_root(temp.path()), &temp.path().join("state"));
    assert_cap_failure(&GeminiConnector::new(), &ctx, "session-bad.jsonl");

    let temp = TempDir::new().unwrap();
    write_gemini_healthy(temp.path());
    fs::create_dir_all(temp.path().join(".gemini/tmp/bad/chats")).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("missing-target"),
        temp.path().join(".gemini/tmp/bad/chats/session-bad.json"),
    )
    .unwrap();
    let ctx = context(&gemini_root(temp.path()), &temp.path().join("state"));
    assert_failed_source_isolated(&GeminiConnector::new(), &ctx, "session-bad.json", true);
}

#[cfg(feature = "chatgpt")]
#[test]
fn chatgpt_corrupt_capped_and_unreadable_sources_keep_healthy_siblings() {
    use franken_agent_detection::ChatGptConnector;

    let temp = TempDir::new().unwrap();
    write_chatgpt_healthy(temp.path());
    write(&temp.path().join("conversations-bad/bad.json"), "{not-json");
    let ctx = context(temp.path(), &temp.path().join("state"));
    assert_failed_source_isolated(&ChatGptConnector::new(), &ctx, "bad.json", false);

    let temp = TempDir::new().unwrap();
    write_chatgpt_healthy(temp.path());
    sparse(
        &temp.path().join("conversations-bad/bad.json"),
        CAP_BYTES + 1,
    );
    let ctx = context(temp.path(), &temp.path().join("state"));
    assert_cap_failure(&ChatGptConnector::new(), &ctx, "bad.json");

    let temp = TempDir::new().unwrap();
    write_chatgpt_healthy(temp.path());
    fs::create_dir_all(temp.path().join("conversations-bad")).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("missing-target"),
        temp.path().join("conversations-bad/bad.json"),
    )
    .unwrap();
    let ctx = context(temp.path(), &temp.path().join("state"));
    assert_failed_source_isolated(&ChatGptConnector::new(), &ctx, "bad.json", true);
}

#[test]
fn unreadable_store_directories_keep_healthy_sibling_sources() {
    use std::os::unix::fs::PermissionsExt as _;

    struct Restore<'a>(&'a Path);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o755));
        }
    }

    fn assert_case(
        connector: &dyn Connector,
        scan_root: &Path,
        state: &Path,
        locked_dir: &Path,
        bad_name: &str,
    ) {
        let _restore = Restore(locked_dir);
        let ctx = context(scan_root, state);
        let (conversations, result) = scan_collect(connector, &ctx);
        let error = result.expect_err("an unreadable sibling directory must fail the scan");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains(bad_name) || rendered.contains("bad"),
            "failure must name the unreadable sibling area {bad_name}: {rendered}"
        );
        assert_eq!(conversations.len(), 1, "{rendered}");
        assert_eq!(conversations[0].messages[0].content, "Healthy");
    }

    // Qwen: one poisoned project/chats subtree beside a healthy project.
    let temp = TempDir::new().unwrap();
    write_qwen_healthy(temp.path());
    let locked = temp.path().join(".qwen/tmp/bad/chats");
    write(&locked.join("session-bad.json"), "{not-json");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    assert_case(
        &QwenConnector::new(),
        &qwen_root(temp.path()),
        &temp.path().join("state"),
        &locked,
        "session-bad.json",
    );

    // Gemini: the same project/chats isolation shape.
    let temp = TempDir::new().unwrap();
    write_gemini_healthy(temp.path());
    let locked = temp.path().join(".gemini/tmp/bad/chats");
    write(&locked.join("session-bad.json"), "{not-json");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    assert_case(
        &GeminiConnector::new(),
        &gemini_root(temp.path()),
        &temp.path().join("state"),
        &locked,
        "session-bad.json",
    );

    // ChatGPT: one unreadable conversations-* directory beside a healthy one.
    #[cfg(feature = "chatgpt")]
    {
        use franken_agent_detection::ChatGptConnector;
        let temp = TempDir::new().unwrap();
        write_chatgpt_healthy(temp.path());
        let locked = temp.path().join("conversations-bad");
        write(&locked.join("bad.json"), "{not-json");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        assert_case(
            &ChatGptConnector::new(),
            temp.path(),
            &temp.path().join("state"),
            &locked,
            "bad.json",
        );
    }
}

#[test]
fn unreadable_explicit_roots_are_reported_instead_of_disappearing() {
    struct Restore<'a>(&'a Path);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o755));
        }
    }

    use std::os::unix::fs::PermissionsExt as _;
    let temp = TempDir::new().unwrap();
    let root = gemini_root(temp.path());
    write_gemini_healthy(temp.path());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = Restore(&root);
    if fs::read_dir(&root).is_ok() {
        // Root-owned CI can bypass the mode bits; the unit-level checked_walk
        // regression still covers this shape on privileged runners.
        return;
    }
    let ctx = context(&root, &temp.path().join("state"));
    let error = GeminiConnector::new()
        .scan(&ctx)
        .expect_err("an unreadable explicit root must remain retryable");
    assert!(
        format!("{error:#}").contains("tmp"),
        "unreadable root error must name the root: {error:#}"
    );
}

const QWEN_DEFAULT_CHILD_ROOT: &str = "FAD_QWEN_DEFAULT_CHILD_ROOT";

#[test]
fn qwen_dangling_default_root_child() {
    let Some(root) = std::env::var_os(QWEN_DEFAULT_CHILD_ROOT).map(PathBuf::from) else {
        return;
    };
    let ctx = ScanContext::local_default(root.join("state"), None);
    let error = QwenConnector::new()
        .scan(&ctx)
        .expect_err("a dangling implicit Qwen root must remain retryable");
    assert!(
        format!("{error:#}").contains("dangling-qwen"),
        "error must name the implicit root: {error:#}"
    );
}

#[test]
fn qwen_dangling_default_root_is_reported_instead_of_disappearing() {
    let temp = TempDir::new().unwrap();
    let link = temp.path().join("dangling-qwen");
    std::os::unix::fs::symlink(temp.path().join("missing-target"), &link).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "qwen_dangling_default_root_child", "--nocapture"])
        .env(QWEN_DEFAULT_CHILD_ROOT, temp.path())
        .env("QWEN_RUNTIME_DIR", &link)
        .env_remove("QWEN_HOME")
        .output()
        .expect("spawn qwen dangling-default-root child");
    assert!(
        output.status.success(),
        "child failed
stdout:
{}
stderr:
{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
