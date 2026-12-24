//! Prefix trie for workspace path rewriting.

use franken_agent_types::{PathMapping, agent_name_matches_filter};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// A mapping entry stored at trie nodes.
#[derive(Debug, Clone)]
struct TrieMapping {
    mapping: PathMapping,
}

impl TrieMapping {
    fn applies_to_agent(&self, agent: Option<&str>) -> bool {
        match (&self.mapping.agents, agent) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(agents), Some(a)) => agents
                .iter()
                .any(|allowed| agent_name_matches_filter(allowed, a)),
        }
    }
}

/// Trie node for exact path-prefix matching.
#[derive(Debug, Default)]
struct PathTrieNode {
    /// Children indexed by the next byte of the exact source prefix.
    children: HashMap<u8, Self>,
    /// Mappings at this node (multiple mappings can share a prefix with different agent filters).
    mappings: Vec<TrieMapping>,
}

/// Prefix trie optimized for workspace path rewriting.
///
/// Provides O(k) lookup where k is the path depth, instead of O(n) where n is
/// the number of mappings.
#[derive(Debug, Default)]
pub struct PathTrie {
    root: PathTrieNode,
    /// Lookup count for observability.
    lookup_count: AtomicU64,
    /// Hit count (successful rewrites) for observability.
    hit_count: AtomicU64,
}

impl PathTrie {
    /// Create a new empty trie.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a trie from a list of path mappings.
    #[must_use]
    pub fn from_mappings(mappings: &[PathMapping]) -> Self {
        let mut trie = Self::new();
        for mapping in mappings {
            trie.insert(&mapping.from, &mapping.to, mapping.agents.clone());
        }
        trie
    }

    /// Insert a path mapping into the trie.
    pub fn insert(&mut self, from: &str, to: &str, agents: Option<Vec<String>>) {
        let mut current = &mut self.root;

        for byte in from.bytes() {
            current = current.children.entry(byte).or_default();
        }

        current.mappings.push(TrieMapping {
            mapping: PathMapping {
                from: from.to_string(),
                to: to.to_string(),
                agents,
            },
        });
    }

    /// Lookup and rewrite a path using longest-prefix matching.
    #[must_use]
    pub fn lookup(&self, path: &str, agent: Option<&str>) -> String {
        self.lookup_count.fetch_add(1, Ordering::Relaxed);

        // Every rewrite rule that can match `path` is an exact byte prefix of
        // it. Keep the nodes along that prefix walk, then inspect them from
        // longest to shortest. This is the same ordering as the linear
        // implementation's stable descending-length sort: equal-length rules
        // can only collide at the same node, where insertion order is
        // preserved, and a rule whose boundary check fails falls through to
        // the next applicable rule instead of being rewritten incorrectly.
        let mut prefix_nodes = vec![&self.root];
        let mut current = &self.root;
        for byte in path.bytes() {
            match current.children.get(&byte) {
                Some(child) => {
                    current = child;
                    prefix_nodes.push(current);
                }
                None => break,
            }
        }

        for node in prefix_nodes.iter().rev() {
            for candidate in &node.mappings {
                if candidate.applies_to_agent(agent) {
                    if let Some(rewritten) = candidate.mapping.apply(path) {
                        self.hit_count.fetch_add(1, Ordering::Relaxed);
                        return rewritten;
                    }
                }
            }
        }

        path.to_string()
    }

    /// Get lookup statistics for observability.
    #[must_use]
    pub fn stats(&self) -> (u64, u64) {
        (
            self.lookup_count.load(Ordering::Relaxed),
            self.hit_count.load(Ordering::Relaxed),
        )
    }

    /// Check if the trie is empty (no mappings).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root.children.is_empty() && self.root.mappings.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::ScanRoot;
    use std::path::PathBuf;

    fn linear_lookup(mappings: &[PathMapping], path: &str, agent: Option<&str>) -> String {
        let mut root = ScanRoot::local(PathBuf::from("/"));
        for mapping in mappings {
            root = root.with_mapping(mapping.clone());
        }
        root.rewrite_workspace_linear(path, agent)
    }

    fn strings_up_to(max_len: usize) -> Vec<String> {
        let atoms = ["/", "\\", "a"];
        let mut out = vec![String::new()];
        let mut level = vec![String::new()];
        for _ in 0..max_len {
            let mut next = Vec::new();
            for prefix in &level {
                for atom in atoms {
                    next.push(format!("{prefix}{atom}"));
                }
            }
            out.extend(next.iter().cloned());
            level = next;
        }
        out
    }

    #[test]
    fn path_trie_matches_linear_on_counterexample_table() {
        let mapping_sets: Vec<Vec<PathMapping>> = vec![
            vec![PathMapping::new("", "/root")],
            vec![PathMapping::new("/", "/root")],
            vec![
                PathMapping::new("/a", "/bad"),
                PathMapping::new("/", "/root"),
            ],
            vec![
                PathMapping::new("/a//b", "/double"),
                PathMapping::new("/a/b", "/single"),
            ],
            vec![
                PathMapping::new("/a/", "/trailing-from"),
                PathMapping::new("/a", "/plain"),
            ],
            vec![
                PathMapping::new("/dup", "/first"),
                PathMapping::new("/dup", "/second"),
            ],
            vec![
                PathMapping::with_agents("/dup", "/claude", vec!["claude_code".to_string()]),
                PathMapping::with_agents("/dup", "/codex", vec!["codex".to_string()]),
                PathMapping::new("/dup", "/fallback"),
                PathMapping::new("/dup/deep", "/deep-fallback"),
            ],
            vec![
                PathMapping::new("C:\\Users\\remote", "D:\\local"),
                PathMapping::new("C:\\Users\\remote\\", "D:\\local-trailing"),
            ],
        ];
        let paths = [
            "",
            "/",
            "\\",
            "a",
            "a/",
            "a\\",
            "a/b",
            "a\\b",
            "ab",
            "/ab",
            "/a",
            "/a/",
            "/a//",
            "/a/b",
            "/a\\b",
            "//a/b",
            "/a//b/c",
            "/a/b/c/",
            "/dup",
            "/dup/",
            "/dup/deep",
            "/dup/deep/x",
            "relative/path",
            "C:\\Users\\remote\\project\\file.rs",
            "C:\\Users\\remote/project\\mixed",
            "/unicode/✓/path",
        ];
        let agents = [None, Some("claude_code"), Some("codex"), Some("other")];

        for mappings in &mapping_sets {
            let trie = PathTrie::from_mappings(mappings);
            for path in paths {
                for agent in agents {
                    assert_eq!(
                        trie.lookup(path, agent),
                        linear_lookup(mappings, path, agent),
                        "trie and linear differ for mappings {mappings:?}, path {path:?}, agent {agent:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn path_trie_matches_linear_over_generated_separator_prefix_matrix() {
        let prefixes = strings_up_to(2);
        let inputs = strings_up_to(3);
        let targets = ["/target", "/target/", "D:\\target", "D:\\target\\"];

        for from in &prefixes {
            for target in targets {
                let mappings = vec![PathMapping::new(from, target)];
                let trie = PathTrie::from_mappings(&mappings);
                for path in &inputs {
                    assert_eq!(
                        trie.lookup(path, None),
                        linear_lookup(&mappings, path, None),
                        "single-rule mismatch: from={from:?}, target={target:?}, path={path:?}"
                    );
                }
            }
        }

        for first_from in &prefixes {
            for second_from in &prefixes {
                let mappings = vec![
                    PathMapping::new(first_from, "/first"),
                    PathMapping::new(second_from, "/second"),
                ];
                let trie = PathTrie::from_mappings(&mappings);
                for path in &inputs {
                    assert_eq!(
                        trie.lookup(path, None),
                        linear_lookup(&mappings, path, None),
                        "two-rule mismatch: first={first_from:?}, second={second_from:?}, path={path:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn path_trie_empty_lookup() {
        let trie = PathTrie::new();
        assert_eq!(
            trie.lookup("/home/user/project", None),
            "/home/user/project"
        );
        assert!(trie.is_empty());
    }

    #[test]
    fn path_trie_simple_rewrite() {
        let mut trie = PathTrie::new();
        trie.insert("/remote/home", "/local/home", None);
        assert_eq!(
            trie.lookup("/remote/home/project/file.rs", None),
            "/local/home/project/file.rs"
        );
    }

    #[test]
    fn path_trie_exact_match() {
        let mut trie = PathTrie::new();
        trie.insert("/remote/home", "/local/home", None);
        assert_eq!(trie.lookup("/remote/home", None), "/local/home");
    }

    #[test]
    fn path_trie_no_match() {
        let mut trie = PathTrie::new();
        trie.insert("/remote/home", "/local/home", None);
        assert_eq!(trie.lookup("/other/path", None), "/other/path");
    }

    #[test]
    fn path_trie_longest_prefix_match() {
        let mut trie = PathTrie::new();
        trie.insert("/remote", "/base", None);
        trie.insert("/remote/home/user", "/local/user", None);

        // Should match the deeper prefix
        assert_eq!(
            trie.lookup("/remote/home/user/project", None),
            "/local/user/project"
        );
        // Should match the shallower prefix
        assert_eq!(trie.lookup("/remote/other/path", None), "/base/other/path");
    }

    #[test]
    fn path_trie_agent_filter() {
        let mut trie = PathTrie::new();
        trie.insert(
            "/remote/home",
            "/local/claude",
            Some(vec!["claude_code".to_string()]),
        );
        trie.insert(
            "/remote/home",
            "/local/codex",
            Some(vec!["codex".to_string()]),
        );

        assert_eq!(
            trie.lookup("/remote/home/project", Some("claude_code")),
            "/local/claude/project"
        );
        assert_eq!(
            trie.lookup("/remote/home/project", Some("codex")),
            "/local/codex/project"
        );
        // None agent should not match agent-specific mappings
        assert_eq!(
            trie.lookup("/remote/home/project", None),
            "/remote/home/project"
        );
    }

    #[test]
    fn path_trie_agent_filter_matches_hyphenated_and_underscored_aliases() {
        let mut trie = PathTrie::new();
        trie.insert(
            "/remote/home",
            "/local/hyphen",
            Some(vec!["claude-code".to_string()]),
        );
        trie.insert(
            "/remote/other",
            "/local/underscore",
            Some(vec!["claude_code".to_string()]),
        );

        assert_eq!(
            trie.lookup("/remote/home/project", Some("claude_code")),
            "/local/hyphen/project"
        );
        assert_eq!(
            trie.lookup("/remote/other/project", Some("claude-code")),
            "/local/underscore/project"
        );
        // Canonical connector slug ("claude") also matches emitted "claude_code".
        assert_eq!(
            trie.lookup("/remote/other/project", Some("claude")),
            "/local/underscore/project"
        );
    }

    #[test]
    fn path_trie_agent_filter_matches_canonical_connector_aliases_and_subagents() {
        let mut trie = PathTrie::new();
        trie.insert(
            "/remote/codex",
            "/local/codex",
            Some(vec!["codex-cli".to_string()]),
        );
        trie.insert(
            "/remote/codex-main",
            "/local/codex-main",
            Some(vec!["codex/main".to_string()]),
        );
        trie.insert(
            "/remote/qoder",
            "/local/qoder",
            Some(vec!["qoderwork".to_string()]),
        );
        trie.insert("/remote/agy", "/local/agy", Some(vec!["agy".to_string()]));

        // Canonical alias "codex-cli" matches emitted "codex".
        assert_eq!(
            trie.lookup("/remote/codex/proj", Some("codex")),
            "/local/codex/proj"
        );
        // Subagent-qualified "codex/main" matches only "codex/main", not "codex/coder".
        assert_eq!(
            trie.lookup("/remote/codex-main/proj", Some("codex/main")),
            "/local/codex-main/proj"
        );
        assert_eq!(
            trie.lookup("/remote/codex-main/proj", Some("codex/coder")),
            "/remote/codex-main/proj"
        );
        // "qoderwork" alias matches "qoder" and "qoder-cli".
        assert_eq!(
            trie.lookup("/remote/qoder/proj", Some("qoder")),
            "/local/qoder/proj"
        );
        assert_eq!(
            trie.lookup("/remote/qoder/proj", Some("qoder-cli")),
            "/local/qoder/proj"
        );
        // Product alias "agy" matches emitted "antigravity".
        assert_eq!(
            trie.lookup("/remote/agy/proj", Some("antigravity")),
            "/local/agy/proj"
        );
    }

    #[test]
    fn path_trie_windows_paths() {
        let mut trie = PathTrie::new();
        trie.insert("C:\\Users\\remote", "D:\\local", None);
        assert_eq!(
            trie.lookup("C:\\Users\\remote\\project\\file.rs", None),
            "D:\\local\\project\\file.rs"
        );
    }

    #[test]
    fn path_trie_stats() {
        let mut trie = PathTrie::new();
        trie.insert("/a", "/b", None);

        let _ = trie.lookup("/a/file", None);
        let _ = trie.lookup("/c/file", None);
        let _ = trie.lookup("/a/other", None);

        let (lookups, hits) = trie.stats();
        assert_eq!(lookups, 3);
        assert_eq!(hits, 2);
    }

    #[test]
    fn path_trie_from_mappings() {
        let mappings = vec![
            PathMapping::new("/remote/a", "/local/a"),
            PathMapping::new("/remote/b", "/local/b"),
        ];
        let trie = PathTrie::from_mappings(&mappings);
        assert!(!trie.is_empty());
        assert_eq!(trie.lookup("/remote/a/file", None), "/local/a/file");
        assert_eq!(trie.lookup("/remote/b/file", None), "/local/b/file");
    }
}
