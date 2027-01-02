#![cfg(feature = "all-connectors")]

//! Wave N.9.5 FAD Work Packages (FAD-N95-WP1 .. FAD-N95-WP5).
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use franken_agent_detection::{
    AgentDetectOptions, AgentDetectRootOverride, KNOWN_CONNECTORS, NormalizedConversation,
    NormalizedInvocation, NormalizedMessage, PathMapping, canonical_connector_slug,
    detect_installed_agents, estimate_tokens_from_content, expand_leading_tilde,
    get_connector_factories, is_gemini_session_file, normalize_model, reindex_messages,
    summarize_conversation_usage,
};
use franken_agent_scan_core::source_read::{
    FileSnapshot, open_regular_file_no_follow, read_regular_file_bounded, verify_snapshot_unchanged,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn fad_n95_wp1_all_ten_connectors_registered_and_canonical() {
    let expected: BTreeSet<&str> = [
        "antigravity",
        "chatgpt",
        "claude",
        "codex",
        "cursor",
        "devin",
        "gemini",
        "opencode",
        "qoder",
        "qwen",
    ]
    .into_iter()
    .collect();
    let known: BTreeSet<&str> = KNOWN_CONNECTORS.iter().copied().collect();
    assert_eq!(
        known, expected,
        "all 10 canonical connectors must be preserved"
    );

    let factories: BTreeSet<&str> = get_connector_factories()
        .into_iter()
        .map(|(slug, _)| canonical_connector_slug(slug).expect("canonical slug"))
        .collect();
    assert_eq!(
        factories, expected,
        "all 10 connector factories must be compiled under --all-features"
    );
}

#[test]
fn fad_n95_wp2_discovery_override_and_gemini_filename_boundaries() {
    let dir = TempDir::new().expect("tempdir");
    let custom_codex = dir.path().join("codex-home");
    fs::create_dir_all(&custom_codex).expect("mkdir");
    let opts = AgentDetectOptions {
        only_connectors: Some(vec!["codex".into()]),
        include_undetected: true,
        root_overrides: vec![AgentDetectRootOverride {
            slug: "codex".into(),
            root: custom_codex.clone(),
        }],
    };
    let report = detect_installed_agents(&opts).expect("detect");
    assert_eq!(report.installed_agents.len(), 1);
    assert_eq!(report.installed_agents[0].slug, "codex");
    assert!(report.installed_agents[0].detected);

    assert!(is_gemini_session_file(std::path::Path::new(
        "/tmp/chats/session-2027.json"
    )));
    assert!(!is_gemini_session_file(std::path::Path::new(
        "/tmp/other/session-2027.json"
    )));
    assert!(!is_gemini_session_file(std::path::Path::new(
        "/tmp/chats/notes.txt"
    )));
    let home = PathBuf::from("/home/tester");
    assert_eq!(
        expand_leading_tilde("~/proj", Some(home.as_path())),
        PathBuf::from("/home/tester/proj")
    );
}

#[test]
fn fad_n95_wp3_scan_core_bounded_read_and_snapshot_tamper_detection() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("session.jsonl");
    fs::write(&file, b"{\"role\":\"user\"}\n").expect("write");
    let bounded = read_regular_file_bounded(&file, 64).expect("bounded ok");
    assert_eq!(bounded, b"{\"role\":\"user\"}\n");
    assert!(
        read_regular_file_bounded(&file, 4).is_err(),
        "oversized read must fail"
    );

    let opened = open_regular_file_no_follow(&file).expect("open");
    let snap = FileSnapshot::from_metadata(&opened.metadata().expect("meta"));
    verify_snapshot_unchanged(&opened, &file, &snap).expect("unchanged");
    fs::write(&file, b"{\"role\":\"user\",\"extra\":true}\n").expect("mutate");
    assert!(
        verify_snapshot_unchanged(&opened, &file, &snap).is_err(),
        "mutated file must fail snapshot verification"
    );
}

#[test]
fn fad_n95_wp4_token_usage_model_normalization_and_summary_invariants() {
    let mi = normalize_model("claude-3-5-sonnet-20241022");
    assert_eq!(mi.tier, "sonnet");
    let est = estimate_tokens_from_content("hello world from wave n95", "assistant");
    assert!(est.total_tokens().unwrap_or(0) > 0);
    let empty_est = estimate_tokens_from_content("", "assistant");
    assert_eq!(empty_est.total_tokens().unwrap_or(0), 0);

    let mut conv = NormalizedConversation {
        agent_slug: "codex".into(),
        external_id: Some("wp4-conv".into()),
        title: Some("WP4".into()),
        workspace: None,
        source_path: PathBuf::from("/tmp/wp4.jsonl"),
        started_at: Some(1_700_000_000_000),
        ended_at: Some(1_700_000_005_000),
        metadata: json!({}),
        messages: vec![NormalizedMessage {
            idx: 0,
            role: "assistant".into(),
            author: Some("codex".into()),
            created_at: Some(1_700_000_001_000),
            content: "verified response body".into(),
            extra: json!({"cass": {"token_usage": {"input_tokens": 12, "output_tokens": 8, "reasoning_output_tokens": 3}}}),
            snippets: Vec::new(),
            invocations: Vec::new(),
        }],
    };
    let mut estimated = conv.messages[0].clone();
    estimated.idx = 1;
    estimated.role = "user".into();
    estimated.content = "12345678".into();
    estimated.extra = json!({});
    conv.messages.push(estimated);
    let summary = summarize_conversation_usage(&conv).expect("no overflow");
    assert_eq!(summary.api_records, 1);
    assert_eq!(summary.estimated_records, 1);
    assert_eq!(summary.suppressed_records, 0);
    assert_eq!(summary.duplicate_records, 0);
    assert_eq!(summary.unmeasured_records, 0);
    assert_eq!(summary.api.input_tokens, Some(12));
    assert_eq!(summary.api.output_tokens, Some(8));
    assert_eq!(summary.api.thinking_tokens, Some(3));
    assert_eq!(summary.api.total_tokens().expect("API total"), Some(20));
    assert_eq!(summary.estimated.input_tokens, Some(2));
    assert_eq!(summary.estimated.output_tokens, None);
    assert_eq!(
        summary.estimated.total_tokens().expect("estimated total"),
        Some(2)
    );
}

#[test]
fn fad_n95_wp5_path_mapping_separators_and_normalized_roundtrip() {
    let mapping = PathMapping::new("/remote/ws/", "/local/ws/");
    assert_eq!(
        mapping.apply("/remote/ws/src/lib.rs").as_deref(),
        Some("/local/ws/src/lib.rs")
    );
    assert_eq!(mapping.apply("/remote/ws2/src/lib.rs"), None);

    let mut msgs = vec![
        NormalizedMessage {
            idx: 99,
            role: "user".into(),
            author: None,
            created_at: Some(10),
            content: "first".into(),
            extra: json!({}),
            snippets: Vec::new(),
            invocations: Vec::new(),
        },
        NormalizedMessage {
            idx: 42,
            role: "assistant".into(),
            author: Some("codex".into()),
            created_at: Some(20),
            content: "second".into(),
            extra: json!({"provider": {"status": "ok"}}),
            snippets: Vec::new(),
            invocations: vec![NormalizedInvocation {
                kind: "tool".into(),
                name: "Read".into(),
                raw_name: Some("read_file".into()),
                call_id: Some("call-wp5".into()),
                arguments: Some(json!({"path": "/local/ws/src/lib.rs"})),
            }],
        },
    ];
    reindex_messages(&mut msgs);
    assert_eq!(msgs[0].idx, 0);
    assert_eq!(msgs[1].idx, 1);

    let encoded = serde_json::to_vec(&msgs).expect("serialize normalized messages");
    let restored: Vec<NormalizedMessage> =
        serde_json::from_slice(&encoded).expect("deserialize normalized messages");
    assert_eq!(restored.len(), 2);
    assert_eq!((restored[0].idx, restored[1].idx), (0, 1));
    assert_eq!(restored[0].role, "user");
    assert_eq!(restored[0].created_at, Some(10));
    assert_eq!(restored[0].content, "first");
    assert!(restored[0].invocations.is_empty());
    assert_eq!(restored[1].role, "assistant");
    assert_eq!(restored[1].author.as_deref(), Some("codex"));
    assert_eq!(restored[1].created_at, Some(20));
    assert_eq!(restored[1].content, "second");
    assert_eq!(restored[1].extra, json!({"provider": {"status": "ok"}}));
    assert_eq!(restored[1].invocations, msgs[1].invocations);
    assert_eq!(
        restored[1].invocations[0].arguments,
        Some(json!({"path": "/local/ws/src/lib.rs"}))
    );
}
