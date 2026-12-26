#![cfg(feature = "connectors")]
use std::path::Path;
use franken_agent_detection::connectors::claude_code::ClaudeCodeConnector;
use franken_agent_detection::connectors::gemini::GeminiConnector;
use franken_agent_detection::connectors::qwen::QwenConnector;
use franken_agent_detection::connectors::qoder::QoderConnector;
use franken_agent_detection::{
    Connector, DiscoveredSourceFile, DiscoveredSourceRole, Origin, ScanContext, ScanRoot,
};

#[test]
fn def_n6_fad_19_gemini_rejects_qwen_legacy_session_json() {
    let p = Path::new("/tmp/root/.qwen/tmp/abc123/chats/session-2026-01-01-001.json");
    assert!(
        !franken_agent_detection::is_gemini_session_file(p),
        "gemini must not claim files under a .qwen store"
    );
}

#[test]
fn def_n6_fad_06_gemini_remote_explicit_root_does_not_leak_local_data_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let local_data = tmp.path().join("local_gemini");
    std::fs::create_dir_all(local_data.join("chats")).unwrap();
    let remote_mirror = tmp.path().join("remote_gemini");
    std::fs::create_dir_all(remote_mirror.join("chats")).unwrap();
    std::fs::write(
        local_data.join("chats/session-local.json"),
        r#"{"messages":[{"type":"user","content":"local secret"}]}"#,
    )
    .unwrap();
    let ctx = ScanContext::with_roots(
        local_data.clone(),
        vec![ScanRoot::remote(
            remote_mirror,
            Origin::remote("laptop"),
            None,
        )],
        None,
    );
    let found = GeminiConnector.discover_source_files(&ctx).unwrap();
    assert!(
        found.iter().all(|f| !f.source_path.starts_with(&local_data)),
        "local data_dir leaked into remote scan_roots: {found:?}"
    );
}

#[test]
fn def_n6_fad_05_claude_overlapping_roots_do_not_duplicate_nested_subagent() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("projects").join("p1");
    let sub = proj.join("sess-1").join("subagents").join("agent-a.jsonl");
    std::fs::create_dir_all(sub.parent().unwrap()).unwrap();
    std::fs::write(&sub, "{}\n").unwrap();
    let ctx = ScanContext::with_roots(
        tmp.path().to_path_buf(),
        vec![
            ScanRoot::local(proj),
            ScanRoot::local(sub.parent().unwrap().to_path_buf()),
        ],
        None,
    )
    .without_local_default_stores();
    let found = ClaudeCodeConnector.discover_source_files(&ctx).unwrap();
    let hits = found.iter().filter(|f| f.source_path == sub).count();
    assert_eq!(hits, 1, "expected 1 discovery for {sub:?}, got {hits}");
}

#[cfg(unix)]
#[test]
fn def_n6_fad_15_discovered_source_file_detects_atomic_replace_same_size_same_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("session.jsonl");
    let staged = dir.path().join("session.jsonl.tmp");
    std::fs::write(&target, b"aaaa").unwrap();
    let before = DiscoveredSourceFile::new(
        "codex",
        &ScanRoot::local(dir.path().to_path_buf()),
        target.clone(),
        DiscoveredSourceRole::PrimarySessionLog,
        true,
    )
    .with_fs_metadata();

    let mtime = std::fs::metadata(&target).unwrap().modified().unwrap();
    std::fs::write(&staged, b"bbbb").unwrap();
    std::fs::File::open(&staged).unwrap().set_modified(mtime).unwrap();
    std::fs::rename(&staged, &target).unwrap();

    assert!(
        before.fs_metadata_changed(),
        "atomic replace with same size and mtime must invalidate completion"
    );
}

#[test]
fn def_n6_fad_07_qwen_dedup_preserves_include_legacy_and_canonicalizes() {
    let tmp = tempfile::tempdir().unwrap();
    let qwen_root = tmp.path().join(".qwen");
    let chat = qwen_root.join("projects/p1/chats/0123456789abcdef0123456789abcdef.jsonl");
    std::fs::create_dir_all(chat.parent().unwrap()).unwrap();
    std::fs::write(&chat, "{}\n").unwrap();
    #[cfg(unix)]
    {
        let link = tmp.path().join("link_qwen");
        std::os::unix::fs::symlink(&qwen_root, &link).unwrap();
        let ctx = ScanContext::with_roots(
            tmp.path().to_path_buf(),
            vec![ScanRoot::local(qwen_root), ScanRoot::local(link)],
            None,
        )
        .without_local_default_stores();
        let found = QwenConnector.discover_source_files(&ctx).unwrap();
        assert_eq!(found.len(), 1, "symlink alias caused duplicate discovery: {found:?}");
    }
}

#[test]
fn def_n6_fad_20_qoder_mirrored_qoder2_store_discovered() {
    let tmp = tempfile::tempdir().unwrap();
    let mirrored_sess = tmp.path().join(".qoder2/projects/proj/sess-1.jsonl");
    std::fs::create_dir_all(mirrored_sess.parent().unwrap()).unwrap();
    std::fs::write(&mirrored_sess, "{}\n").unwrap();
    let root = ScanRoot::remote(tmp.path().join(".qoder2/projects"), Origin::remote("mac"), None).with_mirrored_source_path("/Users/example/.qoder2/projects");
    let ctx = ScanContext::with_roots(tmp.path().to_path_buf(), vec![root], None)
        .without_local_default_stores();
    let found = QoderConnector.discover_source_files(&ctx).unwrap();
    assert!(
        found.iter().any(|f| f.source_path == mirrored_sess),
        "mirrored .qoder2 session not discovered: {found:?}"
    );
}
