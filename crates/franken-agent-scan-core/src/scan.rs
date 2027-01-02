//! Scan root and context types for multi-root connector scanning.

mod mirror;

use crate::path_trie::PathTrie;
use franken_agent_types::{NormalizedConversation, Origin, PathMapping, Platform};
use once_cell::sync::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// A root directory to scan with associated provenance.
#[derive(Debug)]
pub struct ScanRoot {
    /// Path to scan.
    pub path: PathBuf,

    /// Provenance for conversations found under this root.
    pub origin: Origin,

    /// Optional platform hint (affects path interpretation for workspace mapping).
    pub platform: Option<Platform>,

    /// Optional path rewrite rules.
    pub workspace_rewrites: Vec<PathMapping>,

    /// Configured source path whose basename was copied inside this mirror
    /// container. This is identity metadata, never a local filesystem path.
    pub mirrored_source_path: Option<String>,

    /// Cached trie for fast workspace rewriting.
    rewrite_trie: OnceCell<Arc<PathTrie>>,
}

impl Clone for ScanRoot {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            origin: self.origin.clone(),
            platform: self.platform,
            workspace_rewrites: self.workspace_rewrites.clone(),
            mirrored_source_path: self.mirrored_source_path.clone(),
            rewrite_trie: OnceCell::new(),
        }
    }
}

impl ScanRoot {
    /// Create a local scan root with default provenance.
    #[must_use]
    pub fn local(path: PathBuf) -> Self {
        Self {
            path,
            origin: Origin::local(),
            platform: None,
            workspace_rewrites: Vec::new(),
            mirrored_source_path: None,
            rewrite_trie: OnceCell::new(),
        }
    }

    /// Create a remote scan root.
    #[must_use]
    pub const fn remote(path: PathBuf, origin: Origin, platform: Option<Platform>) -> Self {
        Self {
            path,
            origin,
            platform,
            workspace_rewrites: Vec::new(),
            mirrored_source_path: None,
            rewrite_trie: OnceCell::new(),
        }
    }

    /// Add a workspace rewrite rule.
    #[must_use]
    pub fn with_rewrite(
        mut self,
        src_prefix: impl Into<String>,
        dst_prefix: impl Into<String>,
    ) -> Self {
        self.workspace_rewrites
            .push(PathMapping::new(src_prefix, dst_prefix));
        self.rewrite_trie = OnceCell::new();
        self
    }

    /// Add an agent-scoped workspace rewrite rule.
    #[must_use]
    pub fn with_agent_rewrite(
        mut self,
        src_prefix: impl Into<String>,
        dst_prefix: impl Into<String>,
        agents: Vec<String>,
    ) -> Self {
        self.workspace_rewrites
            .push(PathMapping::with_agents(src_prefix, dst_prefix, agents));
        self.rewrite_trie = OnceCell::new();
        self
    }

    /// Add a pre-constructed [`PathMapping`] workspace rewrite rule.
    #[must_use]
    pub fn with_mapping(mut self, mapping: PathMapping) -> Self {
        self.workspace_rewrites.push(mapping);
        self.rewrite_trie = OnceCell::new();
        self
    }

    /// Return the same root metadata pointed at a derived source path.
    #[must_use]
    pub fn with_path(&self, path: PathBuf) -> Self {
        Self {
            path,
            origin: self.origin.clone(),
            platform: self.platform,
            workspace_rewrites: self.workspace_rewrites.clone(),
            // A derived root is no longer the transport's container.
            mirrored_source_path: None,
            rewrite_trie: OnceCell::new(),
        }
    }

    /// Mark an SSH transport container that holds `<source basename>/...`.
    #[must_use]
    pub fn with_mirrored_source_path(mut self, path: impl Into<String>) -> Self {
        self.mirrored_source_path = Some(path.into());
        self
    }

    /// Resolve a provider store or a configured subtree inside an SSH mirror.
    /// Ancestor sources expand to the store; sources inside the complete store
    /// stay narrow. Ownership uses whole source components, never a generic
    /// basename or a substring of the hashed container name. Inferred paths
    /// must be directories without symlinks at or below the container boundary.
    #[must_use]
    pub fn mirrored_store(&self, store: &[&str]) -> Option<PathBuf> {
        if !self.origin.is_remote() {
            return None;
        }
        mirror::resolve(&self.path, self.mirrored_source_path.as_deref()?, store)
    }

    /// Get or build the cached rewrite trie.
    fn get_trie(&self) -> &Arc<PathTrie> {
        self.rewrite_trie
            .get_or_init(|| Arc::new(PathTrie::from_mappings(&self.workspace_rewrites)))
    }

    /// Apply workspace rewriting rules to a path.
    #[must_use]
    pub fn rewrite_workspace(&self, path: &str, agent: Option<&str>) -> String {
        if self.workspace_rewrites.is_empty() {
            return path.to_string();
        }

        let trie = self.get_trie();
        trie.lookup(path, agent)
    }

    /// Apply workspace rewriting using linear search (original algorithm).
    #[allow(dead_code)]
    #[must_use]
    pub fn rewrite_workspace_linear(&self, path: &str, agent: Option<&str>) -> String {
        let mut mappings: Vec<_> = self
            .workspace_rewrites
            .iter()
            .filter(|m| m.applies_to_agent(agent))
            .collect();
        mappings.sort_by_key(|m| std::cmp::Reverse(m.from.len()));

        for mapping in mappings {
            if let Some(rewritten) = mapping.apply(path) {
                return rewritten;
            }
        }

        path.to_string()
    }

    /// Apply workspace rewriting rules to a conversation in-place, preserving
    /// the original pre-rewrite path in `metadata.cass.workspace_original` when
    /// a rule modifies `conv.workspace`.
    pub fn apply_workspace_rewrite(&self, conv: &mut NormalizedConversation) {
        if self.workspace_rewrites.is_empty() {
            return;
        }
        let Some(original_workspace) = conv
            .workspace
            .as_ref()
            .map(|ws| ws.to_string_lossy().to_string())
        else {
            return;
        };
        let rewritten = self.rewrite_workspace(&original_workspace, Some(&conv.agent_slug));
        if rewritten != original_workspace {
            if !conv.metadata.is_object() {
                conv.metadata = serde_json::json!({});
            }
            if let Some(obj) = conv.metadata.as_object_mut() {
                let cass = obj
                    .entry("cass".to_string())
                    .or_insert_with(|| serde_json::json!({}));
                if !cass.is_object() {
                    *cass = serde_json::json!({});
                }
                if let Some(cass_obj) = cass.as_object_mut() {
                    cass_obj
                        .entry("workspace_original".to_string())
                        .or_insert_with(|| serde_json::Value::String(original_workspace));
                }
            }
            conv.workspace = Some(PathBuf::from(rewritten));
        }
    }
}

/// A cheap "still alive" tick a connector may call during a long internal scan.
///
/// Lets the host's stall watchdog observe liveness BEFORE the first
/// conversation is yielded (cass#373 Variant A) — e.g. while decoding a large
/// SQLite store. `Send + Sync` so it can ride the (thread-crossing)
/// `ScanContext`; typically wired to the host's per-activity progress tick.
pub type ScanProgressTick = Arc<dyn Fn() + Send + Sync>;

/// Shared scan context parameters.
#[derive(Clone)]
pub struct ScanContext {
    /// Primary data directory (cass internal state).
    pub data_dir: PathBuf,

    /// Scan roots to search for agent logs.
    /// If empty, connectors use their default detection logic (backward compat).
    pub scan_roots: Vec<ScanRoot>,

    /// High-water mark for incremental indexing (milliseconds since epoch).
    pub since_ts: Option<i64>,

    /// Optional liveness tick for long pre-first-yield scans (cass#373 Variant A).
    pub progress_tick: Option<ScanProgressTick>,

    /// Whether connectors may fall back to default stores resolved from the
    /// ambient environment (`$HOME`/XDG) when explicit roots do not satisfy
    /// them. Production keeps `true` (the issue #174 local-roots behavior);
    /// hermetic test harnesses that must not touch the developer's real
    /// agent stores opt out via [`ScanContext::without_local_default_stores`].
    pub allow_local_default_stores: bool,
}

impl std::fmt::Debug for ScanContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanContext")
            .field("data_dir", &self.data_dir)
            .field("scan_roots", &self.scan_roots)
            .field("since_ts", &self.since_ts)
            .field(
                "progress_tick",
                &self.progress_tick.as_ref().map(|_| "<fn>"),
            )
            .field(
                "allow_local_default_stores",
                &self.allow_local_default_stores,
            )
            .finish()
    }
}

impl ScanContext {
    /// Create a context for local-only scanning (backward compatible).
    #[must_use]
    pub const fn local_default(data_dir: PathBuf, since_ts: Option<i64>) -> Self {
        Self {
            data_dir,
            scan_roots: Vec::new(),
            since_ts,
            progress_tick: None,
            allow_local_default_stores: true,
        }
    }

    /// Create a context with explicit scan roots.
    #[must_use]
    pub const fn with_roots(
        data_dir: PathBuf,
        scan_roots: Vec<ScanRoot>,
        since_ts: Option<i64>,
    ) -> Self {
        Self {
            data_dir,
            scan_roots,
            since_ts,
            progress_tick: None,
            allow_local_default_stores: true,
        }
    }

    /// Opt out of resolving default stores from the ambient `$HOME`/XDG
    /// environment: connectors never union their env-derived default stores into a scan or a
    /// discovery pass. Hermetic test harnesses use this so in-process
    /// tests can never read the developer's real agent stores.
    #[must_use]
    pub const fn without_local_default_stores(mut self) -> Self {
        self.allow_local_default_stores = false;
        self
    }

    /// Attach a liveness tick called periodically during long scans (cass#373).
    #[must_use]
    pub fn with_progress_tick(mut self, tick: ScanProgressTick) -> Self {
        self.progress_tick = Some(tick);
        self
    }

    /// Invoke the configured liveness tick, if any (cass#373 Variant A).
    #[inline]
    pub fn tick(&self) {
        if let Some(tick) = &self.progress_tick {
            tick();
        }
    }

    /// Apply workspace rewrites from the most specific matching [`ScanRoot`]
    /// in `scan_roots` for a discovered source path or root path.
    pub fn apply_workspace_rewrite_for_path(&self, path: &Path, conv: &mut NormalizedConversation) {
        if let Some(root) = self
            .scan_roots
            .iter()
            .filter(|r| path == r.path || path.starts_with(&r.path))
            .max_by_key(|r| r.path.as_os_str().len())
        {
            root.apply_workspace_rewrite(conv);
        }
    }

    /// Legacy accessor for backward compatibility.
    #[deprecated(note = "Use data_dir directly or check scan_roots for explicit roots")]
    #[must_use]
    pub const fn data_root(&self) -> &PathBuf {
        &self.data_dir
    }

    /// Check if we should use default detection logic (no explicit roots).
    #[must_use]
    pub fn use_default_detection(&self) -> bool {
        self.scan_roots.is_empty()
    }
}

/// Connector-declared role for a file used during source reconstruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveredSourceRole {
    /// Main conversation log or message container.
    PrimarySessionLog,
    /// Optional or required metadata file read alongside the primary source.
    MetadataSidecar,
    /// `SQLite` database file used as the storage source of truth.
    SqliteDatabase,
}

impl DiscoveredSourceRole {
    /// Stable string name for diagnostics and downstream JSON contracts.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimarySessionLog => "primary_session_log",
            Self::MetadataSidecar => "metadata_sidecar",
            Self::SqliteDatabase => "sqlite_database",
        }
    }
}

/// A file a connector is about to consume or consult while building sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSourceFile {
    pub provider_slug: String,
    pub scan_root: PathBuf,
    pub source_path: PathBuf,
    pub role: DiscoveredSourceRole,
    pub origin: Origin,
    pub platform: Option<Platform>,
    pub required_for_reconstruction: bool,
    pub size_bytes: Option<u64>,
    pub modified_at_ms: Option<i64>,
    #[cfg(unix)]
    pub dev: Option<u64>,
    #[cfg(unix)]
    pub ino: Option<u64>,
}

impl DiscoveredSourceFile {
    /// Create a discovered source file preserving scan-root provenance.
    #[must_use]
    pub fn new(
        provider_slug: impl Into<String>,
        root: &ScanRoot,
        source_path: PathBuf,
        role: DiscoveredSourceRole,
        required_for_reconstruction: bool,
    ) -> Self {
        Self {
            provider_slug: provider_slug.into(),
            scan_root: root.path.clone(),
            source_path,
            role,
            origin: root.origin.clone(),
            platform: root.platform,
            required_for_reconstruction,
            size_bytes: None,
            modified_at_ms: None,
            #[cfg(unix)]
            dev: None,
            #[cfg(unix)]
            ino: None,
        }
    }

    /// Attach best-effort file metadata without making discovery fail.
    #[must_use]
    pub fn with_fs_metadata(mut self) -> Self {
        if let Ok(metadata) = std::fs::metadata(&self.source_path) {
            self.size_bytes = Some(metadata.len());
            self.modified_at_ms = metadata.modified().ok().and_then(|mtime| {
                mtime
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            });
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                self.dev = Some(metadata.dev());
                self.ino = Some(metadata.ino());
            }
        }
        self
    }

    /// Whether the file's current size/mtime no longer match the observation
    /// recorded by `with_fs_metadata()` — i.e. the source changed while it
    /// was being parsed. Used by source-boundary implementations (FAD#22) to
    /// suppress a completion event for a file changed mid-parse; a missing
    /// file or unreadable metadata also counts as changed.
    #[must_use]
    pub fn fs_metadata_changed(&self) -> bool {
        let Ok(metadata) = std::fs::metadata(&self.source_path) else {
            return true;
        };
        let size_now = Some(metadata.len());
        let mtime_now = metadata.modified().ok().and_then(|mtime| {
            mtime
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        });
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if self.dev.is_some() && Some(metadata.dev()) != self.dev {
                return true;
            }
            if self.ino.is_some() && Some(metadata.ino()) != self.ino {
                return true;
            }
        }
        size_now != self.size_bytes || mtime_now != self.modified_at_ms
    }
}

/// Completion record for one fully-emitted source (FAD#22).
///
/// Emitted by `Connector::scan_with_source_boundaries()` only after EVERY
/// conversation derived from the source has been delivered successfully.
/// Hosts persist this identity transactionally with the final committed
/// batch for the source, then use the pre-parse skip predicate on resume.
#[derive(Debug, Clone)]
pub struct SourceCompletion {
    /// The primary source, carrying the size/mtime observed BEFORE parsing
    /// began. Identity (provider slug, scan root, origin, canonical path)
    /// matches `discover_source_files()` exactly.
    pub source: DiscoveredSourceFile,
    /// Required reconstruction sidecars whose fingerprints ALSO authorize
    /// the completion (e.g. a SQLite WAL). A host must treat the source as
    /// changed when any of these no longer match. Optional sidecars are
    /// excluded.
    pub required_sidecars: Vec<DiscoveredSourceFile>,
    /// Conversations delivered from this source during this scan.
    pub conversations_emitted: usize,
}

/// Host hooks for resumable per-source ingestion (FAD#22).
///
/// Both hooks are optional; a `Default` value never skips and never observes
/// completions, which preserves plain full-scan semantics.
#[derive(Default)]
pub struct SourceScanHooks<'a> {
    /// Cheap pre-parse predicate: return `false` to skip a discovered source
    /// whose durable ledger fingerprint already matches. A skipped source
    /// emits no conversations and no completion event.
    pub should_scan_source: Option<&'a mut dyn FnMut(&DiscoveredSourceFile) -> bool>,
    /// Invoked only after every conversation derived from the source has
    /// been yielded successfully — never on parse failure, callback failure,
    /// or cancellation. An error return aborts the scan.
    #[allow(clippy::type_complexity)]
    pub on_source_complete: Option<&'a mut dyn FnMut(&SourceCompletion) -> anyhow::Result<()>>,
}

impl SourceScanHooks<'_> {
    /// Apply the pre-parse predicate (default: scan everything).
    pub fn should_scan(&mut self, source: &DiscoveredSourceFile) -> bool {
        self.should_scan_source
            .as_mut()
            .is_none_or(|predicate| predicate(source))
    }

    /// Deliver a completion event (default: no-op).
    pub fn complete(&mut self, completion: &SourceCompletion) -> anyhow::Result<()> {
        self.on_source_complete
            .as_mut()
            .map_or_else(|| Ok(()), |sink| sink(completion))
    }
}

impl std::fmt::Debug for SourceScanHooks<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceScanHooks")
            .field(
                "should_scan_source",
                &self.should_scan_source.as_ref().map(|_| "<fn>"),
            )
            .field(
                "on_source_complete",
                &self.on_source_complete.as_ref().map(|_| "<fn>"),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrored_store_requires_remote_provider_identity_and_safe_containment() {
        let tmp = tempfile::tempdir().unwrap();
        let wrapper = tmp.path().join("opaque_hash");
        let projects = wrapper.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        let store = [".qoder", "projects"];
        for source in [
            "~/projects",
            "~/.claude/projects",
            "~/.qoder/../projects",
            "~/.qoder/projects-extra",
        ] {
            let root = ScanRoot::remote(wrapper.clone(), Origin::remote("laptop"), None)
                .with_mirrored_source_path(source);
            assert!(root.mirrored_store(&store).is_none(), "{source}");
        }
        let root = ScanRoot::remote(wrapper.clone(), Origin::remote("laptop"), None)
            .with_mirrored_source_path("/home/u/.qoder/projects/");
        assert_eq!(root.mirrored_store(&store), Some(projects.clone()));
        assert!(root.mirrored_store(&store).is_some());
        assert!(root.with_path(projects).mirrored_store(&store).is_none());
        assert!(
            ScanRoot::local(wrapper)
                .with_mirrored_source_path("~/.qoder/projects")
                .mirrored_store(&store)
                .is_none()
        );
    }

    #[test]
    fn mirrored_store_supports_rsync_contents_and_missing_stores() {
        let tmp = tempfile::tempdir().unwrap();
        let wrapper = tmp.path().join(".qwen_tmp_hash");
        std::fs::create_dir_all(wrapper.join("tmp")).unwrap();
        let root = ScanRoot::remote(wrapper.clone(), Origin::remote("laptop"), None)
            .with_mirrored_source_path("~/.qwen/");
        assert_eq!(
            root.mirrored_store(&[".qwen", "tmp"]),
            Some(wrapper.join("tmp"))
        );
        assert!(root.mirrored_store(&[".codex", "sessions"]).is_none());
        let missing = ScanRoot::remote(tmp.path().join("missing"), Origin::remote("laptop"), None)
            .with_mirrored_source_path("~/.qwen");
        assert!(missing.mirrored_store(&[".qwen", "tmp"]).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn mirrored_store_rejects_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let wrapper = tmp.path().join("mirror");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&wrapper).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, wrapper.join("sessions")).unwrap();
        let root = ScanRoot::remote(wrapper, Origin::remote("laptop"), None)
            .with_mirrored_source_path("~/.codex/sessions");
        assert!(root.mirrored_store(&[".codex", "sessions"]).is_none());
    }

    #[test]
    fn scan_root_local_creates_with_defaults() {
        let root = ScanRoot::local(PathBuf::from("/home/user/.claude"));
        assert_eq!(root.path, PathBuf::from("/home/user/.claude"));
        assert!(root.origin.is_local());
        assert!(root.platform.is_none());
    }

    #[test]
    fn scan_context_local_default_stores_default_on_and_opt_out_is_pure() {
        let default = ScanContext::local_default(PathBuf::from("/data"), None);
        assert!(default.allow_local_default_stores);
        let with_roots = ScanContext::with_roots(
            PathBuf::from("/data"),
            vec![ScanRoot::local(PathBuf::from("/data/logs"))],
            None,
        );
        assert!(with_roots.allow_local_default_stores);
        assert!(!with_roots.use_default_detection());

        // Opt-out flips only the flag: roots, data_dir and default-detection
        // semantics are untouched, and the default contexts stay opted-in
        // (the issue #174 production behavior).
        let hermetic = with_roots.without_local_default_stores();
        assert!(!hermetic.allow_local_default_stores);
        assert_eq!(hermetic.data_dir, PathBuf::from("/data"));
        assert_eq!(hermetic.scan_roots.len(), 1);
        assert!(!hermetic.use_default_detection());
        assert!(ScanContext::local_default(PathBuf::new(), None).use_default_detection());
        assert!(
            ScanContext::local_default(PathBuf::new(), None)
                .without_local_default_stores()
                .use_default_detection()
        );
    }

    #[test]
    fn scan_root_remote_sets_origin() {
        let origin = Origin::remote("laptop");
        let root = ScanRoot::remote(
            PathBuf::from("/data/remotes/laptop/mirror/.claude"),
            origin,
            Some(Platform::Linux),
        );
        assert_eq!(
            root.path,
            PathBuf::from("/data/remotes/laptop/mirror/.claude")
        );
        assert!(root.origin.is_remote());
        assert_eq!(root.platform, Some(Platform::Linux));
    }

    #[test]
    fn scan_root_with_rewrite_adds_rule() {
        let root = ScanRoot::local(PathBuf::from("/home/user/.claude"))
            .with_rewrite("/remote/path", "/local/path");
        assert_eq!(root.workspace_rewrites.len(), 1);
        assert_eq!(root.workspace_rewrites[0].from, "/remote/path");
        assert_eq!(root.workspace_rewrites[0].to, "/local/path");
    }

    #[test]
    fn scan_root_rewrite_workspace_applies_rules() {
        let root =
            ScanRoot::local(PathBuf::from("/home")).with_rewrite("/remote/home", "/local/home");
        assert_eq!(
            root.rewrite_workspace("/remote/home/project/file.rs", None),
            "/local/home/project/file.rs"
        );
    }

    #[test]
    fn scan_root_with_path_preserves_provenance() {
        let origin = Origin::remote("workstation");
        let root = ScanRoot::remote(
            PathBuf::from("/mirror"),
            origin.clone(),
            Some(Platform::Linux),
        )
        .with_rewrite("/remote", "/local");

        let derived = root.with_path(PathBuf::from("/mirror/session.jsonl"));

        assert_eq!(derived.path, PathBuf::from("/mirror/session.jsonl"));
        assert_eq!(derived.origin, origin);
        assert_eq!(derived.platform, Some(Platform::Linux));
        assert_eq!(derived.workspace_rewrites, root.workspace_rewrites);
    }

    #[test]
    fn discovered_source_file_preserves_root_metadata() {
        let root = ScanRoot::remote(
            PathBuf::from("/remote/.codex"),
            Origin::remote_with_host("css", "css.example"),
            Some(Platform::Linux),
        );

        let source = DiscoveredSourceFile::new(
            "codex",
            &root,
            PathBuf::from("/remote/.codex/sessions/rollout-a.jsonl"),
            DiscoveredSourceRole::PrimarySessionLog,
            true,
        );

        assert_eq!(source.provider_slug, "codex");
        assert_eq!(source.scan_root, root.path);
        assert_eq!(
            source.source_path,
            PathBuf::from("/remote/.codex/sessions/rollout-a.jsonl")
        );
        assert_eq!(source.role.as_str(), "primary_session_log");
        assert!(source.required_for_reconstruction);
        assert!(source.origin.is_remote());
    }

    #[test]
    fn scan_root_rewrite_with_agent_filter() {
        let mut root = ScanRoot::local(PathBuf::from("/home"));
        root.workspace_rewrites.push(PathMapping::with_agents(
            "/remote".to_string(),
            "/local/claude".to_string(),
            vec!["claude_code".to_string()],
        ));
        root.workspace_rewrites.push(PathMapping::with_agents(
            "/remote".to_string(),
            "/local/copilot".to_string(),
            vec!["copilot".to_string()],
        ));

        assert_eq!(
            root.rewrite_workspace("/remote/project", Some("claude_code")),
            "/local/claude/project"
        );
        assert_eq!(
            root.rewrite_workspace("/remote/project", Some("copilot")),
            "/local/copilot/project"
        );
    }

    #[test]
    fn scan_root_rewrite_uses_trie() {
        let root = ScanRoot::local(PathBuf::from("/home")).with_rewrite("/a", "/b");

        // First call builds the trie
        assert_eq!(root.rewrite_workspace("/a/file", None), "/b/file");
        // Second call uses cached trie
        assert_eq!(root.rewrite_workspace("/a/other", None), "/b/other");
    }

    #[test]
    fn scan_root_rewrite_empty() {
        let root = ScanRoot::local(PathBuf::from("/home"));
        assert_eq!(root.rewrite_workspace("/any/path", None), "/any/path");
    }

    #[test]
    fn scan_root_trie_vs_linear_equivalence() {
        let root = ScanRoot::local(PathBuf::from("/home"))
            .with_rewrite("/remote/a", "/local/a")
            .with_rewrite("/remote/b", "/local/b");

        let test_paths = ["/remote/a/file", "/remote/b/file", "/other/path"];
        for path in &test_paths {
            assert_eq!(
                root.rewrite_workspace(path, None),
                root.rewrite_workspace_linear(path, None),
                "trie and linear disagree on {path}"
            );
        }
    }

    #[test]
    fn scan_context_local_default_has_empty_roots() {
        let ctx = ScanContext::local_default(PathBuf::from("/data"), None);
        assert!(ctx.scan_roots.is_empty());
        assert!(ctx.use_default_detection());
    }

    #[test]
    fn scan_context_with_roots_sets_roots() {
        let roots = vec![ScanRoot::local(PathBuf::from("/home/.claude"))];
        let ctx = ScanContext::with_roots(PathBuf::from("/data"), roots, Some(1000));
        assert_eq!(ctx.scan_roots.len(), 1);
        assert!(!ctx.use_default_detection());
        assert_eq!(ctx.since_ts, Some(1000));
    }

    #[test]
    fn scan_root_apply_workspace_rewrite_preserves_workspace_original() {
        let root = ScanRoot::local(PathBuf::from("/home")).with_rewrite("/remote/work", "/local");
        let mut conv = NormalizedConversation {
            agent_slug: "codex".to_string(),
            external_id: Some("codex-1".to_string()),
            title: Some("test".to_string()),
            workspace: Some(PathBuf::from("/remote/work/app")),
            source_path: PathBuf::from("/tmp/codex-1"),
            started_at: None,
            ended_at: None,
            metadata: serde_json::json!({"source": "codex"}),
            messages: Vec::new(),
        };

        root.apply_workspace_rewrite(&mut conv);
        assert_eq!(conv.workspace, Some(PathBuf::from("/local/app")));
        assert_eq!(
            conv.metadata
                .pointer("/cass/workspace_original")
                .and_then(serde_json::Value::as_str),
            Some("/remote/work/app")
        );

        // A second pass with a chained rule must not overwrite the original pre-rewrite path.
        let chained = ScanRoot::local(PathBuf::from("/home")).with_rewrite("/local", "/final");
        chained.apply_workspace_rewrite(&mut conv);
        assert_eq!(conv.workspace, Some(PathBuf::from("/final/app")));
        assert_eq!(
            conv.metadata
                .pointer("/cass/workspace_original")
                .and_then(serde_json::Value::as_str),
            Some("/remote/work/app")
        );
    }
}

#[cfg(test)]
mod wave_n96_scan_root_oracles {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn workspace_rewrite_uses_most_specific_normal_descendant_root() {
        let ctx = ScanContext::with_roots(
            PathBuf::from("/n96-state"),
            vec![
                ScanRoot::local(PathBuf::from("/n96-sessions"))
                    .with_rewrite("/agent/workspace", "/synced/common"),
                ScanRoot::local(PathBuf::from("/n96-sessions/nested"))
                    .with_rewrite("/agent/workspace", "/synced/specific"),
            ],
            None,
        );
        let make = |source: &str| NormalizedConversation {
            agent_slug: "codex".to_owned(),
            external_id: Some("fixture".to_owned()),
            title: None,
            workspace: Some(PathBuf::from("/agent/workspace/project")),
            source_path: PathBuf::from(source),
            started_at: None,
            ended_at: None,
            metadata: serde_json::Value::Null,
            messages: Vec::new(),
        };
        let mut nested = make("/n96-sessions/nested/session.jsonl");
        let nested_path = nested.source_path.clone();
        ctx.apply_workspace_rewrite_for_path(&nested_path, &mut nested);
        assert_eq!(
            nested.workspace,
            Some(PathBuf::from("/synced/specific/project")),
            "N96_045 a contained file must take the most specific root"
        );
        let mut unrelated = make("/n96-other/session.jsonl");
        let unrelated_path = unrelated.source_path.clone();
        ctx.apply_workspace_rewrite_for_path(&unrelated_path, &mut unrelated);
        assert_eq!(
            unrelated.workspace,
            Some(PathBuf::from("/agent/workspace/project")),
            "N96_045 no containing root means no rewrite"
        );
    }

    #[test]
    fn detects_ordinary_source_size_or_mtime_change_independently() {
        let temp = tempfile::tempdir().expect("temporary ordinary files");
        let first = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        let later = first + Duration::from_secs(10);
        let root = ScanRoot::local(temp.path().to_path_buf());
        let ordinary = |name| {
            let path = temp.path().join(name);
            std::fs::write(&path, "alpha").expect("fixture bytes");
            std::fs::File::open(&path)
                .expect("open fixture")
                .set_modified(first)
                .expect("fixture stamp");
            DiscoveredSourceFile::new(
                "codex",
                &root,
                path,
                DiscoveredSourceRole::PrimarySessionLog,
                true,
            )
            .with_fs_metadata()
        };
        let sized = ordinary("ordinary-length.jsonl");
        assert!(!sized.fs_metadata_changed(), "N96_048 unchanged control");
        std::fs::write(&sized.source_path, "alpha extended").expect("ordinary write");
        std::fs::File::open(&sized.source_path)
            .expect("open modified length fixture")
            .set_modified(first)
            .expect("hold timestamp constant");
        assert!(
            sized.fs_metadata_changed(),
            "N96_048 changed length is sufficient with unchanged timestamp"
        );
        let timed = ordinary("ordinary-timestamp.jsonl");
        assert!(!timed.fs_metadata_changed(), "N96_048 unchanged control");
        std::fs::File::open(&timed.source_path)
            .expect("open modified timestamp fixture")
            .set_modified(later)
            .expect("change timestamp only");
        assert!(
            timed.fs_metadata_changed(),
            "N96_048 changed timestamp is sufficient with unchanged length"
        );
    }
}
