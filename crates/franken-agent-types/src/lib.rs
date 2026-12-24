//! Shared types and canonical connector slugs for `franken-agent-detection`.
//!
//! ## Always-on (MSRV 1.85, no `serde_json` dependency)
//!
//! - [`DetectionResult`]
//! - [`KNOWN_CONNECTORS`]
//! - [`canonical_connector_slug`]
//!
//! ## Feature `normalized` (enables `serde_json`)
//!
//! - [`NormalizedConversation`], [`NormalizedMessage`], [`NormalizedInvocation`],
//!   [`NormalizedSnippet`], [`reindex_messages`]
//! - [`LOCAL_SOURCE_ID`], [`SourceKind`], [`Origin`], [`PathMapping`], [`Platform`]
//! - [`agent_name_matches_filter`]

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::uninlined_format_args, clippy::redundant_clone))]

pub mod slugs;
pub mod types;

pub use slugs::{KNOWN_CONNECTORS, canonical_connector_slug};
pub use types::DetectionResult;

#[cfg(feature = "normalized")]
pub use types::{
    LOCAL_SOURCE_ID, NormalizedConversation, NormalizedInvocation, NormalizedMessage,
    NormalizedSnippet, Origin, PathMapping, Platform, SourceKind, agent_name_matches_filter,
    reindex_messages,
};
