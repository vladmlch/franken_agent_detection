mod completed_items;
mod discovery;
mod parse;
mod reader;
mod response_items;
mod segments;
mod subagent;
#[cfg(test)]
mod tests_core;
#[cfg(test)]
mod tests_edge_subagent;
mod token_usage_accumulation;
mod user_prompts;

pub use reader::{
    codex_rollout_byte_budget, is_compressed_rollout, rollout_session_path,
    set_codex_rollout_byte_budget,
};
#[cfg(feature = "codex-zstd")]
pub use reader::{compressed_rollout_declared_len, decompressed_rollout};

use std::path::Path;

use anyhow::Result;

use discovery::{scan_codex_with_callback, scan_codex_with_hooks};

use franken_agent_discovery::franken_detection_for_connector;
use franken_agent_scan_core::{Connector, DiscoveredSourceFile, ScanContext, SourceScanHooks};
use franken_agent_types::{DetectionResult, NormalizedConversation};

pub struct CodexConnector {
    incomplete_tail_recovery: Option<fn(&Path) -> bool>,
}

impl Default for CodexConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexConnector {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            incomplete_tail_recovery: None,
        }
    }

    /// Let the host decide whether an incomplete final JSONL record belongs to
    /// an inactive source whose complete records may be retained.
    #[must_use]
    pub const fn with_incomplete_tail_recovery(mut self, recovery: fn(&Path) -> bool) -> Self {
        self.incomplete_tail_recovery = Some(recovery);
        self
    }
}

impl Connector for CodexConnector {
    fn detect(&self) -> DetectionResult {
        franken_detection_for_connector("codex").unwrap_or_else(DetectionResult::not_found)
    }

    fn scan(&self, ctx: &ScanContext) -> Result<Vec<NormalizedConversation>> {
        let mut convs = Vec::new();
        scan_codex_with_callback(ctx, self.incomplete_tail_recovery, &mut |conv| {
            convs.push(conv);
            Ok(())
        })?;
        Ok(convs)
    }

    fn supports_streaming_scan(&self) -> bool {
        true
    }

    fn discover_source_files(&self, ctx: &ScanContext) -> Result<Vec<DiscoveredSourceFile>> {
        Self::discover_sources(ctx)
    }

    fn scan_with_callback(
        &self,
        ctx: &ScanContext,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> Result<()>,
    ) -> Result<()> {
        scan_codex_with_callback(ctx, self.incomplete_tail_recovery, on_conversation)
    }

    fn supports_source_boundaries(&self) -> bool {
        true
    }

    fn scan_with_source_boundaries(
        &self,
        ctx: &ScanContext,
        hooks: &mut SourceScanHooks<'_>,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> Result<()>,
    ) -> Result<()> {
        scan_codex_with_hooks(ctx, hooks, self.incomplete_tail_recovery, on_conversation)
    }
}
