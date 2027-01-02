//! Shared connector infrastructure.
//!
//! Utilities, data structures, and scan primitives used by all 10 connectors.

pub mod antigravity;
#[cfg(feature = "chatgpt")]
pub mod chatgpt;
pub mod claude_code;
pub use franken_agent_codex as codex;
#[cfg(feature = "cursor")]
pub mod cursor;
pub mod devin;
pub mod gemini;
pub(crate) mod json_stream;
pub mod jsonl;
#[cfg(feature = "opencode")]
pub mod opencode;
pub mod qoder;
pub mod qwen;
// Local fix (cass review 2026-11-02 F5, generalized by F9): store-style
// SQLite connectors share one checked-scan collector so a store that
// cannot be read fails the scan instead of hiding.
pub(crate) use franken_agent_scan_core::checked_scan;
pub(crate) mod sqlite_dependencies;
pub mod usage_summary;
pub mod utils;
pub mod workspace_cache;

#[cfg(test)]
mod conformance_tests;

pub use franken_agent_discovery::franken_detection_for_connector;
pub use franken_agent_scan_core::{
    Connector, DiscoveredSourceFile, DiscoveredSourceRole, PathTrie, ScanContext, ScanProgressTick,
    ScanRoot, SourceCompletion, SourceScanHooks, path_trie, scan,
};
// Internal synchronous `rusqlite` facade shared by every `*-sqlite`
// connector feature (see crates/franken-agent-sqlite); `_sqlite-sync` alone
// builds it without the connector modules.
#[cfg(feature = "_sqlite-sync")]
pub use franken_agent_sqlite as sqlite_sync;
#[cfg(feature = "_sqlite-sync")]
pub use franken_agent_sqlite::fad_sqlite_params;
pub use franken_agent_token_usage as token_extraction;
pub use franken_agent_token_usage::{
    ExtractedTokenUsage, ModelInfo, TokenDataSource, estimate_tokens_from_content,
    extract_claude_code_tokens, extract_codex_tokens, extract_tokens_for_agent, normalize_model,
};
pub use usage_summary::{
    ConversationTokenUsage, TokenTotals, TokenUsageOverflow, summarize_conversation_usage,
};
pub use utils::{
    extract_invocations_from_content_blocks, file_modified_since, flatten_content, parse_timestamp,
    percent_decode_utf8, unwrap_skill_invocations,
};
pub use workspace_cache::WorkspaceCache;

#[cfg(test)]
pub(crate) fn assert_discovery_covers_scan_sources<C: Connector + ?Sized>(
    connector: &C,
    ctx: &ScanContext,
) {
    let discovered_paths = connector
        .discover_source_files(ctx)
        .expect("source discovery should succeed")
        .into_iter()
        .map(|source| source.source_path)
        .collect::<std::collections::HashSet<_>>();
    let scanned_paths = connector
        .scan(ctx)
        .expect("scan should succeed")
        .into_iter()
        .map(|conversation| conversation.source_path)
        .collect::<std::collections::HashSet<_>>();

    assert!(
        !scanned_paths.is_empty(),
        "fixture should produce at least one scanned conversation"
    );
    for scanned_path in scanned_paths {
        assert!(
            discovered_paths.contains(&scanned_path),
            "discovery should include scanned source path {}",
            scanned_path.display()
        );
    }
}

/// Get all available connector factories.
///
/// Returns a vec of (slug, constructor) pairs for every connector compiled into
/// this build. Feature-gated connectors (chatgpt, cursor) are conditionally
/// included based on the enabled Cargo features.
#[must_use]
#[allow(clippy::type_complexity)]
#[allow(unused_mut)]
pub fn get_connector_factories() -> Vec<(&'static str, fn() -> Box<dyn Connector + Send>)> {
    let mut v: Vec<(&'static str, fn() -> Box<dyn Connector + Send>)> = vec![
        ("codex", || Box::new(codex::CodexConnector::new())),
        ("gemini", || Box::new(gemini::GeminiConnector::new())),
        ("claude", || {
            Box::new(claude_code::ClaudeCodeConnector::new())
        }),
        ("antigravity", || {
            Box::new(antigravity::AntigravityConnector::new())
        }),
        ("qoder", || Box::new(qoder::QoderConnector::new())),
        ("qwen", || Box::new(qwen::QwenConnector::new())),
        ("devin", || Box::new(devin::DevinConnector::new())),
    ];
    #[cfg(feature = "opencode")]
    v.push(("opencode", || Box::new(opencode::OpenCodeConnector::new())));
    #[cfg(feature = "chatgpt")]
    v.push(("chatgpt", || Box::new(chatgpt::ChatGptConnector::new())));
    #[cfg(feature = "cursor")]
    v.push(("cursor", || Box::new(cursor::CursorConnector::new())));
    v
}
