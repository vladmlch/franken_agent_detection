//! Canonical connector slugs and alias resolution.

/// The 10 canonical connector slugs supported by `franken-agent-detection`.
pub const KNOWN_CONNECTORS: &[&str] = &[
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
];

/// Resolve any known connector slug, alias, or emitted conversation `agent_slug`
/// to its canonical entry in [`KNOWN_CONNECTORS`].
#[must_use]
pub fn canonical_connector_slug(slug: &str) -> Option<&'static str> {
    let trimmed = slug.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "antigravity" | "agy" | "antigravity-cli" | "antigravity-ide" => Some("antigravity"),
        "chatgpt" | "chat-gpt" | "chatgpt-desktop" => Some("chatgpt"),
        // The connector emits `agent_slug = "claude_code"`; the registry's
        // public slug stays `claude`. Both must resolve.
        "claude" | "claude-code" | "claude_code" => Some("claude"),
        "codex" | "codex-cli" => Some("codex"),
        "cursor" => Some("cursor"),
        "devin" | "devin-cli" => Some("devin"),
        "gemini" | "gemini-cli" => Some("gemini"),
        "opencode" | "open-code" => Some("opencode"),
        "qoder" | "qoder-cli" | "qoder_cli" | "qoder-cn" | "qoder_cn" | "qoderwork" => {
            Some("qoder")
        }
        "qwen" | "qwen-code" | "qwen-cli" => Some("qwen"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_connectors_contains_exact_ten_canonical_slugs() {
        assert_eq!(KNOWN_CONNECTORS.len(), 10);
        for slug in KNOWN_CONNECTORS {
            assert_eq!(canonical_connector_slug(slug), Some(*slug));
        }
    }

    #[test]
    fn canonical_connector_slug_resolves_aliases_and_case() {
        assert_eq!(canonical_connector_slug("  AGY "), Some("antigravity"));
        assert_eq!(
            canonical_connector_slug("antigravity-cli"),
            Some("antigravity")
        );
        assert_eq!(
            canonical_connector_slug("antigravity-ide"),
            Some("antigravity")
        );
        assert_eq!(canonical_connector_slug("chat-gpt"), Some("chatgpt"));
        assert_eq!(canonical_connector_slug("chatgpt-desktop"), Some("chatgpt"));
        assert_eq!(canonical_connector_slug("claude_code"), Some("claude"));
        assert_eq!(canonical_connector_slug("Claude-Code"), Some("claude"));
        assert_eq!(canonical_connector_slug("codex-cli"), Some("codex"));
        assert_eq!(canonical_connector_slug("cursor"), Some("cursor"));
        assert_eq!(canonical_connector_slug("devin-cli"), Some("devin"));
        assert_eq!(canonical_connector_slug("gemini-cli"), Some("gemini"));
        assert_eq!(canonical_connector_slug("open-code"), Some("opencode"));
        assert_eq!(canonical_connector_slug("qoder-cli"), Some("qoder"));
        assert_eq!(canonical_connector_slug("qoder_cli"), Some("qoder"));
        assert_eq!(canonical_connector_slug("qoder-cn"), Some("qoder"));
        assert_eq!(canonical_connector_slug("qoder_cn"), Some("qoder"));
        assert_eq!(canonical_connector_slug("qoderwork"), Some("qoder"));
        assert_eq!(canonical_connector_slug("qwen-code"), Some("qwen"));
        assert_eq!(canonical_connector_slug("qwen-cli"), Some("qwen"));
        assert_eq!(canonical_connector_slug(""), None);
        assert_eq!(canonical_connector_slug("   "), None);
        assert_eq!(canonical_connector_slug("unknown-agent"), None);
    }

    #[test]
    fn canonical_connector_slug_serde_roundtrip() {
        let slug = canonical_connector_slug("claude_code").unwrap();
        let json = serde_json::to_string(&slug).unwrap();
        assert_eq!(json, "\"claude\"");
        let parsed: String = serde_json::from_str(&json).unwrap();
        assert_eq!(canonical_connector_slug(&parsed), Some("claude"));
    }
}
