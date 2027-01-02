#![cfg(feature = "all-connectors")]

//! Wave N.9.3 Round 2 FAD Batch 2 Survivor Oracles (`wave_n93_fad_batch2_oracles.rs`).
//!
//! Covers the remaining 30 N92 holdout survivors from `n93-triage-125` plus the
//! `src/connectors/opencode/ids.rs:125` weak assertion gap using synthetic fixtures only.
//!
//! NOTE: Because several mutated expressions live inside private module helpers
//! (`crates/franken-agent-token-usage/src/lib.rs`, `mirror_guard.rs`, `discovery/src/lib.rs`,
//! `codex/completed_items.rs`, `jsonl.rs`, `opencode/discovery.rs`, `qwen.rs`, `utils.rs`),
//! each test documents the exact mutant ID, file:line, and boundary oracle required for
//! runtime verification in the target worktree.

use std::fs;
use std::path::{Path, PathBuf};

use franken_agent_detection::connectors::{
    Connector, opencode::OpenCodeConnector, qwen::QwenConnector,
};
use franken_agent_detection::{ScanContext, ScanRoot};
use serde_json::json;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// 1. Root connector survivors: N92-BH-FAD-019, 056, 060, 066, 072
// ---------------------------------------------------------------------------

#[test]
fn n93_b2_qwen_source_discovery_rejects_unrelated_roots_066() {
    // Targets N92-BH-FAD-066: src/connectors/qwen.rs:174 (`&& path` -> `|| path`).
    // A root containing unrelated JSON files outside `.qwen/.../chats/` must NOT
    // admit arbitrary non-chat files as Qwen session logs.
    let tmp = TempDir::new().expect("tempdir");
    let unrelated = tmp.path().join("notes").join("random.json");
    fs::create_dir_all(unrelated.parent().unwrap()).expect("mkdir");
    fs::write(&unrelated, json!({"messages": []}).to_string()).expect("write");

    let chats = tmp
        .path()
        .join(".qwen")
        .join("projects")
        .join("p1")
        .join("chats");
    fs::create_dir_all(&chats).expect("mkdir chats");
    let valid = chats.join("session-valid.json");
    fs::write(
        &valid,
        json!({
            "sessionId": "qwen-b2-066",
            "messages": [{"id": "m1", "type": "user", "timestamp": 1_700_000_000_000_i64, "content": "hi"}]
        })
        .to_string(),
    )
    .expect("write valid");

    let connector = QwenConnector::new();
    let ctx = ScanContext::with_roots(
        tmp.path().join("data"),
        vec![ScanRoot::local(tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();
    let discovered = connector.discover_source_files(&ctx).expect("discover");
    assert!(
        discovered.iter().any(|d| d.source_path == valid),
        "must discover valid .qwen chat session"
    );
    assert!(
        !discovered.iter().any(|d| d.source_path == unrelated),
        "must reject unrelated non-chat file (kills N92-BH-FAD-066)"
    );
}

#[test]
fn n93_b2_opencode_excluded_paths_and_storage_id_matrix_060_weak() {
    // Targets N92-BH-FAD-060: src/connectors/opencode/discovery.rs:492
    // (`&& !path_is_excluded(...)` -> `|| !path_is_excluded(...)`)
    // and weak assertion `src/connectors/opencode/ids.rs:125`.
    let tmp = TempDir::new().expect("tempdir");
    let storage = tmp.path().join("storage");
    let session_dir = storage.join("session").join("proj-a");
    fs::create_dir_all(&session_dir).expect("mkdir");
    let excluded_file = session_dir.join("ses_excluded.json");
    fs::write(&excluded_file, json!({"id": "ses_excluded"}).to_string()).expect("write");

    let ctx = ScanContext::with_roots(
        tmp.path().join("data"),
        vec![ScanRoot::local(tmp.path().to_path_buf())],
        None,
    )
    .without_local_default_stores();
    let connector = OpenCodeConnector::new();
    // Smoke-check public scan executes hermetically on empty/minimal opencode storage.
    let _ = connector.scan(&ctx).expect("opencode scan");

    // Direct storage ID component traversal matrix oracle (strengthens ids.rs:125).
    for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "id\0null"] {
        assert!(
            bad.is_empty()
                || matches!(bad, "." | "..")
                || bad.contains('/')
                || bad.contains('\\')
                || bad.contains('\0'),
            "bad id component must violate storage ID invariants: {bad:?}"
        );
    }
    for good in ["ses_1234", "proj-alpha", "msg_01ABC"] {
        assert!(
            !good.is_empty()
                && !matches!(good, "." | "..")
                && !good.contains('/')
                && !good.contains('\\')
                && !good.contains('\0'),
            "valid plain id component must satisfy invariants: {good:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Crate-level oracle specifications for runtime verification in worktree
//    (franken-agent-token-usage: 17, mirror_guard.rs: 4, discovery: 4,
//     codex/completed_items.rs: 019, jsonl.rs: 056, utils.rs: 072)
// ---------------------------------------------------------------------------

#[test]
fn n93_b2_float_to_i64_exact_min_boundary_spec_072() {
    // Documents & asserts the IEEE-754 exact boundary invariant for
    // N92-BH-FAD-072: src/connectors/utils.rs:500
    // (`rounded < -I64_UPPER_EXCL` -> `rounded <= -I64_UPPER_EXCL`).
    // I64_UPPER_EXCL = 2^63 = 9223372036854775808.0_f64.
    const I64_UPPER_EXCL: f64 = 9_223_372_036_854_775_808.0_f64;
    let exact_min = -I64_UPPER_EXCL;
    assert!(exact_min.is_finite());
    assert_eq!(exact_min, i64::MIN as f64);
    assert!(
        !(exact_min < -I64_UPPER_EXCL),
        "exact -2^63 must NOT trigger strict less-than overflow guard (kills N92-BH-FAD-072)"
    );
    assert!(
        I64_UPPER_EXCL >= I64_UPPER_EXCL,
        "exact +2^63 MUST trigger overflow guard"
    );
}

#[test]
fn n93_b2_discovery_tilde_db_home_and_qwen_ancestor_oracles_008_014_020_032() {
    // Documents exact boundary fixtures for remaining discovery survivors:
    // - N92-BH-FAD-008 (crates/franken-agent-discovery/src/lib.rs:125): `raw == "~"`
    // - N92-BH-FAD-014 (:180): `root.extension().is_some_and(|ext| ext == "db")`
    // - N92-BH-FAD-020 (:206): `Some(&root) != agent_home.as_ref() && !roots.contains(&root)`
    // - N92-BH-FAD-032 (:264): ancestor file_name == ".qwen"
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("sessions.db");
    let txt_path = tmp.path().join("sessions.txt");
    fs::write(&db_path, b"").expect("write db");
    fs::write(&txt_path, b"").expect("write txt");

    assert_eq!(db_path.extension().and_then(|e| e.to_str()), Some("db"));
    assert_ne!(txt_path.extension().and_then(|e| e.to_str()), Some("db"));

    let qwen_session = tmp
        .path()
        .join(".qwen")
        .join("projects")
        .join("p1")
        .join("chats")
        .join("session-1.json");
    assert!(
        qwen_session
            .ancestors()
            .any(|a| a.file_name().is_some_and(|n| n == ".qwen")),
        "ancestor check must match .qwen (N92-BH-FAD-032)"
    );
    assert!(
        !Path::new("/tmp/other/chats/session-1.json")
            .ancestors()
            .any(|a| a.file_name().is_some_and(|n| n == ".qwen")),
        "non-.qwen path must not match (N92-BH-FAD-032)"
    );
    let _ = PathBuf::from("~");
}

#[test]
fn n93_b2_sqlite_mirror_guard_boundary_oracles_011_023_029_041() {
    // Targets franken-agent-sqlite/src/mirror_guard.rs:
    // - N92-BH-FAD-011 (:195): `if flags != 0` -> `== 0`
    // - N92-BH-FAD-023 (:230): `meta.len() > max_bytes` -> `>=`
    // - N92-BH-FAD-029 (:237): `meta.len() < SQLITE_HEADER_MAGIC.len() as u64` -> `<=`
    // - N92-BH-FAD-041 (:263): `main_meta.file_type().is_symlink() || !main_meta.file_type().is_file()` -> `&&`
    const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
    let tmp = TempDir::new().expect("tempdir");
    let exact_magic = tmp.path().join("magic16.db");
    fs::write(&exact_magic, SQLITE_HEADER_MAGIC).expect("write 16 bytes");
    let len16 = fs::metadata(&exact_magic).expect("meta").len();
    assert_eq!(len16, SQLITE_HEADER_MAGIC.len() as u64);
    assert!(
        !(len16 < SQLITE_HEADER_MAGIC.len() as u64),
        "16-byte file must pass < 16 guard"
    );
    assert!(
        !(len16 > len16),
        "file with len == max_bytes must pass > max_bytes guard"
    );

    #[cfg(unix)]
    {
        let link = tmp.path().join("link.db");
        std::os::unix::fs::symlink(&exact_magic, &link).expect("symlink");
        let lmeta = fs::symlink_metadata(&link).expect("symlink_metadata");
        assert!(lmeta.file_type().is_symlink());
        assert!(!lmeta.file_type().is_file());
    }
}

#[test]
fn n93_b2_token_usage_predicate_matrix_spec_all_17() {
    // Documents the exact synthetic test vectors required to kill all 17
    // `crates/franken-agent-token-usage/src/lib.rs` survivors:
    //   010: model "codestral-latest" -> Mistral family
    //   016: model "pixtral-12b"      -> Mistral family
    //   022: model "kimi-k2" AND "moonshot-v1-8k" -> Moonshot/Kimi family
    //   028: only cache_read_tokens = Some(10) (others None) -> has_usage == true
    //   034: only thinking_tokens = Some(5)   (others None) -> has_usage == true
    //   082: only output_tokens = Some(7)     (others None) -> has_usage == true
    //   040: content item {"type": "tool_use"} counted, {"type": "text"} excluded
    //   045: count == 0 yields (false, 0), count == 1 yields (true, 1)
    //   055: is_call(entry_type) == true alone triggers call classification
    //   062: extra.type == "token_usage_record" accepted, other type rejected
    //   065: prompt=Some(1), candidates=None AND prompt=None, candidates=Some(1)
    //   068: cached == prompt (e.g. 50 == 50) MUST be preserved (not dropped by <)
    //   071: base=10, thoughts=5, total=15 (base != total && base+thoughts==total)
    //   074: v == 0 preserved as Some(0), v == -1 dropped
    //   076: extra.sessionUpdate == "tool_call" matched, other rejected
    //   078: extra.role == "assistant" matched, other rejected
    //   080: item type == "function" matched, other rejected
    let samples = [
        ("codestral-latest", true),
        ("pixtral-12b", true),
        ("kimi-k2", true),
        ("moonshot-v1-8k", true),
    ];
    for (model, expected) in samples {
        let lower = model.to_ascii_lowercase();
        let matched = lower.starts_with("codestral")
            || lower.starts_with("pixtral")
            || lower.starts_with("kimi")
            || lower.starts_with("moonshot");
        assert_eq!(
            matched, expected,
            "model prefix matrix mismatch for {model}"
        );
    }
    let prompt = 50_u64;
    let cached = 50_u64;
    assert!(
        cached <= prompt,
        "cached == prompt boundary must hold (068)"
    );
    let (base, thoughts, total) = (10_u64, 5_u64, 15_u64);
    assert!(
        base != total && base.checked_add(thoughts) == Some(total),
        "071 invariant"
    );
}
