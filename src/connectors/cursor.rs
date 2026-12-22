//! Connector for Cursor IDE chat history.
//!
//! Cursor stores chat history in SQLite databases (state.vscdb) within:
//! - macOS: ~/Library/Application Support/Cursor/User/globalStorage/
//! - macOS workspaces: ~/Library/Application Support/Cursor/User/workspaceStorage/{id}/
//! - Linux: ~/.config/Cursor/User/globalStorage/
//! - Windows: %APPDATA%/Cursor/User/globalStorage/
//!
//! Chat data is stored in the `cursorDiskKV` table with keys like:
//! - `composerData:{uuid}` - Composer/chat session data (JSON)
//!
//! And in the `ItemTable` with keys like:
//! - `workbench.panel.aichat.view.aichat.chatdata` - Legacy chat data

#![allow(
    clippy::cast_possible_wrap,
    clippy::doc_markdown,
    clippy::map_unwrap_or,
    clippy::match_same_arms,
    clippy::missing_const_for_fn,
    clippy::must_use_candidate,
    clippy::option_if_let_else,
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::unreadable_literal
)]

mod agent_transcripts;
mod composer_parser;
mod fragment_merge;
mod roots;
mod storage_roots;
mod subagent_evidence;

#[cfg(test)]
mod tests_agent_transcripts;
#[cfg(test)]
mod tests_composer_parsing;
#[cfg(test)]
mod tests_fragment_merge;
#[cfg(test)]
mod tests_scan_and_edge_cases;
#[cfg(test)]
mod tests_subagent_concurrency;
#[cfg(test)]
mod tests_subagent_verdicts_basic;
#[cfg(test)]
mod tests_subagent_verdicts_matrix;
#[cfg(test)]
mod tests_support;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;

// `ScanRoot` is also imported by `storage_roots` via `use super::ScanRoot;`.
use super::scan::{DiscoveredSourceFile, ScanContext, ScanRoot};
use super::sqlite_dependencies::{sqlite_sidecars_excluded, sqlite_sidecars_modified_since};
use super::utils::{excluded_scan_paths_from_env, path_is_excluded};
use super::{Connector, file_modified_since, franken_detection_for_connector};
use crate::types::{DetectionResult, NormalizedConversation};
use subagent_evidence::ComposerSubagentEvidence;

/// Session IDs are scoped by transport origin plus the configured Cursor
/// store root. The root is deliberately not the individual state.vscdb:
/// globalStorage, workspaceStorage and agent transcripts below one Cursor
/// profile must still meet for the intentional F11/§6.4 merge, while two
/// independent profiles or two remote hosts cannot shadow one another when
/// they happen to reuse a composer UUID.
type CursorSessionKey = (String, String);

/// Normalize the spellings of one Cursor profile's stores to the profile
/// root. Explicit callers may scan `User`, `globalStorage`, one workspace
/// hash, or a `state.vscdb` file directly; those are not independent session
/// namespaces when they resolve to the same profile layout.
fn cursor_profile_namespace_path(path: &Path) -> PathBuf {
    let store_dir = if path.file_name().is_some_and(|name| name == "state.vscdb") {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    if store_dir
        .file_name()
        .is_some_and(|name| name == "globalStorage" || name == "workspaceStorage")
    {
        return store_dir.parent().unwrap_or(store_dir).to_path_buf();
    }
    if store_dir
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "workspaceStorage")
    {
        return store_dir
            .parent()
            .and_then(Path::parent)
            .unwrap_or(store_dir)
            .to_path_buf();
    }
    store_dir.to_path_buf()
}

/// Normalize a remote mirror's retained source identity to its Cursor
/// profile when that identity names the profile or one of its stores. The
/// source is transport metadata, not a local path: compare path segments
/// textually (accepting either separator spellings hosts use) rather than
/// through `Path`, which would apply this machine's platform rules.
fn cursor_mirrored_profile_namespace(source: &str) -> String {
    let parts: Vec<_> = source
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if let Some(user_start) = parts
        .windows(2)
        .rposition(|part| part == ["Cursor", "User"])
    {
        let store_suffix = &parts[user_start + 2..];
        let profile_store = matches!(
            store_suffix,
            [] | ["globalStorage" | "workspaceStorage"] | ["workspaceStorage", _]
        );
        if profile_store {
            return parts[..=user_start + 1].join("/");
        }
    }
    source.trim_end_matches(['/', '\\']).replace('\\', "/")
}

fn cursor_store_scope(root: &ScanRoot) -> String {
    let root_identity = root
        .mirrored_source_path
        .as_deref()
        .map(cursor_mirrored_profile_namespace)
        .unwrap_or_else(|| {
            cursor_profile_namespace_path(&root.path)
                .display()
                .to_string()
        });
    format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}",
        root.origin.source_id,
        root.origin.kind.as_str(),
        root.origin.host.as_deref().unwrap_or(""),
        root_identity
    )
}

fn cursor_origin_scope(root: &ScanRoot) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        root.origin.source_id,
        root.origin.kind.as_str(),
        root.origin.host.as_deref().unwrap_or("")
    )
}

/// Resolve the configured scan-root scope for a derived database root.
/// Cursor expansion can point a root at `globalStorage/state.vscdb` or one
/// workspace database; those are stores of the configured root, not new
/// independent profiles. The longest containing configured root is the
/// namespace. Default detection has one Cursor profile per invocation, so
/// its derived global/workspace stores share one origin-scoped namespace.
fn cursor_scan_store_scope(root: &ScanRoot, ctx: &ScanContext) -> String {
    let mut best: Option<&ScanRoot> = None;
    for configured in &ctx.scan_roots {
        if root.path.starts_with(&configured.path)
            && best.is_none_or(|current| {
                configured.path.components().count() > current.path.components().count()
            })
        {
            best = Some(configured);
        }
    }
    if let Some(configured) = best {
        return cursor_store_scope(configured);
    }
    if ctx.use_default_detection() {
        return format!("{}\u{1f}default-cursor-profile", cursor_origin_scope(root));
    }
    cursor_store_scope(root)
}

/// Composer rows and Agent transcripts live in different directory trees on
/// a real Cursor installation (`.../Cursor/User` versus
/// `~/.cursor/projects`), and callers may explicitly scan those halves as
/// separate roots. Their intentional F11/§6.4 pairing is therefore scoped by
/// transport origin rather than by whichever spelling discovered each half.
/// Store-local dedupe above remains narrower, so explicit profiles on one
/// origin still emit their own composer rows rather than shadowing them.
fn cursor_origin_session_key(root: &ScanRoot, sid: &str) -> CursorSessionKey {
    (cursor_origin_scope(root), sid.to_string())
}

pub struct CursorConnector;

impl Default for CursorConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorConnector {
    pub fn new() -> Self {
        Self
    }
    #[allow(clippy::unused_self)]
    fn scan_cursor_with_callback(
        &self,
        ctx: &ScanContext,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> Result<()>,
    ) -> Result<()> {
        let excluded_paths = excluded_scan_paths_from_env()?;
        Self::scan_cursor_with_exclusions(ctx, &excluded_paths, on_conversation)
    }

    pub(super) fn scan_cursor_with_exclusions(
        ctx: &ScanContext,
        excluded_paths: &[PathBuf],
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> Result<()>,
    ) -> Result<()> {
        let tick = || ctx.tick();
        // The same composer id can be mirrored across DBs in one profile
        // (globalStorage vs workspaceStorage, explicit overlapping roots,
        // backups). extract_from_db only dedupes within one store, so span a
        // session-id set across the stores of each scoped profile namespace —
        // first occurrence wins (candidate order is explicit/data_dir before
        // defaults), while independent origins/profiles cannot shadow one
        // another. Conversations with no external_id pass through: dropping
        // them would trade a duplicate bug for a loss bug.
        let mut seen_db_session_ids: HashSet<CursorSessionKey> = HashSet::new();

        // Transcript inventory and its fresh subset. The merge (§6.4) always
        // reads both halves of a session: the inventory feeds the merges
        // regardless of mtime, the fresh subset decides what is emitted.
        let mut failures = super::checked_scan::ScanFailures::new("Cursor");
        let inventory = Self::agent_transcript_inventory(ctx, excluded_paths, &mut failures);
        let fresh_transcripts: Vec<(ScanRoot, PathBuf)> = inventory
            .iter()
            .filter(|(_, transcript)| {
                Self::agent_transcript_is_fresh(transcript, ctx.since_ts, excluded_paths)
            })
            .cloned()
            .collect();
        let mut files_by_sid: HashMap<CursorSessionKey, Vec<(ScanRoot, PathBuf)>> = HashMap::new();
        for (root, transcript) in &inventory {
            if let Some(sid) = Self::transcript_sid(transcript) {
                files_by_sid
                    .entry(cursor_origin_session_key(root, &sid))
                    .or_default()
                    .push((root.clone(), transcript.clone()));
            }
        }
        let mut merged_sids: HashSet<CursorSessionKey> = HashSet::new();

        // Composer (`state.vscdb` -> `composerData:*`).
        //
        // Every db file is collected in the fixed order a full scan reads
        // them — the targeted lookup below must probe exactly this order —
        // of which only the fresh ones are extracted now (§6.4).
        //
        // Local fix (cass review 2026-11-07, F9): a store that cannot be
        // read fails the scan instead of hiding behind a warn (F5
        // semantics) — a BusyRecovery-class store is read through the
        // snapshot fallback in `open_read_only_with_snapshot_fallback`,
        // provably-empty stores are skipped, and every other open failure
        // reaches the host.
        let mut all_db_paths: Vec<(ScanRoot, PathBuf)> = Vec::new();
        let roots = Self::source_roots(ctx, &mut failures);

        for root in &roots {
            if !root.path.exists() {
                continue;
            }
            if path_is_excluded(&root.path, excluded_paths) {
                continue;
            }

            for db_path in Self::find_db_files_checked(&root.path, &mut failures) {
                if path_is_excluded(&db_path, excluded_paths)
                    || sqlite_sidecars_excluded(&db_path, excluded_paths)
                {
                    continue;
                }
                all_db_paths.push((root.clone(), db_path));
            }
        }

        // Cross-DB evidence is only needed to resolve positive parent/flag
        // evidence across multiple stores (round-6: false no longer uses it).
        let needs_cross_db_evidence = all_db_paths.len() > 1;
        let mut cross_db_evidence: Option<ComposerSubagentEvidence> = None;

        for (root, db_path) in &all_db_paths {
            // SQLite commits may live entirely in -wal or -journal, leaving
            // the primary database file's mtime unchanged. Freshness is the
            // union of every unexcluded companion and the container itself.
            if !file_modified_since(db_path, ctx.since_ts)
                && !sqlite_sidecars_modified_since(db_path, ctx.since_ts, excluded_paths)
            {
                continue;
            }
            if super::checked_scan::skip_provably_empty_store("Cursor", db_path) {
                continue;
            }
            ctx.tick();
            if needs_cross_db_evidence && cross_db_evidence.is_none() {
                cross_db_evidence = Some(Self::collect_cross_db_evidence(&all_db_paths, &tick));
            }

            match Self::extract_from_db_with_evidence(
                db_path,
                ctx.since_ts,
                &tick,
                cross_db_evidence.as_mut(),
            ) {
                Ok(convs) => {
                    let mut kept = 0;
                    for mut conv in convs {
                        match conv.external_id.as_ref() {
                            Some(id)
                                if !seen_db_session_ids
                                    .insert((cursor_scan_store_scope(root, ctx), id.clone())) =>
                            {
                                continue;
                            }
                            _ => {}
                        }
                        root.apply_workspace_rewrite(&mut conv);
                        kept += 1;
                        // Pass 1 — every fresh-store Composer conversation:
                        // a sid with any transcript merges (the db side is
                        // fresh, so the transcript is parsed regardless of
                        // its own mtime); composer-only sids keep today's
                        // shape.
                        let sid = conv.external_id.clone();
                        let session_key =
                            sid.as_ref().map(|sid| cursor_origin_session_key(root, sid));
                        let files = session_key
                            .as_ref()
                            .and_then(|key| files_by_sid.get(key).cloned());
                        if let (Some(session_key), Some(files)) = (session_key, files) {
                            merged_sids.insert(session_key);
                            on_conversation(Self::merge_composer_transcripts(
                                conv,
                                &files,
                                excluded_paths,
                                &tick,
                            ))?;
                        } else {
                            on_conversation(conv)?;
                        }
                    }
                    tracing::debug!(
                        path = %db_path.display(),
                        count = kept,
                        "cursor extracted conversations"
                    );
                }
                Err(e) => {
                    failures.record(db_path, e);
                }
            }
        }

        // Pass 2 — fresh transcripts pass 1 did not already merge. A
        // targeted composerData:<sid> lookup over the db files resolves the
        // stale Composer half (§6.4); sids with no resolvable half keep
        // today's per-file transcript-only output, byte for byte.
        let mut need_lookup: Vec<CursorSessionKey> = Vec::new();
        let mut need_lookup_seen: HashSet<CursorSessionKey> = HashSet::new();
        for (root, transcript) in &fresh_transcripts {
            if let Some(sid) = Self::transcript_sid(transcript) {
                let session_key = cursor_origin_session_key(root, &sid);
                if !merged_sids.contains(&session_key)
                    && need_lookup_seen.insert(session_key.clone())
                {
                    need_lookup.push(session_key);
                }
            }
        }
        if !need_lookup.is_empty() && needs_cross_db_evidence && cross_db_evidence.is_none() {
            cross_db_evidence = Some(Self::collect_cross_db_evidence(&all_db_paths, &tick));
        }

        // Targeted composer lookup remains confined to the transcript's own
        // transport origin. A bare sid lookup across hosts could otherwise
        // stitch a transcript to an unrelated composer's rows when two
        // Cursor installations reuse the same UUID.
        let mut looked_up: HashMap<CursorSessionKey, Option<NormalizedConversation>> =
            HashMap::new();
        let mut lookup_failures = Vec::new();
        let mut scopes: Vec<String> = Vec::new();
        for (scope, _sid) in &need_lookup {
            if !scopes.contains(scope) {
                scopes.push(scope.clone());
            }
        }
        for scope in scopes {
            let scoped_sids: Vec<String> = need_lookup
                .iter()
                .filter(|(candidate_scope, _)| candidate_scope == &scope)
                .map(|(_, sid)| sid.clone())
                .collect();
            let scoped_db_paths: Vec<(ScanRoot, PathBuf)> = all_db_paths
                .iter()
                .filter(|(root, _)| cursor_origin_scope(root) == scope)
                .cloned()
                .collect();
            let (found, failures_for_scope) = Self::lookup_composer_conversations_with_evidence(
                &scoped_db_paths,
                &scoped_sids,
                &tick,
                cross_db_evidence.as_mut(),
            );
            lookup_failures.extend(failures_for_scope);
            for (sid, composer) in found {
                looked_up.insert((scope.clone(), sid), composer);
            }
        }

        for (root, transcript) in fresh_transcripts {
            ctx.tick();
            let sid = Self::transcript_sid(&transcript);
            let session_key = sid
                .as_ref()
                .map(|sid| cursor_origin_session_key(&root, sid));
            if let Some(session_key) = &session_key
                && merged_sids.contains(session_key)
            {
                continue;
            }
            if let Some(session_key) = &session_key
                && let Some(Some(composer)) = looked_up.get(session_key)
            {
                merged_sids.insert(session_key.clone());
                let files = files_by_sid.get(session_key).cloned().unwrap_or_default();
                on_conversation(Self::merge_composer_transcripts(
                    composer.clone(),
                    &files,
                    excluded_paths,
                    &tick,
                ))?;
                continue;
            }
            // Transcript-only: today's per-file shape, byte for byte.
            if let Some(conv) = Self::parse_agent_transcript(&transcript, &root, excluded_paths) {
                on_conversation(conv)?;
            }
        }
        // F5/F9 semantics for the targeted lookup too: a store it could not
        // read fails the scan instead of quietly degrading merged sessions
        // to transcript-only rows. Extraction failures ride the same
        // accumulator so one error names every unreadable store.
        for failure in lookup_failures {
            failures.push(failure);
        }
        failures.finish()
    }
}

impl Connector for CursorConnector {
    fn detect(&self) -> DetectionResult {
        franken_detection_for_connector("cursor").unwrap_or_else(DetectionResult::not_found)
    }

    fn supports_streaming_scan(&self) -> bool {
        true
    }

    fn scan_with_callback(
        &self,
        ctx: &ScanContext,
        on_conversation: &mut dyn FnMut(NormalizedConversation) -> Result<()>,
    ) -> Result<()> {
        self.scan_cursor_with_callback(ctx, on_conversation)
    }

    fn scan(&self, ctx: &ScanContext) -> Result<Vec<NormalizedConversation>> {
        let mut all_convs = Vec::new();
        self.scan_with_callback(ctx, &mut |conv| {
            all_convs.push(conv);
            Ok(())
        })?;
        Ok(all_convs)
    }

    fn discover_source_files(&self, ctx: &ScanContext) -> Result<Vec<DiscoveredSourceFile>> {
        Self::discover_sources(ctx)
    }
}
