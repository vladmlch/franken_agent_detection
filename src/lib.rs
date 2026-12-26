//! Local coding-agent detection and session-history connectors.
//!
//! Two layers, both synchronous, local and read-only:
//!
//! - **Detection** (always available): [`detect_installed_agents`] runs
//!   filesystem probes for known coding agents and returns one stable,
//!   JSON-serializable report.
//! - **Connectors** (`connectors` feature; SQLite- and crypto-backed stores
//!   behind their own features, all of them via `all-connectors`): each
//!   connector reads one agent's session history into the normalized
//!   conversation model, with source discovery, provenance, streaming and
//!   resumable per-source ingestion. See `connectors::Connector` and
//!   `get_connector_factories`.
//!
//! ## Types
//!
//! The [`types`] module contains normalized types for representing agent conversations:
//! - [`DetectionResult`] — always available
//! - `NormalizedConversation`, `NormalizedMessage`, `NormalizedSnippet`
//!   — available with the `connectors` feature

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::uninlined_format_args, clippy::redundant_clone))]

#[cfg(feature = "connectors")]
pub mod connectors;
pub mod types;

// Re-export discovery and slug items at crate root.
pub use franken_agent_discovery::{
    AgentDetectError, AgentDetectOptions, AgentDetectRootOverride, InstalledAgentDetectionEntry,
    InstalledAgentDetectionReport, InstalledAgentDetectionSummary, default_probe_paths_tilde,
    detect_installed_agents, expand_leading_tilde, is_gemini_session_file,
    qwen_runtime_root_from_env,
};
pub use franken_agent_types::{KNOWN_CONNECTORS, canonical_connector_slug};

// Re-export core types at crate root for convenience.
pub use types::DetectionResult;
#[cfg(feature = "connectors")]
pub use types::{
    // Scan & provenance types
    LOCAL_SOURCE_ID,
    NormalizedConversation,
    NormalizedInvocation,
    NormalizedMessage,
    NormalizedSnippet,
    Origin,
    PathMapping,
    Platform,
    SourceKind,
    reindex_messages,
};
// Re-export connector infrastructure at crate root.
#[cfg(feature = "chatgpt")]
pub use connectors::chatgpt::ChatGptConnector;
#[cfg(feature = "cursor")]
pub use connectors::cursor::CursorConnector;
#[cfg(feature = "opencode")]
pub use connectors::opencode::OpenCodeConnector;
#[cfg(feature = "connectors")]
pub use connectors::usage_summary::{
    ConversationTokenUsage, TokenTotals, TokenUsageOverflow, summarize_conversation_usage,
};
#[cfg(feature = "connectors")]
pub use connectors::token_extraction::{
    ExtractedTokenUsage, ModelInfo, TokenDataSource, extract_devin_tokens,
    extract_web_search_requests,
};
#[cfg(feature = "connectors")]
pub use connectors::{
    Connector, DiscoveredSourceFile, DiscoveredSourceRole, PathTrie, ScanContext, ScanProgressTick,
    ScanRoot, SourceCompletion, SourceScanHooks, WorkspaceCache, antigravity::AntigravityConnector,
    claude_code::ClaudeCodeConnector, codex::CodexConnector, devin::DevinConnector,
    estimate_tokens_from_content, extract_claude_code_tokens, extract_codex_tokens,
    extract_invocations_from_content_blocks, extract_tokens_for_agent, file_modified_since,
    flatten_content, franken_detection_for_connector, gemini::GeminiConnector,
    get_connector_factories, normalize_model, parse_timestamp, percent_decode_utf8,
    qoder::QoderConnector, qwen::QwenConnector, token_extraction, unwrap_skill_invocations,
};
#[cfg(feature = "_sqlite-sync")]
pub use franken_agent_sqlite::fad_sqlite_params;

#[cfg(all(test, feature = "connectors"))]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    /// Registry invariant: the compiled factory registry must agree exactly
    /// with `KNOWN_CONNECTORS` and `canonical_connector_slug`.
    #[test]
    fn registry_tables_agree_exactly_with_factories() {
        let feature_gated: HashMap<&str, bool> = HashMap::from([
            ("chatgpt", cfg!(feature = "chatgpt")),
            ("cursor", cfg!(feature = "cursor")),
            ("opencode", cfg!(feature = "opencode")),
        ]);
        let mut factory_slugs: HashSet<&str> = HashSet::new();
        for (raw, _) in get_connector_factories() {
            let canonical = canonical_connector_slug(raw).unwrap_or_else(|| {
                // ubs:ignore[rust.ownership.panic-macro] — Fail this registry invariant test if a factory has no canonical public connector name.
                panic!("factory slug {raw} does not canonicalise into KNOWN_CONNECTORS")
            });
            assert!(
                factory_slugs.insert(canonical),
                "connector {canonical} is registered twice in the factory list (via {raw})"
            );
        }
        for slug in KNOWN_CONNECTORS {
            match feature_gated.get(slug) {
                Some(false) => assert!(
                    !factory_slugs.contains(slug),
                    "connector {slug} registered a factory although its cargo feature is off"
                ),
                Some(true) | None => assert!(
                    factory_slugs.contains(slug),
                    "connector {slug} needs a factory registration, a feature gate entry, or a detection-only listing"
                ),
            }
        }
    }
}
