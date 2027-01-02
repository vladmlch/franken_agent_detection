//! Core scanning runtime and [`Connector`] trait for `franken-agent-detection`.

#![forbid(unsafe_code)]

#[cfg(feature = "provider-utils")]
#[doc(hidden)]
pub mod checked_scan;
#[cfg(feature = "provider-utils")]
#[doc(hidden)]
pub mod jsonl_recovery;
pub mod path_trie;
pub mod scan;
pub mod source_read;
#[cfg(feature = "provider-utils")]
#[doc(hidden)]
pub mod utils;

pub use path_trie::PathTrie;
pub use scan::*;

use franken_agent_types::{DetectionResult, NormalizedConversation};

/// The interface that all agent connectors implement.
///
/// Each connector knows how to detect whether a particular coding agent
/// is installed and how to scan its conversation history.
pub trait Connector {
    /// Detect whether this agent is installed on the system.
    fn detect(&self) -> DetectionResult;

    /// Scan conversation history for this agent.
    fn scan(&self, ctx: &ScanContext) -> anyhow::Result<Vec<NormalizedConversation>>;

    /// Whether this connector implements true callback-based streaming.
    ///
    /// Connectors that return `true` guarantee `scan_with_callback()` does not
    /// first materialize the full corpus via `scan()`.
    fn supports_streaming_scan(&self) -> bool {
        false
    }

    /// Discover the raw source files this connector will consume for a scan.
    ///
    /// Implementations must use the same provider-specific root expansion,
    /// filtering, and deduplication logic as `scan()` / `scan_with_callback()`.
    /// The contract is intentionally file-oriented and pre-parse: callers such
    /// as CASS can mirror precious source artifacts before parser failures,
    /// malformed records, or projection bugs can make a session invisible.
    fn discover_source_files(
        &self,
        _ctx: &ScanContext,
    ) -> anyhow::Result<Vec<DiscoveredSourceFile>> {
        Ok(Vec::new())
    }

    /// Scan conversation history and emit conversations incrementally.
    ///
    /// Connectors that can stream their traversal should override this to avoid
    /// materializing their full corpus in memory. The default implementation
    /// preserves current behavior by delegating to `scan()`.
    fn scan_with_callback(
        &self,
        ctx: &ScanContext,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        for conversation in self.scan(ctx)? {
            on_conversation(conversation)?;
        }
        Ok(())
    }

    /// Whether `scan_with_source_boundaries()` emits trustworthy per-source
    /// lifecycle events (FAD#22).
    ///
    /// `false` (the default) means the connector cannot prove source
    /// boundaries; hosts must keep conservative resume behavior for it.
    fn supports_source_boundaries(&self) -> bool {
        false
    }

    /// Streaming scan with a per-source lifecycle for resumable ingestion
    /// (FAD#22; cass gh#426).
    ///
    /// Contract for implementations that return `true` from
    /// `supports_source_boundaries()`:
    /// - source identity (provider slug, scan root, origin, canonical path,
    ///   observed size/mtime) matches `discover_source_files()` exactly, with
    ///   size/mtime captured BEFORE parsing begins;
    /// - `hooks.should_scan()` runs before the source is parsed; a skipped
    ///   source emits no conversations and no completion event;
    /// - `hooks.complete()` fires only after EVERY conversation derived from
    ///   that source has been delivered successfully — never on parse
    ///   failure, conversation-callback failure, or cancellation;
    /// - multi-file reconstruction sets name their required sidecars in the
    ///   completion so the host knows which fingerprints authorize a skip.
    ///
    /// The default implementation is a truthful no-boundary fallback: it
    /// delegates to `scan_with_callback()` and never invokes the hooks,
    /// rather than fabricating guessed file boundaries.
    fn scan_with_source_boundaries(
        &self,
        ctx: &ScanContext,
        hooks: &mut SourceScanHooks<'_>,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let _ = hooks;
        self.scan_with_callback(ctx, on_conversation)
    }
}
