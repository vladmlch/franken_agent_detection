//! Normalized types for representing agent conversations.
//!
//! These are the lingua franca types that ALL connectors produce.
//! Any tool (not just cass) can use these types to work with agent session data.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// High-level detection status for a connector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectionResult {
    pub detected: bool,
    pub evidence: Vec<String>,
    pub root_paths: Vec<PathBuf>,
}

impl DetectionResult {
    #[must_use]
    pub const fn not_found() -> Self {
        Self {
            detected: false,
            evidence: Vec::new(),
            root_paths: Vec::new(),
        }
    }
}

/// Normalized conversation emitted by connectors.
#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedConversation {
    pub agent_slug: String,
    pub external_id: Option<String>,
    pub title: Option<String>,
    pub workspace: Option<PathBuf>,
    pub source_path: PathBuf,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub metadata: serde_json::Value,
    pub messages: Vec<NormalizedMessage>,
}

#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedMessage {
    pub idx: i64,
    pub role: String,
    pub author: Option<String>,
    pub created_at: Option<i64>,
    pub content: String,
    pub extra: serde_json::Value,
    pub snippets: Vec<NormalizedSnippet>,
    /// Structured tool/skill invocations extracted from this message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invocations: Vec<NormalizedInvocation>,
}

/// A single tool or skill invocation within a message.
#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizedInvocation {
    /// Classification: `"tool"` or `"skill"`.
    pub kind: String,
    /// Canonical searchable name (e.g. `"github-prs"`, `"Read"`, `"bash"`).
    /// For wrapper tools like Amp's `skill("github-prs")`, this is the
    /// unwrapped semantic name, not `"skill"`.
    pub name: String,
    /// Original tool name when different from `name` (e.g. `"skill"` for
    /// Amp skill wrapper calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_name: Option<String>,
    /// Provider-assigned call ID, useful for joining with tool results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Raw input/arguments passed to the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<serde_json::Value>,
}

#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedSnippet {
    pub file_path: Option<PathBuf>,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    pub language: Option<String>,
    pub snippet_text: Option<String>,
}

/// Re-assign sequential indices to messages starting from 0.
/// Use this after filtering or sorting messages to ensure idx values are contiguous.
#[cfg(feature = "normalized")]
#[inline]
pub fn reindex_messages(messages: &mut [NormalizedMessage]) {
    for (i, msg) in messages.iter_mut().enumerate() {
        msg.idx = i64::try_from(i).unwrap_or(i64::MAX);
    }
}

// -------------------------------------------------------------------------
// Scan & provenance types (feature-gated behind `normalized`)
// -------------------------------------------------------------------------

/// The default source ID for local conversations.
#[cfg(feature = "normalized")]
pub const LOCAL_SOURCE_ID: &str = "local";

/// The kind/type of a source.
#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// Local machine (default).
    #[default]
    Local,
    /// Remote machine via SSH.
    Ssh,
}

#[cfg(feature = "normalized")]
impl SourceKind {
    /// Returns true if this is a remote source kind.
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        !matches!(self, Self::Local)
    }

    /// Get the string representation.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ssh => "ssh",
        }
    }

    /// Parse from string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "local" => Some(Self::Local),
            "ssh" => Some(Self::Ssh),
            _ => None,
        }
    }
}

#[cfg(feature = "normalized")]
impl std::fmt::Display for SourceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Per-conversation provenance metadata.
#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Origin {
    /// References Source.id.
    pub source_id: String,
    /// Denormalized source kind for convenience.
    pub kind: SourceKind,
    /// Display host label (may differ from source's `host_label`).
    pub host: Option<String>,
}

#[cfg(feature = "normalized")]
impl Origin {
    /// Create an origin for local conversations.
    #[must_use]
    pub fn local() -> Self {
        Self {
            source_id: LOCAL_SOURCE_ID.to_string(),
            kind: SourceKind::Local,
            host: None,
        }
    }

    /// Create an origin for remote conversations.
    #[must_use]
    pub fn remote(source_id: impl Into<String>) -> Self {
        let id = source_id.into();
        Self {
            source_id: id.clone(),
            kind: SourceKind::Ssh,
            host: Some(id),
        }
    }

    /// Create an origin for remote conversations with explicit host label.
    #[must_use]
    pub fn remote_with_host(source_id: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            kind: SourceKind::Ssh,
            host: Some(host.into()),
        }
    }

    /// Check if this origin is from a remote source.
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        self.kind.is_remote()
    }

    /// Check if this origin is local.
    ///
    /// Like [`Origin::is_remote`], this is kind-based: any origin whose
    /// `kind` is [`SourceKind::Local`] is local, including named local
    /// sources whose `source_id` differs from [`LOCAL_SOURCE_ID`]. Callers
    /// that specifically need the default local source should compare
    /// `source_id == LOCAL_SOURCE_ID` explicitly.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self.kind, SourceKind::Local)
    }

    /// Get a display label for this origin.
    #[must_use]
    pub fn display_label(&self) -> String {
        match (&self.host, &self.kind) {
            (Some(host), SourceKind::Ssh) => format!("{host} (remote)"),
            (Some(host), SourceKind::Local) => host.clone(),
            (None, SourceKind::Local) => "local".to_string(),
            (None, SourceKind::Ssh) => format!("{} (remote)", self.source_id),
        }
    }

    /// Get a short display label (just the identifier, no suffix).
    #[must_use]
    pub fn short_label(&self) -> &str {
        self.host.as_deref().unwrap_or(&self.source_id)
    }
}

#[cfg(feature = "normalized")]
impl Default for Origin {
    fn default() -> Self {
        Self::local()
    }
}

#[cfg(feature = "normalized")]
#[must_use]
pub fn agent_name_matches_filter(allowed: &str, actual: &str) -> bool {
    let norm_allowed = allowed.trim().to_ascii_lowercase();
    let norm_actual = actual.trim().to_ascii_lowercase();
    if norm_allowed.replace('-', "_") == norm_actual.replace('-', "_") {
        return true;
    }
    // Preserve sub-agent specificity when the filter explicitly qualifies a
    // sub-agent (e.g. `allowed = "openclaw/main"` must not match
    // `actual = "openclaw/coder"`), while allowing connector-level filters
    // (`allowed = "openclaw"`) to match any `actual = "openclaw/<agent>"`.
    if norm_allowed.contains('/') {
        return false;
    }
    match (
        crate::canonical_connector_slug(&norm_allowed),
        crate::canonical_connector_slug(&norm_actual),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// A single path mapping rule for rewriting paths.
#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathMapping {
    /// Source path prefix to match.
    pub from: String,
    /// Target path prefix to replace with.
    pub to: String,
    /// Optional: only apply this mapping for specific agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
}

#[cfg(feature = "normalized")]
impl PathMapping {
    /// Create a new path mapping.
    #[must_use]
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            agents: None,
        }
    }

    /// Create a new path mapping with agent filter.
    #[must_use]
    pub fn with_agents(
        from: impl Into<String>,
        to: impl Into<String>,
        agents: Vec<String>,
    ) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            agents: Some(agents),
        }
    }

    /// Apply this mapping to a path if it matches.
    #[must_use]
    pub fn apply(&self, path: &str) -> Option<String> {
        if path == self.from {
            return Some(self.to.clone());
        }

        if !path.starts_with(&self.from) {
            return None;
        }

        let rest = &path[self.from.len()..];
        let from_ends_with_sep = self.from.ends_with('/') || self.from.ends_with('\\');
        let rest_starts_with_sep = rest.starts_with(['/', '\\']);

        // Boundary check: the match must land on a path separator on at
        // least one side, otherwise we'd be matching a filename substring
        // (e.g. `from="/a"` vs `path="/ab"`).
        if !from_ends_with_sep && !rest_starts_with_sep {
            return None;
        }

        let to_ends_with_sep = self.to.ends_with('/') || self.to.ends_with('\\');

        // Emit exactly one separator at the splice, regardless of which
        // side carried it:
        //
        //   to_sep   rest_sep   action
        //   ------   --------   -------------------------------------
        //   true     true       drop the leading sep from `rest`
        //   true     false      concatenate — `to` already has the sep
        //   false    true       concatenate — `rest` carries the sep
        //   false    false      insert a sep; `from` must have had one
        //                       (by the boundary check), so use the same
        //                       flavor it used.
        //
        // Without this, `from="/a"`, `to="/b/"`, `path="/a/file"` used to
        // produce `"/b//file"` because `to` ended with `/` and `rest`
        // began with `/`, and the old branch-shape only inserted a
        // separator when `from` had ended with one. Double-separator
        // output canonicalizes identically under POSIX but breaks
        // string-based path-equality checks in downstream consumers.
        let rewritten = match (to_ends_with_sep, rest_starts_with_sep) {
            (true, true) => format!("{}{}", self.to, &rest[1..]),
            (true, false) | (false, true) => format!("{}{}", self.to, rest),
            (false, false) => {
                let sep = if self.from.ends_with('\\') { '\\' } else { '/' };
                format!("{}{}{}", self.to, sep, rest)
            }
        };
        Some(rewritten)
    }

    /// Check if this mapping applies to a given agent.
    #[must_use]
    pub fn applies_to_agent(&self, agent: Option<&str>) -> bool {
        match (&self.agents, agent) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(agents), Some(a)) => agents
                .iter()
                .any(|allowed| agent_name_matches_filter(allowed, a)),
        }
    }
}

/// Platform hint for choosing default paths.
#[cfg(feature = "normalized")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Macos,
    Linux,
    Windows,
}

#[cfg(feature = "normalized")]
impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Macos => write!(f, "macos"),
            Self::Linux => write!(f, "linux"),
            Self::Windows => write!(f, "windows"),
        }
    }
}

#[cfg(test)]
mod detection_tests {
    use super::*;

    #[test]
    fn detection_result_serde_roundtrip() {
        let empty = DetectionResult::not_found();
        let empty_json = serde_json::to_string(&empty).unwrap();
        assert_eq!(
            empty_json,
            r#"{"detected":false,"evidence":[],"root_paths":[]}"#
        );
        let decoded_empty: DetectionResult = serde_json::from_str(&empty_json).unwrap();
        assert!(!decoded_empty.detected);
        assert!(decoded_empty.evidence.is_empty());
        assert!(decoded_empty.root_paths.is_empty());

        let found = DetectionResult {
            detected: true,
            evidence: vec!["found config".to_string()],
            root_paths: vec![PathBuf::from("/tmp/agent")],
        };
        let found_json = serde_json::to_string(&found).unwrap();
        assert_eq!(
            found_json,
            r#"{"detected":true,"evidence":["found config"],"root_paths":["/tmp/agent"]}"#
        );
        let decoded_found: DetectionResult = serde_json::from_str(&found_json).unwrap();
        assert!(decoded_found.detected);
        assert_eq!(decoded_found.evidence, found.evidence);
        assert_eq!(decoded_found.root_paths, found.root_paths);
    }
}

#[cfg(all(test, feature = "normalized"))]
mod tests {
    use super::*;

    #[test]
    fn default_local_origin_is_local_not_remote() {
        let origin = Origin::local();
        assert!(origin.is_local());
        assert!(!origin.is_remote());
        assert_eq!(origin.source_id, LOCAL_SOURCE_ID);
    }

    #[test]
    fn named_local_kind_origin_is_local_not_remote() {
        // Regression for issue #23: a named local source (source_id !=
        // LOCAL_SOURCE_ID but kind == Local) must classify as local, matching
        // the kind-based semantics of `is_remote`.
        let origin = Origin {
            source_id: "backup-local".to_string(),
            kind: SourceKind::Local,
            host: None,
        };
        assert!(origin.is_local());
        assert!(!origin.is_remote());
    }

    #[test]
    fn remote_origin_is_remote_not_local() {
        let origin = Origin::remote("workstation");
        assert!(origin.is_remote());
        assert!(!origin.is_local());
    }

    #[test]
    fn source_kind_serde_roundtrip() {
        assert_eq!(
            serde_json::to_string(&SourceKind::Local).unwrap(),
            "\"local\""
        );
        assert_eq!(serde_json::to_string(&SourceKind::Ssh).unwrap(), "\"ssh\"");
        assert_eq!(
            serde_json::from_str::<SourceKind>("\"local\"").unwrap(),
            SourceKind::Local
        );
        assert_eq!(
            serde_json::from_str::<SourceKind>("\"ssh\"").unwrap(),
            SourceKind::Ssh
        );
        assert_eq!(SourceKind::default(), SourceKind::Local);
    }

    #[test]
    fn origin_serde_roundtrip() {
        let local = Origin::default();
        let local_json = serde_json::to_string(&local).unwrap();
        assert_eq!(
            local_json,
            r#"{"source_id":"local","kind":"local","host":null}"#
        );
        assert_eq!(serde_json::from_str::<Origin>(&local_json).unwrap(), local);

        let remote = Origin::remote_with_host("srv-1", "buildbox");
        let remote_json = serde_json::to_string(&remote).unwrap();
        assert_eq!(
            remote_json,
            r#"{"source_id":"srv-1","kind":"ssh","host":"buildbox"}"#
        );
        assert_eq!(
            serde_json::from_str::<Origin>(&remote_json).unwrap(),
            remote
        );
    }

    #[test]
    fn path_mapping_serde_roundtrip_skips_none_agents() {
        let plain = PathMapping::new("/a", "/b");
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert_eq!(plain_json, r#"{"from":"/a","to":"/b"}"#);
        assert_eq!(
            serde_json::from_str::<PathMapping>(&plain_json).unwrap(),
            plain
        );

        let filtered = PathMapping::with_agents("/a", "/b", vec!["claude".to_string()]);
        let filtered_json = serde_json::to_string(&filtered).unwrap();
        assert_eq!(
            filtered_json,
            r#"{"from":"/a","to":"/b","agents":["claude"]}"#
        );
        assert_eq!(
            serde_json::from_str::<PathMapping>(&filtered_json).unwrap(),
            filtered
        );
    }

    #[test]
    fn platform_serde_roundtrip() {
        assert_eq!(
            serde_json::to_string(&Platform::Macos).unwrap(),
            "\"macos\""
        );
        assert_eq!(
            serde_json::to_string(&Platform::Linux).unwrap(),
            "\"linux\""
        );
        assert_eq!(
            serde_json::to_string(&Platform::Windows).unwrap(),
            "\"windows\""
        );
        assert_eq!(
            serde_json::from_str::<Platform>("\"macos\"").unwrap(),
            Platform::Macos
        );
        assert_eq!(
            serde_json::from_str::<Platform>("\"linux\"").unwrap(),
            Platform::Linux
        );
        assert_eq!(
            serde_json::from_str::<Platform>("\"windows\"").unwrap(),
            Platform::Windows
        );
    }

    #[test]
    fn normalized_snippet_serde_roundtrip() {
        let snippet = NormalizedSnippet {
            file_path: Some(PathBuf::from("src/lib.rs")),
            start_line: Some(10),
            end_line: Some(20),
            language: Some("rust".to_string()),
            snippet_text: Some("fn main() {}".to_string()),
        };
        let json = serde_json::to_string(&snippet).unwrap();
        assert_eq!(
            json,
            r#"{"file_path":"src/lib.rs","start_line":10,"end_line":20,"language":"rust","snippet_text":"fn main() {}"}"#
        );
        let decoded: NormalizedSnippet = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.file_path, snippet.file_path);
        assert_eq!(decoded.start_line, snippet.start_line);
        assert_eq!(decoded.end_line, snippet.end_line);
        assert_eq!(decoded.language, snippet.language);
        assert_eq!(decoded.snippet_text, snippet.snippet_text);
    }

    #[test]
    fn normalized_invocation_serde_roundtrip_skips_none_fields() {
        let minimal = NormalizedInvocation {
            kind: "tool".to_string(),
            name: "Read".to_string(),
            raw_name: None,
            call_id: None,
            arguments: None,
        };
        let minimal_json = serde_json::to_string(&minimal).unwrap();
        assert_eq!(minimal_json, r#"{"kind":"tool","name":"Read"}"#);
        assert_eq!(
            serde_json::from_str::<NormalizedInvocation>(&minimal_json).unwrap(),
            minimal
        );

        let full = NormalizedInvocation {
            kind: "skill".to_string(),
            name: "github-prs".to_string(),
            raw_name: Some("skill".to_string()),
            call_id: Some("call_123".to_string()),
            arguments: Some(serde_json::json!({"repo": "cass"})),
        };
        let full_json = serde_json::to_string(&full).unwrap();
        assert_eq!(
            full_json,
            r#"{"kind":"skill","name":"github-prs","raw_name":"skill","call_id":"call_123","arguments":{"repo":"cass"}}"#
        );
        assert_eq!(
            serde_json::from_str::<NormalizedInvocation>(&full_json).unwrap(),
            full
        );
    }

    #[test]
    fn normalized_message_serde_roundtrip_skips_empty_invocations() {
        let msg = NormalizedMessage {
            idx: 0,
            role: "assistant".to_string(),
            author: Some("claude".to_string()),
            created_at: Some(1_700_000_000),
            content: "hello".to_string(),
            extra: serde_json::json!({}),
            snippets: Vec::new(),
            invocations: Vec::new(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(
            json,
            r#"{"idx":0,"role":"assistant","author":"claude","created_at":1700000000,"content":"hello","extra":{},"snippets":[]}"#
        );
        let decoded: NormalizedMessage = serde_json::from_str(&json).unwrap();
        assert!(decoded.invocations.is_empty());
        assert_eq!(decoded.idx, 0);
        assert_eq!(decoded.content, "hello");
    }

    #[test]
    fn normalized_conversation_serde_roundtrip() {
        let conv = NormalizedConversation {
            agent_slug: "codex".to_string(),
            external_id: Some("ext-1".to_string()),
            title: Some("Test".to_string()),
            workspace: Some(PathBuf::from("/workspace")),
            source_path: PathBuf::from("/home/user/.codex/session.jsonl"),
            started_at: Some(100),
            ended_at: Some(200),
            metadata: serde_json::json!({"k": "v"}),
            messages: vec![NormalizedMessage {
                idx: 0,
                role: "user".to_string(),
                author: None,
                created_at: Some(100),
                content: "hi".to_string(),
                extra: serde_json::Value::Null,
                snippets: Vec::new(),
                invocations: vec![NormalizedInvocation {
                    kind: "tool".to_string(),
                    name: "bash".to_string(),
                    raw_name: None,
                    call_id: None,
                    arguments: None,
                }],
            }],
        };
        let json = serde_json::to_string(&conv).unwrap();
        let decoded: NormalizedConversation = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.agent_slug, conv.agent_slug);
        assert_eq!(decoded.external_id, conv.external_id);
        assert_eq!(decoded.title, conv.title);
        assert_eq!(decoded.workspace, conv.workspace);
        assert_eq!(decoded.source_path, conv.source_path);
        assert_eq!(decoded.started_at, conv.started_at);
        assert_eq!(decoded.ended_at, conv.ended_at);
        assert_eq!(decoded.metadata, conv.metadata);
        assert_eq!(decoded.messages.len(), 1);
        assert_eq!(
            decoded.messages[0].invocations,
            conv.messages[0].invocations
        );
    }
}
