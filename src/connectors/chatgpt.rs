//! Connector for ChatGPT desktop app conversation history.
//!
//! ChatGPT stores conversations in:
//! - macOS: ~/Library/Application Support/com.openai.chat/
//!
//! ## Conversation storage versions:
//! - v1 (legacy): Plain JSON files in `conversations-{uuid}/` (unencrypted)
//! - v2/v3: Encrypted files in `conversations-v2-{uuid}/` or `conversations-v3-{uuid}/`
//!
//! ## Encryption Details (v2/v3):
//! ChatGPT desktop encrypts conversations using AES-256-GCM with a key stored in the
//! macOS Keychain under access group `2DC432GLL2.com.openai.shared`.
//!
//! **Important**: The encryption key is protected by Apple's Keychain Access Groups
//! mechanism, which requires the accessing app to be signed with OpenAI's Team ID
//! (2DC432GLL2). This means third-party apps cannot directly access the key.
//!
//! ## Decryption Options:
//! To decrypt v2/v3 conversations, you can:
//! 1. Set the `CHATGPT_ENCRYPTION_KEY` environment variable to the base64-encoded key
//! 2. Create a key file at `~/.config/cass/chatgpt_key.bin` containing the raw 32-byte key
//!
//! The key can potentially be extracted by:
//! - Using Keychain Access.app to export the key (requires user authorization)
//! - Running a helper tool signed with appropriate entitlements
//!
//! ## File Format:
//! Encrypted files appear to use AES-256-GCM with:
//! - 12-byte nonce at the start
//! - Encrypted JSON data
//! - 16-byte authentication tag at the end

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::doc_markdown,
    clippy::map_unwrap_or,
    clippy::missing_const_for_fn,
    clippy::must_use_candidate,
    clippy::redundant_closure_for_method_calls,
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::unreadable_literal,
    clippy::useless_let_if_seq
)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use anyhow::{Context, Result};
use base64::prelude::*;
use serde_json::{Map as JsonMap, Value};

use super::scan::{
    DiscoveredSourceFile, DiscoveredSourceRole, ScanContext, ScanRoot, SourceCompletion,
    SourceScanHooks,
};
use super::utils::{excluded_scan_paths_from_env, path_is_excluded, unwrap_skill_invocations};
use super::{
    Connector, extract_invocations_from_content_blocks, file_modified_since,
    franken_detection_for_connector, parse_timestamp,
};
use crate::types::{
    DetectionResult, NormalizedConversation, NormalizedInvocation, NormalizedMessage,
};

/// Nonce size for AES-GCM (12 bytes)
const NONCE_SIZE: usize = 12;
/// Authentication tag size for AES-GCM (16 bytes)
const TAG_SIZE: usize = 16;
/// AES-256 key size (32 bytes)
const KEY_SIZE: usize = 32;

#[derive(Clone, Debug)]
struct MappingNodeLayout {
    is_active_branch: bool,
    active_branch_index: Option<usize>,
    branch_order: usize,
    branch_root_id: Option<String>,
    sort_path: Vec<String>,
}

#[derive(Debug)]
struct OrderedMappingMessage<'a> {
    parent: Option<String>,
    node_id: String,
    message: &'a Value,
    is_active_branch: bool,
    active_branch_index: Option<usize>,
    branch_order: usize,
    branch_root_id: Option<String>,
    sort_path: Vec<String>,
}

#[derive(Debug)]
struct MappingGraphLayout<'a> {
    nodes: HashMap<String, MappingNodeLayout>,
    messages: Vec<OrderedMappingMessage<'a>>,
    active_branch_node_ids: Vec<String>,
    missing_current_node: bool,
    invalid_current_node: bool,
    missing_parent_ids: Vec<String>,
    cycle_node_ids: Vec<String>,
    orphan_node_ids: Vec<String>,
}

/// Derive a deterministic rendering order and explicit branch provenance from
/// ChatGPT's mapping DAG.
///
/// When `current_node` is valid, messages on the `current_node -> parent`
/// chain are rendered first in root-to-leaf chain order. This order is
/// topological rather than timestamp-derived, so regenerated branches whose
/// timestamps tie or interleave cannot corrupt the active conversation.
/// Inactive retry/edit branches are retained after the active chain, grouped
/// by deterministic root-to-leaf DAG paths. Without a valid `current_node`,
/// rendering intentionally keeps the historical timestamp order as a fallback
/// while metadata still exposes the complete graph structure and guardrails.
fn analyze_mapping_graph<'a>(
    mapping: &'a JsonMap<String, Value>,
    current_node: Option<&str>,
) -> MappingGraphLayout<'a> {
    let mut parents = HashMap::with_capacity(mapping.len());
    for (node_id, node) in mapping {
        parents.insert(
            node_id.clone(),
            node.get("parent")
                .and_then(Value::as_str)
                .map(str::to_owned),
        );
    }

    let missing_parent_ids: Vec<String> = {
        let mut ids = BTreeSet::new();
        for parent in parents.values().filter_map(|parent| parent.as_ref()) {
            if !mapping.contains_key(parent) {
                ids.insert(parent.clone());
            }
        }
        ids.into_iter().collect()
    };

    let missing_current_node = current_node.is_none();
    let mut invalid_current_node = false;
    let mut cycle_node_ids = BTreeSet::new();
    let mut active_rev = Vec::new();

    if let Some(current) = current_node {
        if mapping.contains_key(current) {
            let mut seen = HashSet::new();
            let mut cursor = current.to_string();
            loop {
                if !seen.insert(cursor.clone()) {
                    cycle_node_ids.insert(cursor);
                    break;
                }
                let Some(node) = mapping.get(&cursor) else {
                    break;
                };
                active_rev.push(cursor.clone());
                let Some(parent) = node.get("parent").and_then(Value::as_str) else {
                    break;
                };
                if !mapping.contains_key(parent) {
                    break;
                }
                cursor = parent.to_string();
            }
        } else {
            invalid_current_node = true;
        }
    }
    active_rev.reverse();
    let active_branch_node_ids = active_rev;
    let active_positions: HashMap<String, usize> = active_branch_node_ids
        .iter()
        .enumerate()
        .map(|(index, node_id)| (node_id.clone(), index))
        .collect();

    let ancestry_path = |node_id: &str| -> (Vec<String>, bool, Option<String>) {
        let mut lineage_rev = vec![node_id.to_string()];
        let mut seen = HashSet::from([node_id.to_string()]);
        let mut cursor = node_id.to_string();
        let mut structurally_orphaned = false;
        let mut cycle = None;

        while let Some(parent) = parents
            .get(&cursor)
            .and_then(|parent| parent.as_ref())
            .cloned()
        {
            if !mapping.contains_key(&parent) {
                structurally_orphaned = true;
                break;
            }
            if !seen.insert(parent.clone()) {
                cycle = Some(parent);
                structurally_orphaned = true;
                break;
            }
            lineage_rev.push(parent.clone());
            cursor = parent;
        }

        lineage_rev.reverse();
        (lineage_rev, structurally_orphaned, cycle)
    };

    let mut nodes = HashMap::with_capacity(mapping.len());
    let mut orphan_node_ids = BTreeSet::new();
    for node_id in mapping.keys() {
        let (sort_path, structurally_orphaned, cycle) = ancestry_path(node_id);
        if structurally_orphaned {
            orphan_node_ids.insert(node_id.clone());
        }
        if let Some(cycle) = cycle {
            cycle_node_ids.insert(cycle);
        }

        let active_branch_index = active_positions.get(node_id).copied();
        let first_inactive = sort_path
            .iter()
            .position(|part| !active_positions.contains_key(part))
            .unwrap_or(0);
        let branch_order = active_branch_index
            .unwrap_or_else(|| sort_path.len().saturating_sub(first_inactive + 1));
        let branch_root_id = sort_path
            .get(first_inactive)
            .cloned()
            .or_else(|| sort_path.first().cloned());

        nodes.insert(
            node_id.clone(),
            MappingNodeLayout {
                is_active_branch: active_branch_index.is_some(),
                active_branch_index,
                branch_order,
                branch_root_id,
                sort_path,
            },
        );
    }

    let mut messages = Vec::new();
    for (node_id, node) in mapping {
        let Some(message) = node.get("message") else {
            continue;
        };
        let Some(layout) = nodes.get(node_id) else {
            continue;
        };
        messages.push(OrderedMappingMessage {
            parent: node
                .get("parent")
                .and_then(Value::as_str)
                .map(str::to_owned),
            node_id: node_id.clone(),
            message,
            is_active_branch: layout.is_active_branch,
            active_branch_index: layout.active_branch_index,
            branch_order: layout.branch_order,
            branch_root_id: layout.branch_root_id.clone(),
            sort_path: layout.sort_path.clone(),
        });
    }

    let has_active_chain = !active_branch_node_ids.is_empty();
    messages.sort_by(|a, b| {
        match (a.active_branch_index, b.active_branch_index) {
            (Some(a_index), Some(b_index)) => a_index.cmp(&b_index),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) if has_active_chain => a
                .sort_path
                .cmp(&b.sort_path)
                .then_with(|| a.node_id.cmp(&b.node_id)),
            (None, None) => {
                // Historical fallback when the payload does not identify an
                // active leaf: retain timestamp ordering, with deterministic
                // node-id tie-breaking for equal timestamps.
                let ts_a = a.message.get("create_time").and_then(Value::as_f64);
                let ts_b = b.message.get("create_time").and_then(Value::as_f64);
                match (ts_a, ts_b) {
                    (Some(a_ts), Some(b_ts)) => a_ts
                        .partial_cmp(&b_ts)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.node_id.cmp(&b.node_id)),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => a.node_id.cmp(&b.node_id),
                }
            }
        }
    });

    MappingGraphLayout {
        nodes,
        messages,
        active_branch_node_ids,
        missing_current_node,
        invalid_current_node,
        missing_parent_ids,
        cycle_node_ids: cycle_node_ids.into_iter().collect(),
        orphan_node_ids: orphan_node_ids.into_iter().collect(),
    }
}

pub struct ChatGptConnector {
    /// Explicitly injected encryption key for v2/v3 conversations.
    encryption_key: Option<[u8; KEY_SIZE]>,
}

impl Default for ChatGptConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatGptConnector {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            encryption_key: None,
        }
    }

    /// Construct with an explicitly supplied AES-256 key, bypassing the
    /// `CHATGPT_ENCRYPTION_KEY` / key-file discovery entirely.
    ///
    /// This is the env-free injection seam (cass qu81y): hosts and tests
    /// that already hold key material pass it directly instead of mutating
    /// process-global environment, which is unsound under parallel test
    /// scheduling and leaks state on panic.
    #[must_use]
    pub fn with_encryption_key(key: [u8; KEY_SIZE]) -> Self {
        Self {
            encryption_key: Some(key),
        }
    }

    /// Load encryption key from the explicit `CHATGPT_ENCRYPTION_KEY` env var.
    fn load_encryption_key_from_env() -> Option<[u8; KEY_SIZE]> {
        // Use `std::env::var` rather than `dotenvy::var` so hermetic or
        // explicit-root scans never walk parent directories reading `.env`.
        if let Ok(key_b64) = std::env::var("CHATGPT_ENCRYPTION_KEY") {
            if let Ok(key_bytes) = BASE64_STANDARD.decode(key_b64.trim()) {
                if key_bytes.len() == KEY_SIZE {
                    let mut key = [0u8; KEY_SIZE];
                    key.copy_from_slice(&key_bytes);
                    tracing::debug!(
                        "chatgpt encryption key loaded from CHATGPT_ENCRYPTION_KEY env var"
                    );
                    return Some(key);
                }
                tracing::warn!(
                    "CHATGPT_ENCRYPTION_KEY has wrong length: {} (expected {})",
                    key_bytes.len(),
                    KEY_SIZE
                );
            } else {
                tracing::warn!("CHATGPT_ENCRYPTION_KEY is not valid base64");
            }
        }
        None
    }

    /// Load encryption key from ambient `$HOME`/config key files.
    ///
    /// Only consulted when `ScanContext::allow_local_default_stores` is `true`
    /// so hermetic scans never read the operator's real key file (XRP-006).
    fn load_encryption_key_from_file() -> Option<[u8; KEY_SIZE]> {
        // Try key file
        let key_file_paths = [
            dirs::config_dir().map(|p| p.join("cass/chatgpt_key.bin")),
            dirs::home_dir().map(|p| p.join(".config/cass/chatgpt_key.bin")),
            dirs::home_dir().map(|p| p.join(".cass/chatgpt_key.bin")),
        ];

        for path_opt in key_file_paths.iter().flatten() {
            if path_opt.exists() {
                // [coding_agent_session_search-srzwm] Refuse symlinks
                // and refuse mode > 0600. The AES-256 key in this file
                // decrypts the operator's ChatGPT conversation history;
                // an OS-shared dev box where another user has read
                // access to ~/.config/cass/ would expose every
                // ChatGPT conversation. SSH refuses to use a private
                // key with mode > 0600 for this exact reason — apply
                // the same discipline here.
                if !Self::chatgpt_key_file_mode_is_safe(path_opt) {
                    continue;
                }
                match fs::read(path_opt) {
                    Ok(key_bytes) if key_bytes.len() == KEY_SIZE => {
                        let mut key = [0u8; KEY_SIZE];
                        key.copy_from_slice(&key_bytes);
                        tracing::debug!(path = %path_opt.display(), "chatgpt encryption key loaded from file");
                        return Some(key);
                    }
                    Ok(key_bytes) => {
                        tracing::warn!(
                            path = %path_opt.display(),
                            "chatgpt key file has wrong size: {} (expected {})",
                            key_bytes.len(),
                            KEY_SIZE
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %path_opt.display(),
                            error = %e,
                            "failed to read chatgpt key file"
                        );
                    }
                }
            }
        }

        None
    }

    /// `coding_agent_session_search-srzwm`: gate the chatgpt key file
    /// by the same permission rules SSH applies to private keys.
    /// Refuses symlinks (a symlink to /etc/passwd or /dev/null would
    /// silently load garbage as a "key"), and refuses any mode where
    /// group/other have read/write/exec bits set (mode & 0o077 != 0).
    /// Returns false on Windows / non-Unix where mode bits are not
    /// meaningful in the same way; the caller will then proceed to
    /// fs::read on those platforms (cass desktop encryption is
    /// macOS-only anyway, so this is mostly defensive).
    #[cfg(unix)]
    fn chatgpt_key_file_mode_is_safe(path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let symlink_meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to stat chatgpt key file"
                );
                return false;
            }
        };
        if symlink_meta.file_type().is_symlink() {
            tracing::warn!(
                path = %path.display(),
                "refusing to load chatgpt key file: path is a symlink — \
                 the key file MUST be a regular file owned by the operator"
            );
            return false;
        }
        let mode = symlink_meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            tracing::warn!(
                path = %path.display(),
                mode = format!("{mode:#o}"),
                "refusing to load chatgpt key file: mode {mode:#o} grants \
                 group/other access. Set permissions to 0600 (chmod 600 {})",
                path.display()
            );
            return false;
        }
        true
    }

    #[cfg(not(unix))]
    fn chatgpt_key_file_mode_is_safe(_path: &Path) -> bool {
        // Windows: mode bits don't carry the same meaning. Fall through
        // to the read; ChatGPT desktop encryption is macOS-only
        // currently, so this branch is largely unreachable.
        true
    }

    /// Get the ChatGPT app support directory
    pub fn app_support_dir() -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            dirs::home_dir().map(|h| h.join("Library/Application Support/com.openai.chat"))
        }
        #[cfg(not(target_os = "macos"))]
        {
            // ChatGPT desktop is currently macOS only
            None
        }
    }

    /// Find conversation directories (both encrypted and unencrypted)
    fn find_conversation_dirs(
        base: &Path,
        failures: &mut super::checked_scan::ScanFailures,
    ) -> Vec<(PathBuf, bool)> {
        let mut dirs = Vec::new();

        // 1. Check if base itself is a conversation dir
        if base.is_dir()
            && let Some(name) = base.file_name().and_then(|n| n.to_str())
            && name.starts_with("conversations-")
        {
            let is_encrypted = name.contains("-v2-") || name.contains("-v3-");
            dirs.push((base.to_path_buf(), is_encrypted));
            return dirs;
        }

        // 2. Check children (standard behavior)
        for entry in
            super::checked_scan::read_dir_optional_entries_or_record_failure(failures, base)
        {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            // Check for conversation directories
            if name.starts_with("conversations-") {
                // v1 (unencrypted) or v2/v3 (encrypted)
                let is_encrypted = name.contains("-v2-") || name.contains("-v3-");
                dirs.push((path, is_encrypted));
            }
        }

        // Keep connector traversal deterministic across filesystems/runs.
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        dirs
    }

    fn looks_like_base(path: &Path) -> bool {
        if !path.is_dir() {
            return false;
        }

        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("conversations-"))
        {
            return true;
        }

        fs::read_dir(path)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry.file_name().to_str().is_some_and(|name| {
                        name.starts_with("conversations-") && entry.path().is_dir()
                    })
                })
            })
            .unwrap_or(false)
    }

    fn append_explicit_roots(roots: &mut Vec<PathBuf>, base: &Path) {
        if Self::looks_like_base(base) || super::checked_scan::explicit_root_has_io_failure(base) {
            roots.push(base.to_path_buf());
        }

        let candidates = [
            base.join("com.openai.chat"),
            base.join("Library/Application Support/com.openai.chat"),
            base.join("AppData/Roaming/com.openai.chat"),
        ];

        for candidate in candidates {
            if Self::looks_like_base(&candidate)
                || super::checked_scan::explicit_root_has_io_failure(&candidate)
            {
                roots.push(candidate);
            }
        }
    }

    fn conversation_files(
        dir_path: &Path,
        excluded_paths: &[PathBuf],
        failures: &mut super::checked_scan::ScanFailures,
    ) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in super::checked_scan::checked_walk(
            dir_path,
            1,
            |path| path_is_excluded(path, excluded_paths),
            failures,
        ) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str());
            if ext == Some("json") || ext == Some("data") {
                files.push(path.to_path_buf());
            }
        }
        // Keep connector traversal deterministic across filesystems/runs.
        files.sort();
        files
    }

    fn source_roots(ctx: &ScanContext) -> Vec<ScanRoot> {
        let mut roots: Vec<ScanRoot> = if ctx.use_default_detection() {
            if Self::looks_like_base(&ctx.data_dir) {
                vec![ScanRoot::local(ctx.data_dir.clone())]
            } else if ctx.allow_local_default_stores
                && let Some(default_base) = Self::app_support_dir()
            {
                vec![ScanRoot::local(default_base)]
            } else {
                Vec::new()
            }
        } else {
            let mut explicit = Vec::new();
            for root in &ctx.scan_roots {
                let mut candidates = Vec::new();
                Self::append_explicit_roots(&mut candidates, &root.path);
                explicit.extend(candidates.into_iter().map(|path| root.with_path(path)));
            }
            explicit
        };

        roots.sort_by(|a, b| a.path.cmp(&b.path));
        roots.dedup_by(|a, b| a.path == b.path);
        roots
    }

    fn effective_encryption_key(&self, allow_local_default_stores: bool) -> Option<[u8; KEY_SIZE]> {
        self.encryption_key.or_else(|| {
            allow_local_default_stores
                .then(|| {
                    Self::load_encryption_key_from_env()
                        .or_else(Self::load_encryption_key_from_file)
                })
                .flatten()
        })
    }

    fn discover_sources(&self, ctx: &ScanContext) -> Result<Vec<DiscoveredSourceFile>> {
        let excluded_paths = excluded_scan_paths_from_env()?;
        let encryption_key = self.effective_encryption_key(ctx.allow_local_default_stores);
        let mut failures = super::checked_scan::ScanFailures::sources("ChatGPT discovery");
        let mut out = Vec::new();
        for root in Self::source_roots(ctx) {
            if !failures.check_candidate_path_or_record_failure(&root.path)
                || path_is_excluded(&root.path, &excluded_paths)
            {
                continue;
            }
            let conv_dirs = Self::find_conversation_dirs(&root.path, &mut failures);
            for (dir_path, is_encrypted) in conv_dirs {
                if path_is_excluded(&dir_path, &excluded_paths) {
                    continue;
                }
                if is_encrypted && encryption_key.is_none() {
                    continue;
                }
                for path in Self::conversation_files(&dir_path, &excluded_paths, &mut failures) {
                    if path_is_excluded(&path, &excluded_paths)
                        || !file_modified_since(&path, ctx.since_ts)
                    {
                        continue;
                    }
                    out.push(
                        DiscoveredSourceFile::new(
                            "chatgpt",
                            &root,
                            path,
                            DiscoveredSourceRole::PrimarySessionLog,
                            true,
                        )
                        .with_fs_metadata(),
                    );
                }
            }
        }
        failures.finish()?;
        Ok(out)
    }

    /// Decrypt an encrypted conversation file
    #[cfg(test)]
    fn decrypt_file(&self, data: &[u8]) -> Result<Vec<u8>> {
        Self::decrypt_file_with_key(self.encryption_key, data)
    }

    fn decrypt_file_with_key(key: Option<[u8; KEY_SIZE]>, data: &[u8]) -> Result<Vec<u8>> {
        let key = key.ok_or_else(|| {
            anyhow::anyhow!(
                "No encryption key available. Set CHATGPT_ENCRYPTION_KEY env var or create key file."
            )
        })?;

        if data.len() < NONCE_SIZE + TAG_SIZE {
            anyhow::bail!("Encrypted data too short: {} bytes", data.len());
        }

        // Extract nonce from the beginning. (`Nonce::from_slice` is
        // deprecated in aes-gcm 0.11; TryFrom keeps the length check
        // explicit.)
        let nonce = Nonce::try_from(&data[..NONCE_SIZE])
            .map_err(|_| anyhow::anyhow!("invalid nonce length in encrypted file"))?;

        // The rest is ciphertext + tag
        let ciphertext = &data[NONCE_SIZE..];

        // Create cipher and decrypt
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;

        let plaintext = cipher
            .decrypt(&nonce, ciphertext)
            .map_err(|e| anyhow::anyhow!("Decryption failed: {}", e))?;

        Ok(plaintext)
    }

    /// Parse a conversation file (JSON or encrypted data format)
    #[cfg(test)]
    fn parse_conversation_file(
        &self,
        path: &Path,
        since_ts: Option<i64>,
        is_encrypted: bool,
    ) -> Result<Option<NormalizedConversation>> {
        Self::parse_conversation_file_with_key(path, since_ts, is_encrypted, self.encryption_key)
    }

    fn parse_conversation_file_with_key(
        path: &Path,
        _since_ts: Option<i64>,
        is_encrypted: bool,
        encryption_key: Option<[u8; KEY_SIZE]>,
    ) -> Result<Option<NormalizedConversation>> {
        // Enforce the budget while reading, before decrypting or allocating
        // a second buffer. Ciphertext is binary and must not be UTF-8 decoded.
        let content_bytes = super::utils::read_capped_bytes(path)
            .with_context(|| format!("read {}", path.display()))?
            .with_context(|| format!("{} exceeds the 100 MiB read limit", path.display()))?;

        // Decrypt if necessary
        let content = if is_encrypted {
            let decrypted = Self::decrypt_file_with_key(encryption_key, &content_bytes)?;
            String::from_utf8(decrypted).with_context(|| {
                format!(
                    "decrypted content is not valid UTF-8 from {}",
                    path.display()
                )
            })?
        } else {
            String::from_utf8(content_bytes)
                .with_context(|| format!("content is not valid UTF-8 from {}", path.display()))?
        };

        let val: Value = serde_json::from_str(&content)
            .with_context(|| format!("parse JSON from {}", path.display()))?;

        let mut messages = Vec::new();
        let mut started_at: Option<i64> = None;
        let mut ended_at: Option<i64> = None;

        // Extract conversation ID
        let conv_id = val
            .get("id")
            .or_else(|| val.get("conversation_id"))
            .and_then(|v| v.as_str())
            .or_else(|| path.file_stem().and_then(|s| s.to_str()))
            .map(String::from);

        // Extract title
        let title = val.get("title").and_then(|v| v.as_str()).map(String::from);

        let mut mapping_layout = None;

        // Parse messages from mapping structure (ChatGPT format)
        if let Some(mapping) = val.get("mapping").and_then(|v| v.as_object()) {
            let layout =
                analyze_mapping_graph(mapping, val.get("current_node").and_then(Value::as_str));

            for ordered in &layout.messages {
                let parent = ordered.parent.clone();
                let node_id = ordered.node_id.clone();
                let msg = ordered.message;
                // Get role
                let role = msg
                    .get("author")
                    .and_then(|a| a.get("role"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("assistant");

                // Skip system messages
                if role == "system" {
                    continue;
                }

                // Get content
                let content_val = msg.get("content");
                let raw_content_str = content_val.map_or_else(String::new, |content| {
                    let from_parts = content
                        .get("parts")
                        .filter(|parts| parts.is_array() || parts.is_object())
                        .map(Self::flatten_typed_content)
                        .filter(|s| !s.trim().is_empty());
                    from_parts.unwrap_or_else(|| Self::flatten_typed_content(content))
                });

                let invocations = Self::extract_message_invocations(msg, role, &raw_content_str);
                let content_str = if raw_content_str.trim().is_empty() {
                    if invocations.is_empty() {
                        continue;
                    }
                    invocations
                        .iter()
                        .map(|inv| format!("[Tool: {}]", inv.name))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    raw_content_str
                };

                // Get timestamp (ChatGPT uses float seconds)
                let created_at = msg
                    .get("create_time")
                    .and_then(|v| {
                        v.as_f64()
                            .filter(|ts| ts.is_finite() && (ts * 1000.0).abs() <= i64::MAX as f64)
                            .map(|ts| (ts * 1000.0).round() as i64)
                            .or_else(|| crate::connectors::utils::parse_timestamp(v))
                    });

                // NOTE: Do NOT filter individual messages by timestamp here!
                // The file-level check in file_modified_since() is sufficient.
                // Filtering messages would cause older messages to be lost when
                // the file is re-indexed after new messages are added.

                started_at = match (started_at, created_at) {
                    (Some(curr), Some(ts)) => Some(curr.min(ts)),
                    (None, Some(ts)) => Some(ts),
                    (other, None) => other,
                };
                ended_at = match (ended_at, created_at) {
                    (Some(curr), Some(ts)) => Some(curr.max(ts)),
                    (None, Some(ts)) => Some(ts),
                    (Some(curr), None) => Some(curr),
                    (None, None) => None,
                };

                // Get model info
                let model = msg
                    .get("metadata")
                    .and_then(|m| m.get("model_slug"))
                    .and_then(|v| v.as_str())
                    .map(String::from);

                let mut extra = msg.clone();
                if let Some(obj) = extra.as_object_mut() {
                    let cass = obj.entry("cass").or_insert_with(|| serde_json::json!({}));
                    if let Some(cass) = cass.as_object_mut() {
                        cass.insert(
                            "chatgpt_graph".into(),
                            serde_json::json!({
                                "node_id": node_id,
                                "parent_id": parent,
                                "is_active_branch": ordered.is_active_branch,
                                "active_branch_index": ordered.active_branch_index,
                                "branch_order": ordered.branch_order,
                                "branch_root_id": ordered.branch_root_id,
                            }),
                        );
                        if !invocations.is_empty() {
                            cass.insert("tool_call_count".into(), Value::from(invocations.len()));
                        }
                    }
                }

                messages.push(NormalizedMessage {
                    idx: messages.len() as i64,
                    role: role.to_string(),
                    author: model,
                    created_at,
                    content: content_str,
                    extra,
                    invocations,
                    snippets: Vec::new(),
                });
            }

            mapping_layout = Some(layout);
        }

        // Also try simple messages array format
        if messages.is_empty()
            && let Some(msgs) = val.get("messages").and_then(|v| v.as_array())
        {
            for item in msgs {
                let role = item
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("assistant");

                if role == "system" {
                    continue;
                }

                let raw_content = item
                    .get("content")
                    .map_or_else(String::new, Self::flatten_typed_content);
                let invocations = Self::extract_message_invocations(item, role, &raw_content);
                let content = if raw_content.trim().is_empty() {
                    if invocations.is_empty() {
                        continue;
                    }
                    invocations
                        .iter()
                        .map(|inv| format!("[Tool: {}]", inv.name))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    raw_content
                };

                let created_at = item
                    .get("timestamp")
                    .or_else(|| item.get("create_time"))
                    .and_then(parse_timestamp);

                // NOTE: Do NOT filter individual messages by timestamp here!
                // File-level check is sufficient for incremental indexing.

                started_at = match (started_at, created_at) {
                    (Some(curr), Some(ts)) => Some(curr.min(ts)),
                    (None, Some(ts)) => Some(ts),
                    (other, None) => other,
                };
                ended_at = match (ended_at, created_at) {
                    (Some(curr), Some(ts)) => Some(curr.max(ts)),
                    (None, Some(ts)) => Some(ts),
                    (Some(curr), None) => Some(curr),
                    (None, None) => None,
                };

                let mut extra = item.clone();
                if !invocations.is_empty()
                    && let Some(obj) = extra.as_object_mut()
                {
                    obj.insert(
                        "cass".to_string(),
                        serde_json::json!({ "tool_call_count": invocations.len() }),
                    );
                }

                messages.push(NormalizedMessage {
                    idx: messages.len() as i64,
                    role: role.to_string(),
                    author: None,
                    created_at,
                    content,
                    extra,
                    invocations,
                    snippets: Vec::new(),
                });
            }
        }

        if messages.is_empty() {
            return Ok(None);
        }

        let mapping_graph = val
            .get("mapping")
            .and_then(Value::as_object)
            .map(|mapping| {
                mapping
                    .iter()
                    .map(|(id, node)| {
                        let layout = mapping_layout
                            .as_ref()
                            .and_then(|graph| graph.nodes.get(id));
                        (
                            id.clone(),
                            serde_json::json!({
                                "parent": node.get("parent"),
                                "children": node.get("children"),
                                "message_id": node.pointer("/message/id"),
                                "is_active_branch": layout.is_some_and(|layout| layout.is_active_branch),
                                "active_branch_index": layout.and_then(|layout| layout.active_branch_index),
                                "branch_order": layout.map(|layout| layout.branch_order),
                                "branch_root_id": layout.and_then(|layout| layout.branch_root_id.clone()),
                            }),
                        )
                    })
                    .collect::<JsonMap<String, Value>>()
            });
        let active_branch = mapping_layout
            .as_ref()
            .map(|layout| layout.active_branch_node_ids.clone());
        let branch_provenance = mapping_layout.as_ref().map(|layout| {
            serde_json::json!({
                "ordering_policy": if layout.active_branch_node_ids.is_empty() {
                    "timestamp_fallback_without_valid_current_node"
                } else {
                    "active_chain_then_deterministic_branch_topology"
                },
                "missing_current_node": layout.missing_current_node,
                "invalid_current_node": layout.invalid_current_node,
                "missing_parent_ids": layout.missing_parent_ids,
                "cycle_node_ids": layout.cycle_node_ids,
                "orphan_node_ids": layout.orphan_node_ids,
            })
        });

        Ok(Some(NormalizedConversation {
            agent_slug: "chatgpt".to_string(),
            external_id: conv_id,
            title,
            workspace: None, // ChatGPT doesn't have workspace concept
            source_path: path.to_path_buf(),
            started_at,
            ended_at,
            metadata: serde_json::json!({
                "source": if is_encrypted { "chatgpt_desktop_encrypted" } else { "chatgpt_desktop" },
                "model": val.get("model").and_then(|v| v.as_str()),
                "encrypted": is_encrypted,
                // Preserve topology separately from rendering order, including
                // roots/system nodes that are not emitted as messages. Keep all
                // branches until the caller chooses an explicit branch policy.
                "current_node": val.get("current_node"),
                "active_branch": active_branch,
                "mapping_graph": mapping_graph,
                "branch_provenance": branch_provenance,
            }),
            messages,
        }))
    }

    /// Flatten the string/array/object content shapes ChatGPT writes for both
    /// exported `messages[].content` arrays and graph `content.parts` entries.
    ///
    /// Only explicit text-bearing fields are surfaced. Opaque media/file payloads
    /// are ignored rather than replaced with invented prose, while typed tool
    /// blocks keep the established compact marker so text adjacent to a tool
    /// call is not discarded with the rest of the block array. Traversal and
    /// output are bounded so hostile nested fragments cannot amplify a small
    /// source into unbounded recursion or memory use.
    fn flatten_typed_content(value: &Value) -> String {
        const MAX_DEPTH: usize = 16;
        const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

        fn append_segment(out: &mut String, segment: &str) {
            if segment.is_empty() || out.len() >= MAX_OUTPUT_BYTES {
                return;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            let remaining = MAX_OUTPUT_BYTES.saturating_sub(out.len());
            if segment.len() <= remaining {
                out.push_str(segment);
            } else {
                let mut end = remaining.min(segment.len());
                while !segment.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&segment[..end]);
            }
        }

        fn object_type(item: &Value) -> Option<&str> {
            item.get("type")
                .or_else(|| item.get("content_type"))
                .and_then(Value::as_str)
        }

        fn is_opaque_media_type(kind: Option<&str>) -> bool {
            kind.is_some_and(|kind| {
                matches!(
                    kind,
                    "audio"
                        | "input_audio"
                        | "image"
                        | "image_url"
                        | "input_image"
                        | "video"
                        | "file"
                        | "binary"
                        | "asset"
                        | "multimodal"
                )
            })
        }

        fn flatten_into(value: &Value, depth: usize, out: &mut String) {
            if depth > MAX_DEPTH || out.len() >= MAX_OUTPUT_BYTES {
                return;
            }
            if let Some(text) = value.as_str() {
                append_segment(out, text);
                return;
            }
            if let Some(items) = value.as_array() {
                for item in items {
                    flatten_into(item, depth + 1, out);
                }
                return;
            }
            if !value.is_object() {
                return;
            }

            let kind = object_type(value);
            // Text/transcript fields are explicit textual representations even
            // when the surrounding block is audio or multimodal. Arrays/objects
            // under them are flattened recursively for structured text blocks.
            for key in ["text", "transcript"] {
                if let Some(text) = value.get(key) {
                    flatten_into(text, depth + 1, out);
                }
            }

            // `content` is structural in OpenAI content-part arrays and in
            // ChatGPT's nested typed blocks. For media blobs, however, a string
            // in this field is commonly opaque bytes/base64 rather than prose;
            // never surface those bytes as conversation text.
            if let Some(content) = value.get("content")
                && !(is_opaque_media_type(kind) && content.is_string())
            {
                flatten_into(content, depth + 1, out);
            }
            if let Some(parts) = value.get("parts") {
                flatten_into(parts, depth + 1, out);
            }

            // Tool blocks are not prose, but a compact marker preserves the
            // turn boundary in legacy consumers that only read `content`; the
            // structured invocation remains the authoritative representation.
            if matches!(kind, Some("tool_use" | "tool_call"))
                && value.get("text").is_none()
                && value.get("transcript").is_none()
            {
                let name = value
                    .get("name")
                    .or_else(|| value.pointer("/function/name"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                append_segment(out, &format!("[Tool: {name}]"));
            }
        }

        let mut out = String::new();
        flatten_into(value, 0, &mut out);
        out
    }

    fn extract_message_invocations(
        msg: &Value,
        role: &str,
        content_text: &str,
    ) -> Vec<NormalizedInvocation> {
        let parse_json_or_clone = |v: &Value| -> Value {
            v.as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_else(|| v.clone())
        };
        let mut invocations = Vec::new();

        // 1. OpenAI-style tool_calls array (top-level or under metadata)
        for ptr in ["/tool_calls", "/metadata/tool_calls"] {
            if let Some(arr) = msg.pointer(ptr).and_then(Value::as_array) {
                for item in arr {
                    let func = item.get("function");
                    let Some(name) = item
                        .get("name")
                        .or_else(|| func.and_then(|f| f.get("name")))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let call_id = item
                        .get("id")
                        .or_else(|| item.get("call_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let arguments = item
                        .get("arguments")
                        .or_else(|| item.get("input"))
                        .or_else(|| func.and_then(|f| f.get("arguments")))
                        .filter(|v| !v.is_null())
                        .map(parse_json_or_clone);
                    invocations.push(NormalizedInvocation {
                        kind: "tool".to_string(),
                        name: name.to_string(),
                        raw_name: None,
                        call_id,
                        arguments,
                    });
                }
            }
        }

        // 2. ChatGPT invoked_plugin metadata
        if let Some(plugin) = msg
            .pointer("/metadata/invoked_plugin")
            .and_then(Value::as_object)
            && let Some(namespace) = plugin
                .get("namespace")
                .or_else(|| plugin.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let call_id = plugin
                .get("plugin_id")
                .or_else(|| plugin.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            invocations.push(NormalizedInvocation {
                kind: "tool".to_string(),
                name: namespace.to_string(),
                raw_name: None,
                call_id,
                arguments: None,
            });
        }

        // 3. ChatGPT assistant messages directed at a tool recipient (e.g. "python", "browser", "dalle.text2im", "web.run", "bio")
        if role == "assistant"
            && let Some(recipient) = msg
                .get("recipient")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|r| !r.is_empty() && *r != "all")
        {
            let arguments = if content_text.trim().is_empty() {
                None
            } else {
                Some(
                    serde_json::from_str::<Value>(content_text.trim())
                        .unwrap_or_else(|_| serde_json::json!({ "input": content_text })),
                )
            };
            invocations.push(NormalizedInvocation {
                kind: "tool".to_string(),
                name: recipient.to_string(),
                raw_name: None,
                call_id: msg
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                arguments,
            });
        }

        // 4. Content block arrays (tool_use), including ChatGPT graph
        // `content.parts` arrays and wrapper blocks that carry nested parts.
        if let Some(content) = msg.get("content") {
            if content.is_array() {
                invocations.extend(extract_invocations_from_content_blocks(content));
            }
            if let Some(parts) = content.get("parts").filter(|v| v.is_array()) {
                invocations.extend(extract_invocations_from_content_blocks(parts));
            }
        }

        unwrap_skill_invocations(&mut invocations);
        invocations
    }
}

impl Connector for ChatGptConnector {
    fn detect(&self) -> DetectionResult {
        franken_detection_for_connector("chatgpt").unwrap_or_else(DetectionResult::not_found)
    }

    fn scan(&self, ctx: &ScanContext) -> Result<Vec<NormalizedConversation>> {
        let mut all_convs = Vec::new();
        self.scan_with_callback(ctx, &mut |conv| {
            all_convs.push(conv);
            Ok(())
        })?;
        Ok(all_convs)
    }

    fn supports_streaming_scan(&self) -> bool {
        true
    }

    fn scan_with_callback(
        &self,
        ctx: &ScanContext,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> Result<()>,
    ) -> Result<()> {
        self.scan_with_source_boundaries(ctx, &mut SourceScanHooks::default(), on_conversation)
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
        let excluded_paths = excluded_scan_paths_from_env()?;
        let roots = Self::source_roots(ctx);
        let encryption_key = self.effective_encryption_key(ctx.allow_local_default_stores);
        let mut failures = super::checked_scan::ScanFailures::sources("ChatGPT");

        for root in roots {
            if !failures.check_candidate_path_or_record_failure(&root.path)
                || path_is_excluded(&root.path, &excluded_paths)
            {
                continue;
            }

            let conv_dirs = Self::find_conversation_dirs(&root.path, &mut failures);

            for (dir_path, is_encrypted) in conv_dirs {
                if path_is_excluded(&dir_path, &excluded_paths) {
                    continue;
                }
                // Skip encrypted directories if we don't have a key
                if is_encrypted && encryption_key.is_none() {
                    tracing::debug!(
                        path = %dir_path.display(),
                        "chatgpt skipping encrypted directory (no decryption key)"
                    );
                    continue;
                }

                // Walk through conversation files
                for path in Self::conversation_files(&dir_path, &excluded_paths, &mut failures) {
                    if path_is_excluded(&path, &excluded_paths)
                        || !file_modified_since(&path, ctx.since_ts)
                    {
                        continue;
                    }

                    let discovered = DiscoveredSourceFile::new(
                        "chatgpt",
                        &root,
                        path.clone(),
                        DiscoveredSourceRole::PrimarySessionLog,
                        true,
                    )
                    .with_fs_metadata();
                    if !hooks.should_scan(&discovered) {
                        continue;
                    }
                    ctx.tick();

                    match Self::parse_conversation_file_with_key(
                        &path,
                        ctx.since_ts,
                        is_encrypted,
                        encryption_key,
                    ) {
                        Ok(Some(mut conv)) => {
                            root.apply_workspace_rewrite(&mut conv);
                            tracing::debug!(
                                path = %path.display(),
                                messages = conv.messages.len(),
                                encrypted = is_encrypted,
                                "chatgpt extracted conversation"
                            );
                            on_conversation(conv)?;
                            if !discovered.fs_metadata_changed() {
                                hooks.complete(&SourceCompletion {
                                    source: discovered,
                                    required_sidecars: Vec::new(),
                                    conversations_emitted: 1,
                                })?;
                            }
                        }
                        Ok(None) => {
                            tracing::debug!(
                                path = %path.display(),
                                "chatgpt no messages in conversation"
                            );
                        }
                        Err(e) => {
                            if is_encrypted {
                                tracing::warn!(
                                    path = %path.display(),
                                    error = %e,
                                    "chatgpt failed to decrypt/parse conversation (key might be wrong)"
                                );
                            } else {
                                tracing::warn!(
                                    path = %path.display(),
                                    error = %e,
                                    "chatgpt failed to parse conversation"
                                );
                            }
                            failures.record(&path, e);
                        }
                    }
                }
            }
        }

        failures.finish()
    }

    fn discover_source_files(&self, ctx: &ScanContext) -> Result<Vec<DiscoveredSourceFile>> {
        self.discover_sources(ctx)
    }
}

#[cfg(test)]
mod tests;
