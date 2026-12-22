//! Devin CLI connector (Cognition).
//!
//! The Devin CLI keeps every local session in ONE shared SQLite store,
//! `~/.local/share/devin/cli/sessions.db` (cass #449):
//!
//! - `sessions` — `id`, `title`, `working_directory`, `model`, `agent_mode`,
//!   `created_at` / `last_activity_at` (epoch **seconds**), `main_chain_id`
//!   (nullable), `hidden` (retired sessions that `devin list` omits).
//! - `message_nodes` — a *forest*, not a list: `session_id`, `node_id`,
//!   `parent_node_id`, `chat_message` (JSON), `created_at`. Branches are
//!   retries and edits; the live conversation is the parent chain that ends
//!   at `sessions.main_chain_id`. Replaying every row would interleave
//!   abandoned turns with the real ones (surveys of real stores put ~87% of
//!   the table off-chain), so the scan projects the main chain only.
//!
//! `chat_message` shapes, by `role`:
//! - `system` — `{message_id, role, content, metadata}` (not indexed);
//! - `user` — same, plus optional `images` (inline base64) and
//!   `metadata.is_user_input`;
//! - `assistant` — plus `tool_calls[] {id, index, kind, name, arguments}`
//!   where `arguments` is a JSON **object**, and `thinking {signature, thinking}`;
//! - `tool` — plus `tool_call_id` and optional `images`.
//!
//! `content` is a plain string in every observed node; the OpenAI-style parts
//! array is accepted too. Image payloads never reach the indexed text — an
//! `[image]` marker stands in for each one.
//!
//! Read-only: the store is opened through the F9 helper's strict never-write
//! mode (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_STRICT_READ_ONLY`, with a busy
//! timeout because the live CLI may hold it open), so no sidecar of the
//! user's store is ever created or modified. Devin's cloud sessions are not
//! on disk and are out of scope here.

#![allow(clippy::doc_markdown, clippy::too_many_lines)]

use std::path::PathBuf;

use super::utils::excluded_scan_paths_from_env;
use super::{Connector, franken_detection_for_connector};
use crate::types::{DetectionResult, NormalizedConversation};

#[cfg(feature = "devin")]
use std::collections::{HashMap, HashSet};
#[cfg(feature = "devin")]
use std::path::Path;

#[cfg(feature = "devin")]
use anyhow::{Context, Result};

#[cfg(feature = "devin")]
use super::scan::{
    DiscoveredSourceFile, DiscoveredSourceRole, ScanContext, ScanRoot, SourceCompletion,
    SourceScanHooks,
};
#[cfg(feature = "devin")]
use super::sqlite_dependencies::{
    dependency_sources_changed, sqlite_sidecar_paths, sqlite_sidecar_source,
    sqlite_sidecars_excluded, sqlite_sidecars_modified_since,
};
#[cfg(feature = "devin")]
use super::sqlite_sync::{
    Connection, ConnectionExt, Row, RowExt, open_read_only_with_snapshot_fallback, params,
};
#[cfg(feature = "devin")]
use super::utils::{
    env_path_nonempty, file_modified_since, path_is_excluded, unwrap_skill_invocations,
};
#[cfg(feature = "devin")]
use crate::types::{NormalizedInvocation, NormalizedMessage};

// Local fix (cass review 2026-11-02, F4).
#[cfg(feature = "devin")]
mod batched_chain;
// Local fix (cass review 2026-11-02, F5).
#[cfg(feature = "devin")]
mod acp_store;
#[cfg(feature = "devin")]
mod checked_scan;
#[cfg(feature = "devin")]
mod subagent_tree;
#[cfg(feature = "devin")]
mod tool_calls;

/// Override for the Devin data location. Accepts the `sessions.db` file, the
/// `cli` directory holding it, or the `devin` data root above that.
pub const DEVIN_DATA_ROOT_ENV: &str = "CASS_DEVIN_DATA_ROOT";

/// Upper bound on one `parent_node_id` walk. Nothing in the schema forbids a
/// cycle, and a real conversation is two orders of magnitude shorter.
#[cfg(feature = "devin")]
const MAX_CHAIN_DEPTH: usize = 50_000;

/// Serialized `tool_calls[].arguments` larger than this are replaced by a
/// size marker so one giant payload cannot dominate a message.
#[cfg(feature = "devin")]
const MAX_TOOL_ARGUMENTS_BYTES: usize = 32 * 1024;

pub struct DevinConnector;

impl Default for DevinConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl DevinConnector {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Resolve `sessions.db` from an override value that may name the file,
    /// its `cli` directory, or the `devin` data root.
    #[must_use]
    pub fn database_path_from_root(root: &std::path::Path) -> PathBuf {
        if root.extension().is_some_and(|ext| ext == "db") {
            return root.to_path_buf();
        }
        let direct = root.join("sessions.db");
        if direct.is_file() {
            return direct;
        }
        let nested = root.join("cli").join("sessions.db");
        if nested.is_file() {
            return nested;
        }
        direct
    }

    /// Default store: `~/.local/share/devin/cli/sessions.db` on every
    /// platform (the CLI does not use the macOS `Application Support` dir).
    #[cfg(feature = "devin")]
    fn default_database_path() -> Option<PathBuf> {
        dirs::home_dir().map(|home| {
            home.join(".local")
                .join("share")
                .join("devin")
                .join("cli")
                .join("sessions.db")
        })
    }

    /// Default Devin IDE `acp-messages` store directories across platforms.
    #[cfg(feature = "devin")]
    fn default_acp_messages_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(config_dir) = dirs::config_dir() {
            dirs.push(config_dir.join("Devin").join("User").join("acp-messages"));
        }
        if let Some(home) = dirs::home_dir() {
            for rel in [
                &[
                    "Library",
                    "Application Support",
                    "Devin",
                    "User",
                    "acp-messages",
                ][..],
                &[".config", "Devin", "User", "acp-messages"][..],
                &["AppData", "Roaming", "Devin", "User", "acp-messages"][..],
            ] {
                let path = rel.iter().fold(home.clone(), |p, seg| p.join(seg));
                if !dirs.contains(&path) {
                    dirs.push(path);
                }
            }
        }
        dirs
    }

    /// Whether `path` looks like a Devin IDE `acp-messages/<uuid>.db` store
    /// (excluding CLI `sessions.db`, viewer caches, and dotfiles).
    #[cfg(feature = "devin")]
    fn is_acp_db_file(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        if path.extension().is_none_or(|ext| ext != "db") {
            return false;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        !name.starts_with('.') && name != "sessions.db" && !name.starts_with("viewer_")
    }

    #[cfg(feature = "devin")]
    fn push_acp_dir_dbs(
        dir: &Path,
        out: &mut Vec<PathBuf>,
        failures: &mut super::checked_scan::ScanFailures,
    ) {
        let entries = super::checked_scan::read_dir_entries_or_record_failure(failures, dir);
        let mut found: Vec<PathBuf> = entries
            .into_iter()
            .map(|e| e.path())
            .filter(|p| Self::is_acp_db_file(p))
            .collect();
        found.sort();
        out.extend(found);
    }

    /// Resolve Devin IDE `acp-messages/*.db` stores from a root path that may
    /// name one `<uuid>.db`, an `acp-messages` dir, a `User` dir, or the
    /// parent `Devin` dir.
    #[cfg(feature = "devin")]
    fn collect_acp_dbs_from_root(
        root: &Path,
        failures: &mut super::checked_scan::ScanFailures,
    ) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if root.is_file() {
            if Self::is_acp_db_file(root) {
                out.push(root.to_path_buf());
            }
            return out;
        }
        if !root.is_dir() {
            return out;
        }
        if root.file_name().and_then(|n| n.to_str()) == Some("acp-messages") {
            Self::push_acp_dir_dbs(root, &mut out, failures);
        }
        let direct_acp = root.join("acp-messages");
        if direct_acp.is_dir() {
            Self::push_acp_dir_dbs(&direct_acp, &mut out, failures);
        }
        let user_acp = root.join("User").join("acp-messages");
        if user_acp.is_dir() {
            Self::push_acp_dir_dbs(&user_acp, &mut out, failures);
        }
        out
    }
}

#[cfg(feature = "devin")]
impl DevinConnector {
    /// Collect both CLI (`sessions.db`) and IDE (`acp-messages/*.db`) stores
    /// located under `root`.
    fn collect_stores_under_root(
        root: &Path,
        failures: &mut super::checked_scan::ScanFailures,
    ) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let cli_db = Self::database_path_from_root(root);
        if cli_db.is_file() {
            found.push(cli_db);
        }
        found.extend(Self::collect_acp_dbs_from_root(root, failures));
        found
    }

    /// Database candidates for a scan, in precedence order:
    /// a `.db` data_dir; default detection (stores under data_dir scope the
    /// scan, then the env override, then default CLI + IDE locations); or,
    /// with explicit roots, every root that resolves to CLI or IDE stores.
    fn database_candidates(
        ctx: &ScanContext,
        failures: &mut super::checked_scan::ScanFailures,
    ) -> Vec<(ScanRoot, PathBuf)> {
        let mut candidates: Vec<(ScanRoot, PathBuf)> = Vec::new();
        if ctx.data_dir.extension().is_some_and(|ext| ext == "db") {
            candidates.push((ScanRoot::local(ctx.data_dir.clone()), ctx.data_dir.clone()));
        } else if ctx.use_default_detection() {
            let scoped = if ctx.data_dir.as_os_str().is_empty() {
                Vec::new()
            } else {
                Self::collect_stores_under_root(&ctx.data_dir, failures)
            };
            if !scoped.is_empty() {
                for db in scoped {
                    candidates.push((ScanRoot::local(db.clone()), db));
                }
            } else if !ctx.allow_local_default_stores {
                return candidates;
            } else if let Some(root) = env_path_nonempty(DEVIN_DATA_ROOT_ENV) {
                for db in Self::collect_stores_under_root(&root, failures) {
                    candidates.push((ScanRoot::local(db.clone()), db));
                }
            } else {
                if let Some(db) = Self::default_database_path() {
                    candidates.push((ScanRoot::local(db.clone()), db));
                }
                for acp_dir in Self::default_acp_messages_dirs() {
                    for db in Self::collect_acp_dbs_from_root(&acp_dir, failures) {
                        candidates.push((ScanRoot::local(db.clone()), db));
                    }
                }
            }
        } else {
            for scan_root in &ctx.scan_roots {
                if let Some(mirrored) =
                    scan_root.mirrored_store(&[".local", "share", "devin", "cli"])
                {
                    candidates.push((scan_root.clone(), mirrored.join("sessions.db")));
                }
                for ide_rel in [
                    &[
                        "Library",
                        "Application Support",
                        "Devin",
                        "User",
                        "acp-messages",
                    ][..],
                    &[".config", "Devin", "User", "acp-messages"][..],
                    &["AppData", "Roaming", "Devin", "User", "acp-messages"][..],
                ] {
                    if let Some(mirrored) = scan_root.mirrored_store(ide_rel) {
                        for db in Self::collect_acp_dbs_from_root(&mirrored, failures) {
                            candidates.push((scan_root.clone(), db));
                        }
                    }
                }
                let db = Self::database_path_from_root(&scan_root.path);
                candidates.push((scan_root.clone(), db));
                for db in Self::collect_acp_dbs_from_root(&scan_root.path, failures) {
                    candidates.push((scan_root.clone(), db));
                }
            }
        }
        let mut seen = HashSet::new();
        candidates.retain(|(_, db)| db.is_file() && seen.insert(db.clone()));
        candidates
    }

    fn discover_sources(ctx: &ScanContext) -> Result<Vec<DiscoveredSourceFile>> {
        let excluded_paths = excluded_scan_paths_from_env()?;
        let mut traversal_failures = super::checked_scan::ScanFailures::sources("Devin discovery");
        let candidates = Self::database_candidates(ctx, &mut traversal_failures);
        let sources: Vec<_> = candidates
            .into_iter()
            .filter(|(root, db)| {
                !path_is_excluded(&root.path, &excluded_paths)
                    && !path_is_excluded(db, &excluded_paths)
                    && !sqlite_sidecars_excluded(db, &excluded_paths)
                    && (file_modified_since(db, ctx.since_ts)
                        || sqlite_sidecars_modified_since(db, ctx.since_ts, &excluded_paths))
            })
            .flat_map(|(root, db)| {
                let mut sources = vec![
                    DiscoveredSourceFile::new(
                        "devin",
                        &root,
                        db.clone(),
                        DiscoveredSourceRole::SqliteDatabase,
                        true,
                    )
                    .with_fs_metadata(),
                ];
                // A live store's truth spans the db and its -wal (+ -shm): a
                // WAL-only commit leaves the primary file's size and mtime
                // untouched, so the sidecars observed here are the reuse
                // evidence that still sees it — the same discovery contract
                // the shelley connector keeps for its SQLite stores.
                for (sidecar, required_for_reconstruction) in sqlite_sidecar_paths(&db) {
                    if sidecar.is_file() {
                        sources.push(
                            DiscoveredSourceFile::new(
                                "devin",
                                &root,
                                sidecar,
                                DiscoveredSourceRole::MetadataSidecar,
                                required_for_reconstruction,
                            )
                            .with_fs_metadata(),
                        );
                    }
                }
                sources
            })
            .collect();
        traversal_failures.finish()?;
        Ok(sources)
    }

    /// Dispatch a discovered SQLite store to either the CLI (`sessions.db`) or
    /// IDE (`acp-messages/<uuid>.db`) extractor.
    fn extract_store(db_path: &Path, since_ts: Option<i64>) -> Result<DevinExtraction> {
        if db_path.file_name().and_then(|n| n.to_str()) == Some("sessions.db") {
            return Self::extract_from_sqlite_report(db_path, since_ts);
        }
        if db_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("acp-messages")
        {
            return acp_store::extract_acp_store(db_path, since_ts)
                .map(Self::extraction_without_chain_failures);
        }
        let conn = open_read_only_with_snapshot_fallback(db_path.to_string_lossy().as_ref())
            .with_context(|| format!("failed to open Devin db: {}", db_path.display()))?;
        conn.execute("PRAGMA busy_timeout = 5000;")
            .context("failed to set busy_timeout on Devin db")?;
        let tables: Vec<String> = conn
            .query_map_collect(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('sessions', 'messages')",
                params![],
                |row| row.get_typed(0),
            )
            .with_context(|| format!("failed to probe Devin schema: {}", db_path.display()))?;
        drop(conn);

        if tables.iter().any(|t| t == "sessions") {
            Self::extract_from_sqlite_report(db_path, since_ts)
        } else if tables.iter().any(|t| t == "messages") {
            acp_store::extract_acp_store(db_path, since_ts)
                .map(Self::extraction_without_chain_failures)
        } else {
            Ok(Self::extraction_without_chain_failures(Vec::new()))
        }
    }

    /// Read every visible session's main chain from one store.
    ///
    /// `since_ts` (epoch ms) skips sessions whose `last_activity_at` is
    /// older. Sessions without a live chain or without indexable messages
    /// are skipped; a damaged chain is an explicit error rather than a
    /// silently truncated session.
    pub fn extract_from_sqlite(
        db_path: &Path,
        since_ts: Option<i64>,
    ) -> Result<Vec<NormalizedConversation>> {
        Self::extraction_into_result(Self::extract_from_sqlite_report(db_path, since_ts)?)
    }

    fn extract_from_sqlite_report(
        db_path: &Path,
        since_ts: Option<i64>,
    ) -> Result<DevinExtraction> {
        let conn = open_read_only_with_snapshot_fallback(db_path.to_string_lossy().as_ref())
            .with_context(|| format!("failed to open Devin db: {}", db_path.display()))?;
        conn.execute("PRAGMA busy_timeout = 5000;")
            .context("failed to set busy_timeout on Devin db")?;
        Self::extract_from_sqlite_connection_inner(&conn, db_path, since_ts, None)
    }

    const fn extraction_without_chain_failures(
        conversations: Vec<NormalizedConversation>,
    ) -> DevinExtraction {
        DevinExtraction {
            conversations,
            chain_failures: Vec::new(),
        }
    }

    /// Extract through one deferred read transaction so the session list,
    /// every main-chain batch, and every subagent-forest query observe the
    /// same committed SQLite snapshot.
    #[cfg(test)]
    fn extract_from_sqlite_connection(
        conn: &Connection,
        db_path: &Path,
        since_ts: Option<i64>,
    ) -> Result<Vec<NormalizedConversation>> {
        let extraction = Self::extract_from_sqlite_connection_inner(conn, db_path, since_ts, None)?;
        Self::extraction_into_result(extraction)
    }

    fn extraction_into_result(extraction: DevinExtraction) -> Result<Vec<NormalizedConversation>> {
        let DevinExtraction {
            conversations,
            mut chain_failures,
        } = extraction;
        if let Some(first) = chain_failures.pop() {
            return Err(first.context("Devin store contains a damaged main chain"));
        }
        Ok(conversations)
    }

    fn extract_from_sqlite_connection_inner(
        conn: &Connection,
        db_path: &Path,
        since_ts: Option<i64>,
        after_sessions_query: Option<&dyn Fn()>,
    ) -> Result<DevinExtraction> {
        conn.read_transaction(|conn| {
            Self::extract_sqlite_snapshot(conn, db_path, since_ts, after_sessions_query)
        })
    }

    fn extract_sqlite_snapshot(
        conn: &Connection,
        db_path: &Path,
        since_ts: Option<i64>,
        after_sessions_query: Option<&dyn Fn()>,
    ) -> Result<DevinExtraction> {
        let sessions = Self::load_sessions(conn)?;
        if let Some(hook) = after_sessions_query {
            hook();
        }
        let mut conversations = Vec::with_capacity(sessions.len());
        let mut chain_failures = Vec::new();
        let mut seen_ids = HashSet::new();
        for session in sessions {
            if session.id.is_empty() || !seen_ids.insert(session.id.clone()) {
                continue;
            }
            let started_at = epoch_seconds_to_ms(session.created_at);
            let ended_at = epoch_seconds_to_ms(session.last_activity_at);
            let outer_latest = ended_at.or(started_at);
            let incremental_threshold = since_ts.map(|since| since.saturating_sub(1000));
            if let Some(threshold) = incremental_threshold {
                // Session rows use whole-second epoch values while hosts carry
                // millisecond watermarks. Keep one second of rounding slack,
                // and never treat a NULL outer timestamp as epoch zero: an
                // unknown timestamp must fall through to message inspection
                // rather than disappear from every incremental scan.
                if outer_latest.is_some_and(|timestamp| timestamp < threshold) {
                    continue;
                }
            }
            let Some(main_chain_id) = session.main_chain_id else {
                continue;
            };
            let chain =
                match batched_chain::load_main_chain_batched(conn, &session.id, main_chain_id) {
                    Ok(chain) => chain,
                    Err(error) if error.downcast_ref::<DevinChainIntegrityError>().is_some() => {
                        chain_failures.push(error.context(format!(
                            "failed to reconstruct Devin main chain for session {}",
                            session.id
                        )));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
            let mut messages = Vec::new();
            for node in &chain.nodes {
                if let Some(message) = message_from_chat_message(
                    &node.chat_message,
                    epoch_seconds_to_ms(node.created_at),
                    session.model.as_deref(),
                ) {
                    messages.push(message);
                }
            }
            if messages.is_empty() {
                continue;
            }
            assign_message_indices(&mut messages);

            let title = session
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
                .or_else(|| first_user_line_title(&messages));
            let workspace = session
                .working_directory
                .as_deref()
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from);
            let message_started_at = messages.iter().filter_map(|m| m.created_at).min();
            let message_ended_at = messages.iter().filter_map(|m| m.created_at).max();
            conversations.push(NormalizedConversation {
                agent_slug: "devin".into(),
                external_id: Some(session.id.clone()),
                title,
                workspace: workspace.clone(),
                source_path: db_path.join(urlencoding::encode(&session.id).as_ref()),
                started_at: started_at.or(message_started_at),
                ended_at: ended_at.or(message_ended_at),
                metadata: serde_json::json!({
                    "session_id": session.id,
                    "model": session.model,
                    "agent_mode": session.agent_mode,
                    "main_chain_id": main_chain_id,
                    "main_chain_nodes": chain.nodes.len(),
                    "off_chain_nodes": chain.off_chain_nodes,
                    "source": "sqlite",
                    "is_subagent": false,
                }),
                messages,
            });

            if Self::has_subagent_marker_root(conn, &session.id)? {
                Self::extract_subagent_conversations(
                    conn,
                    db_path,
                    &session,
                    workspace.as_deref(),
                    &mut conversations,
                )?;
            }
        }
        Ok(DevinExtraction {
            conversations,
            chain_failures,
        })
    }

    fn has_subagent_marker_root(conn: &Connection, session_id: &str) -> Result<bool> {
        let rows: Vec<i64> = conn
            .query_map_collect(
                "SELECT 1 FROM message_nodes m \
                 WHERE m.session_id = ?1 AND m.parent_node_id IS NULL \
                   AND instr(m.chat_message, ?2) > 0 \
                 LIMIT 1",
                params![session_id, subagent_tree::SUBAGENT_MARKER],
                |row| row.get_typed(0),
            )
            .with_context(|| format!("failed to probe Devin subagent roots for {session_id}"))?;
        Ok(!rows.is_empty())
    }

    fn load_session_forest(
        conn: &Connection,
        session_id: &str,
    ) -> Result<(Vec<subagent_tree::ForestNode>, Vec<Option<i64>>)> {
        let map_row = |row: &Row<'_>| {
            Ok((
                subagent_tree::ForestNode {
                    row_id: row.get_typed(0)?,
                    node_id: row.get_typed(1)?,
                    parent_node_id: row.get_typed(2)?,
                    text: row.get_typed::<Option<String>>(3)?.unwrap_or_default(),
                },
                row.get_typed::<Option<i64>>(4)?,
            ))
        };
        let rows = match conn.query_map_collect(
            "SELECT row_id, node_id, parent_node_id, chat_message, created_at \
             FROM message_nodes WHERE session_id = ?1",
            params![session_id],
            map_row,
        ) {
            Ok(rows) => rows,
            Err(row_id_err) => conn
                .query_map_collect(
                    "SELECT node_id AS row_id, node_id, parent_node_id, chat_message, created_at \
                     FROM message_nodes WHERE session_id = ?1",
                    params![session_id],
                    map_row,
                )
                .with_context(|| {
                    format!(
                        "failed to load Devin message_nodes for {session_id} \
                         (row_id query failed: {row_id_err})"
                    )
                })?,
        };
        Ok(rows.into_iter().unzip())
    }

    fn extract_subagent_conversations(
        conn: &Connection,
        db_path: &Path,
        session: &DevinSession,
        workspace: Option<&Path>,
        conversations: &mut Vec<NormalizedConversation>,
    ) -> Result<()> {
        let (forest, created_ats) = Self::load_session_forest(conn, &session.id)?;
        let roots = subagent_tree::subagent_roots(&forest);
        if roots.is_empty() {
            return Ok(());
        }
        let index_by_id: HashMap<i64, usize> = forest
            .iter()
            .enumerate()
            .map(|(idx, node)| (node.node_id, idx))
            .collect();
        let encoded_sid = urlencoding::encode(&session.id);

        for root in roots {
            let node_ids = subagent_tree::subtree(&forest, root);
            let mut messages = Vec::new();
            let mut min_ts: Option<i64> = None;
            let mut max_ts: Option<i64> = None;
            for node_id in node_ids {
                let Some(&idx) = index_by_id.get(&node_id) else {
                    continue;
                };
                let created_at = created_ats[idx];
                if let Some(ts) = created_at {
                    min_ts = Some(min_ts.map_or(ts, |cur| cur.min(ts)));
                    max_ts = Some(max_ts.map_or(ts, |cur| cur.max(ts)));
                }
                if let Some(msg) = message_from_chat_message(
                    &forest[idx].text,
                    epoch_seconds_to_ms(created_at),
                    session.model.as_deref(),
                ) {
                    messages.push(msg);
                }
            }
            if messages.is_empty() {
                continue;
            }
            assign_message_indices(&mut messages);
            let title = first_user_line_title(&messages);
            let external_id = format!("{}:agent-{root}", session.id);
            let source_path = db_path.join(format!("{encoded_sid}:agent-{root}"));
            conversations.push(NormalizedConversation {
                agent_slug: "devin".into(),
                external_id: Some(external_id),
                title,
                workspace: workspace.map(Path::to_path_buf),
                source_path,
                started_at: epoch_seconds_to_ms(min_ts),
                ended_at: epoch_seconds_to_ms(max_ts),
                metadata: serde_json::json!({
                    "session_id": session.id,
                    "subagent_root_node": root,
                    "source": "sqlite",
                    "is_subagent": true,
                    "parent_id": session.id,
                }),
                messages,
            });
        }
        Ok(())
    }

    fn load_sessions(conn: &Connection) -> Result<Vec<DevinSession>> {
        const COLUMNS: &str = "id, title, working_directory, model, agent_mode, \
                               created_at, last_activity_at, main_chain_id";
        let map_row = |row: &Row<'_>| {
            Ok(DevinSession {
                id: row.get_typed::<Option<String>>(0)?.unwrap_or_default(),
                title: row.get_typed(1)?,
                working_directory: row.get_typed(2)?,
                model: row.get_typed(3)?,
                agent_mode: row.get_typed(4)?,
                created_at: row.get_typed(5)?,
                last_activity_at: row.get_typed(6)?,
                main_chain_id: row.get_typed(7)?,
            })
        };
        // `hidden` marks sessions the CLI retired; they stay in the table but
        // never appear in `devin list`. Older stores may predate the column,
        // so fall back to an unfiltered read rather than failing the scan.
        match conn.query_map_collect(
            &format!("SELECT {COLUMNS} FROM sessions WHERE COALESCE(hidden, 0) = 0"),
            params![],
            map_row,
        ) {
            Ok(rows) => Ok(rows),
            Err(filtered_err) => conn
                .query_map_collect(
                    &format!("SELECT {COLUMNS} FROM sessions"),
                    params![],
                    map_row,
                )
                .with_context(|| {
                    format!("failed to query Devin sessions (hidden filter failed: {filtered_err})")
                }),
        }
    }

    /// Walk `parent_node_id` from the chain tip to its root and return the
    /// chain in reading (root-to-tip) order, plus how many rows of the
    /// session's forest were left out.
    #[cfg(test)]
    fn load_main_chain(conn: &Connection, session_id: &str, tip: i64) -> Result<DevinChain> {
        let edges: Vec<(i64, Option<i64>)> = conn
            .query_map_collect(
                "SELECT node_id, parent_node_id FROM message_nodes WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get_typed(0)?, row.get_typed(1)?)),
            )
            .with_context(|| format!("failed to query Devin message_nodes for {session_id}"))?;
        let parents: HashMap<i64, Option<i64>> = edges.iter().copied().collect();
        let order = walk_main_chain(&parents, tip)?;
        let mut nodes = Vec::with_capacity(order.len());
        for node_id in &order {
            let node = conn
                .query_row_map(
                    "SELECT chat_message, created_at FROM message_nodes \
                     WHERE session_id = ?1 AND node_id = ?2",
                    params![session_id, *node_id],
                    |row| {
                        Ok(DevinNode {
                            chat_message: row.get_typed::<Option<String>>(0)?.unwrap_or_default(),
                            created_at: row.get_typed(1)?,
                        })
                    },
                )
                .with_context(|| {
                    format!("failed to load Devin message node {node_id} of {session_id}")
                })?;
            nodes.push(node);
        }
        Ok(DevinChain {
            off_chain_nodes: edges.len().saturating_sub(order.len()),
            nodes,
        })
    }
}

/// Explicit main-chain integrity failure. A Devin chain is a parent-linked
/// projection of a forest; reaching the end of the rows early is corruption,
/// never an acceptable shorter conversation.
#[cfg(feature = "devin")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum DevinChainIntegrityError {
    #[error("Devin main chain contains a cycle at node {node_id}")]
    Cycle { node_id: i64 },
    #[error("Devin main chain references missing parent/node row {node_id}")]
    MissingParent { node_id: i64 },
    #[error("Devin main chain exceeds the maximum supported depth of {max_depth} nodes")]
    MaxDepthExceeded { max_depth: usize },
}

#[cfg(feature = "devin")]
struct DevinExtraction {
    conversations: Vec<NormalizedConversation>,
    chain_failures: Vec<anyhow::Error>,
}

#[cfg(feature = "devin")]
struct DevinSession {
    id: String,
    title: Option<String>,
    working_directory: Option<String>,
    model: Option<String>,
    agent_mode: Option<String>,
    created_at: Option<i64>,
    last_activity_at: Option<i64>,
    main_chain_id: Option<i64>,
}

#[cfg(feature = "devin")]
struct DevinNode {
    chat_message: String,
    created_at: Option<i64>,
}

#[cfg(feature = "devin")]
struct DevinChain {
    nodes: Vec<DevinNode>,
    off_chain_nodes: usize,
}

/// Root-to-tip node ids of the chain ending at `tip`. Corruption is an
/// explicit typed error rather than a silently truncated partial chain.
#[cfg(feature = "devin")]
fn walk_main_chain(
    parents: &HashMap<i64, Option<i64>>,
    tip: i64,
) -> std::result::Result<Vec<i64>, DevinChainIntegrityError> {
    let mut order = Vec::new();
    let mut visited = HashSet::new();
    let mut cursor = Some(tip);
    while let Some(node_id) = cursor {
        if order.len() >= MAX_CHAIN_DEPTH {
            return Err(DevinChainIntegrityError::MaxDepthExceeded {
                max_depth: MAX_CHAIN_DEPTH,
            });
        }
        if !visited.insert(node_id) {
            return Err(DevinChainIntegrityError::Cycle { node_id });
        }
        let Some(parent) = parents.get(&node_id) else {
            return Err(DevinChainIntegrityError::MissingParent { node_id });
        };
        order.push(node_id);
        cursor = *parent;
    }
    order.reverse();
    Ok(order)
}

#[cfg(feature = "devin")]
fn epoch_seconds_to_ms(seconds: Option<i64>) -> Option<i64> {
    seconds
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| seconds.checked_mul(1000))
}

#[cfg(feature = "devin")]
fn assign_message_indices(messages: &mut [NormalizedMessage]) {
    for (idx, message) in messages.iter_mut().enumerate() {
        message.idx = i64::try_from(idx).unwrap_or(i64::MAX);
    }
}

#[cfg(feature = "devin")]
fn first_user_line_title(messages: &[NormalizedMessage]) -> Option<String> {
    messages
        .iter()
        .find(|message| message.role == "user")
        .and_then(|message| message.content.lines().next())
        .map(|line| line.chars().take(100).collect())
}

/// `content` as text: a plain string, or an OpenAI-style parts array whose
/// `text` parts are joined and whose image parts become `[image]` markers.
#[cfg(feature = "devin")]
fn text_content(content: Option<&serde_json::Value>) -> Option<String> {
    match content? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(parts) => {
            let chunks: Vec<&str> = parts
                .iter()
                .filter_map(|part| match part.get("type").and_then(|t| t.as_str()) {
                    Some("text") => part.get("text").and_then(|t| t.as_str()),
                    Some("image" | "image_url") => Some("[image]"),
                    _ => None,
                })
                .collect();
            (!chunks.is_empty()).then(|| chunks.join("\n"))
        }
        _ => None,
    }
}

/// `[image]` markers for the inline base64 `images` array, so a screenshot
/// payload never reaches the indexed text.
#[cfg(feature = "devin")]
fn image_markers(object: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let count = object.get("images").and_then(|v| v.as_array())?.len();
    (count > 0).then(|| vec!["[image]"; count].join("\n"))
}

#[cfg(feature = "devin")]
fn join_nonempty(parts: &[Option<String>]) -> String {
    parts
        .iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One `message_nodes.chat_message` payload → at most one normalized message.
/// `system` nodes, contentless assistant nodes, and unparseable payloads
/// yield `None`. Visible for tests.
#[cfg(feature = "devin")]
pub(crate) fn message_from_chat_message(
    chat_message: &str,
    created_at: Option<i64>,
    model: Option<&str>,
) -> Option<NormalizedMessage> {
    let value: serde_json::Value = serde_json::from_str(chat_message).ok()?;
    let object = value.as_object()?;
    let role = object.get("role").and_then(|r| r.as_str()).unwrap_or("");
    let content = text_content(object.get("content"));
    let message_id = object
        .get("message_id")
        .and_then(|id| id.as_str())
        .map(str::to_owned);
    let mut extra = serde_json::Map::new();
    if let Some(message_id) = &message_id {
        extra.insert(
            "message_id".into(),
            serde_json::Value::String(message_id.clone()),
        );
    }

    let message = match role {
        "user" => {
            let text = join_nonempty(&[image_markers(object), content]);
            if text.is_empty() {
                return None;
            }
            if let Some(is_user_input) = object
                .get("metadata")
                .and_then(|m| m.get("is_user_input"))
                .and_then(serde_json::Value::as_bool)
            {
                extra.insert(
                    "is_user_input".into(),
                    serde_json::Value::Bool(is_user_input),
                );
            }
            NormalizedMessage {
                idx: 0,
                role: "user".into(),
                author: None,
                created_at,
                content: text,
                extra: serde_json::Value::Object(extra),
                snippets: Vec::new(),
                invocations: Vec::new(),
            }
        }
        "assistant" => {
            let mut invocations = Vec::new();
            let mut call_lines = Vec::new();
            for call in object
                .get("tool_calls")
                .and_then(|calls| calls.as_array())
                .into_iter()
                .flatten()
            {
                let (name, call_id, arguments) = tool_calls::extract_tool_call_fields(call);
                call_lines.push(format!("[tool_call: {name}]"));
                invocations.push(NormalizedInvocation {
                    kind: "tool".into(),
                    name,
                    raw_name: None,
                    call_id,
                    arguments,
                });
            }
            unwrap_skill_invocations(&mut invocations);
            let thinking = object
                .get("thinking")
                .and_then(|t| t.get("thinking"))
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty());
            if let Some(thinking) = thinking {
                extra.insert(
                    "thinking".into(),
                    serde_json::Value::String(thinking.to_owned()),
                );
            }
            if let Some(model_str) = model.filter(|s| !s.trim().is_empty()) {
                extra.insert(
                    "model".into(),
                    serde_json::Value::String(model_str.to_owned()),
                );
            }
            if !invocations.is_empty() {
                extra.insert(
                    "cass".into(),
                    serde_json::json!({ "tool_call_count": invocations.len() }),
                );
            }
            let text = join_nonempty(&[
                content,
                (!call_lines.is_empty()).then(|| call_lines.join("\n")),
            ]);
            if text.is_empty() {
                return None;
            }
            NormalizedMessage {
                idx: 0,
                role: "assistant".into(),
                author: model.map(str::to_owned),
                created_at,
                content: text,
                extra: serde_json::Value::Object(extra),
                snippets: Vec::new(),
                invocations,
            }
        }
        "tool" => {
            let text = join_nonempty(&[image_markers(object), content]);
            if text.is_empty() {
                return None;
            }
            if let Some(call_id) = object.get("tool_call_id").and_then(|id| id.as_str()) {
                extra.insert(
                    "tool_call_id".into(),
                    serde_json::Value::String(call_id.to_owned()),
                );
            }
            NormalizedMessage {
                idx: 0,
                role: "tool".into(),
                author: None,
                created_at,
                content: text,
                extra: serde_json::Value::Object(extra),
                snippets: Vec::new(),
                invocations: Vec::new(),
            }
        }
        _ => return None,
    };
    Some(message)
}

/// `tool_calls[].arguments` is a JSON object; keep it as-is unless its
/// serialized size is unreasonable, in which case a marker replaces it.
#[cfg(feature = "devin")]
fn bound_tool_arguments(arguments: serde_json::Value) -> serde_json::Value {
    let size = arguments.to_string().len();
    if size > MAX_TOOL_ARGUMENTS_BYTES {
        serde_json::Value::String(format!("[OMITTED large JSON payload bytes={size}]"))
    } else {
        arguments
    }
}

impl Connector for DevinConnector {
    fn detect(&self) -> DetectionResult {
        franken_detection_for_connector("devin").unwrap_or_else(DetectionResult::not_found)
    }

    fn supports_streaming_scan(&self) -> bool {
        cfg!(feature = "devin")
    }

    fn supports_source_boundaries(&self) -> bool {
        cfg!(feature = "devin")
    }

    #[cfg(feature = "devin")]
    fn scan_with_callback(
        &self,
        ctx: &super::scan::ScanContext,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        self.scan_with_source_boundaries(ctx, &mut SourceScanHooks::default(), on_conversation)
    }

    #[cfg(feature = "devin")]
    fn scan_with_source_boundaries(
        &self,
        ctx: &super::scan::ScanContext,
        hooks: &mut SourceScanHooks<'_>,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let excluded_paths = excluded_scan_paths_from_env()?;
        let sources = Self::discover_sources(ctx)?;
        // Local fix (cass review 2026-11-02, F5): failures reach the host.
        let mut failures = checked_scan::ScanFailures::new();
        for source in sources {
            // Discovery lists the store's -wal/-shm sidecars so the host's
            // reuse evidence covers WAL-only commits; they are reconstruction
            // inputs, not scannable sources.
            if source.role != DiscoveredSourceRole::SqliteDatabase {
                continue;
            }
            if !hooks.should_scan(&source) {
                continue;
            }
            // Local fix (cass review 2026-11-07, F9): a store that is a valid
            // but empty database never reaches the extractor — there is
            // nothing to read, and a fresh install must not report a scan
            // error on every index run.
            if super::checked_scan::skip_provably_empty_store("Devin", &source.source_path) {
                continue;
            }
            ctx.tick();
            if sqlite_sidecars_excluded(&source.source_path, &excluded_paths) {
                continue;
            }
            // A WAL-only commit (how the live CLI appends a turn) appends
            // frames to the -wal without touching the primary file. Observe
            // the complete SQLite companion lifecycle before parsing so both
            // present companions and absence-to-appearance transitions are
            // completion evidence that must invalidate a future skip.
            let sidecars_before: Vec<_> = sqlite_sidecar_paths(&source.source_path)
                .into_iter()
                .map(|(path, required)| sqlite_sidecar_source(&source, path, required))
                .collect();
            match Self::extract_store(&source.source_path, ctx.since_ts) {
                Ok(extraction) => {
                    let DevinExtraction {
                        conversations: found,
                        chain_failures,
                    } = extraction;
                    let chain_integrity_failed = !chain_failures.is_empty();
                    for error in &chain_failures {
                        failures.record(&source.source_path, error);
                    }
                    tracing::debug!(
                        "devin sqlite: found {} sessions in {}",
                        found.len(),
                        source.source_path.display()
                    );
                    let mut conversations_emitted = 0usize;
                    for mut conv in found {
                        ctx.apply_workspace_rewrite_for_path(&source.scan_root, &mut conv);
                        on_conversation(conv)?;
                        conversations_emitted += 1;
                    }
                    let sidecars_after: Vec<_> = sqlite_sidecar_paths(&source.source_path)
                        .into_iter()
                        .map(|(path, required)| sqlite_sidecar_source(&source, path, required))
                        .collect();
                    let changed = source.fs_metadata_changed()
                        || dependency_sources_changed(&sidecars_before, &sidecars_after);
                    // Fail closed: a damaged chain means this store was only
                    // partially reconstructed even when sibling sessions in it
                    // were healthy. Emit those siblings, but never certify the
                    // store as complete for incremental reuse.
                    if conversations_emitted > 0 && !changed && !chain_integrity_failed {
                        hooks.complete(&SourceCompletion {
                            source,
                            required_sidecars: sidecars_before,
                            conversations_emitted,
                        })?;
                    }
                }
                Err(error) => failures.record(&source.source_path, &error),
            }
        }
        failures.finish()
    }

    #[cfg(feature = "devin")]
    fn scan(&self, ctx: &super::scan::ScanContext) -> anyhow::Result<Vec<NormalizedConversation>> {
        let mut conversations = Vec::new();
        self.scan_with_callback(ctx, &mut |conv| {
            conversations.push(conv);
            Ok(())
        })?;
        Ok(conversations)
    }

    /// Without the `devin` feature the connector is detection-only.
    #[cfg(not(feature = "devin"))]
    fn scan(&self, _ctx: &super::scan::ScanContext) -> anyhow::Result<Vec<NormalizedConversation>> {
        let _ = excluded_scan_paths_from_env()?;
        Ok(Vec::new())
    }

    #[cfg(feature = "devin")]
    fn discover_source_files(
        &self,
        ctx: &super::scan::ScanContext,
    ) -> anyhow::Result<Vec<DiscoveredSourceFile>> {
        Self::discover_sources(ctx)
    }

    #[cfg(not(feature = "devin"))]
    fn discover_source_files(
        &self,
        _ctx: &super::scan::ScanContext,
    ) -> anyhow::Result<Vec<super::scan::DiscoveredSourceFile>> {
        let _ = excluded_scan_paths_from_env()?;
        Ok(Vec::new())
    }
}

#[cfg(all(test, feature = "devin"))]
mod tests;
