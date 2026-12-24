//! Normalized types for representing agent conversations.
//!
//! These are the lingua franca types that ALL connectors produce.
//! Any tool (not just cass) can use these types to work with agent session data.

pub use franken_agent_types::DetectionResult;

#[cfg(feature = "connectors")]
pub use franken_agent_types::{
    LOCAL_SOURCE_ID, NormalizedConversation, NormalizedInvocation, NormalizedMessage,
    NormalizedSnippet, Origin, PathMapping, Platform, SourceKind, agent_name_matches_filter,
    reindex_messages,
};
