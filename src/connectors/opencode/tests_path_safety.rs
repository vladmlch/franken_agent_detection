//! Regression tests for refusal of path-like OpenCode flat-store identities.

#![allow(
    clippy::doc_markdown,
    clippy::missing_const_for_fn,
    clippy::uninlined_format_args,
    clippy::unreadable_literal
)]

use std::fs;

use serde_json::json;
use tempfile::TempDir;

use super::OpenCodeConnector;
use super::parts::{load_messages_with_exclusions, session_has_updates};
use super::tests_support::{create_opencode_storage, remote_scan_context};
use crate::connectors::Connector;

fn scan_error(storage: &std::path::Path) -> String {
    let connector = OpenCodeConnector::new();
    let ctx = remote_scan_context(storage, storage);
    let error = connector.scan(&ctx).unwrap_err();
    format!("{error:#}")
}

fn write_valid_session(storage: &std::path::Path) {
    let session_dir = storage.join("session/proj");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("sess-safe.json"),
        json!({
            "id": "sess-safe",
            "projectID": "proj",
            "time": {"created": 1733000000, "updated": 1733000001}
        })
        .to_string(),
    )
    .unwrap();
}

fn write_valid_message(storage: &std::path::Path) {
    let message_dir = storage.join("message/sess-safe");
    fs::create_dir_all(&message_dir).unwrap();
    fs::write(
        message_dir.join("msg-safe.json"),
        json!({
            "id": "msg-safe",
            "role": "user",
            "sessionID": "sess-safe",
            "time": {"created": 1733000000}
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn traversal_session_id_cannot_escape_the_message_root() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    let session_dir = storage.join("session/proj");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("sess-carrier.json"),
        json!({"id": "../evil", "projectID": "proj"}).to_string(),
    )
    .unwrap();

    // Before validation, `message/../evil` resolves here and this transcript
    // is incorporated into the scan even though it is outside message/.
    let escaped_messages = storage.join("evil");
    fs::create_dir_all(&escaped_messages).unwrap();
    fs::write(
        escaped_messages.join("msg-outside.json"),
        json!({
            "id": "msg-outside",
            "role": "user",
            "sessionID": "../evil",
            "time": {"created": 1733000000}
        })
        .to_string(),
    )
    .unwrap();
    let escaped_parts = storage.join("part/msg-outside");
    fs::create_dir_all(&escaped_parts).unwrap();
    fs::write(
        escaped_parts.join("part-outside.json"),
        json!({"id": "part-outside", "messageID": "msg-outside", "type": "text", "text": "escaped"})
            .to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode session id"), "{error}");
    assert!(error.contains("path separators"), "{error}");
}

#[test]
fn traversal_message_id_cannot_escape_the_part_root() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    write_valid_session(&storage);
    let message_dir = storage.join("message/sess-safe");
    fs::create_dir_all(&message_dir).unwrap();
    fs::write(
        message_dir.join("msg-carrier.json"),
        json!({
            "id": "../evil",
            "role": "user",
            "sessionID": "sess-safe",
            "time": {"created": 1733000000}
        })
        .to_string(),
    )
    .unwrap();

    // Before validation, `part/../evil` resolves outside the part namespace.
    let escaped_parts = storage.join("evil");
    fs::create_dir_all(&escaped_parts).unwrap();
    fs::write(
        escaped_parts.join("part-outside.json"),
        json!({"id": "part-outside", "messageID": "../evil", "type": "text", "text": "escaped"})
            .to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode message id"), "{error}");
    assert!(error.contains("path separators"), "{error}");
}

#[test]
fn traversal_part_payload_id_is_rejected_before_the_part_is_admitted() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    write_valid_session(&storage);
    write_valid_message(&storage);
    let part_dir = storage.join("part/msg-safe");
    fs::create_dir_all(&part_dir).unwrap();
    fs::write(
        part_dir.join("part-carrier.json"),
        json!({
            "id": "..\\evil",
            "messageID": "msg-safe",
            "type": "text",
            "text": "escaped"
        })
        .to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode part id"), "{error}");
    assert!(error.contains("path separators"), "{error}");
}

#[test]
fn json_identity_must_match_the_flat_storage_filename() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    let session_dir = storage.join("session/proj");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("sess-file.json"),
        json!({"id": "sess-json", "projectID": "proj"}).to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode session id mismatch"), "{error}");
}

#[cfg(unix)]
#[test]
fn windows_separator_in_a_filename_identity_is_rejected() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    let session_dir = storage.join("session/proj");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("..\\evil.json"),
        json!({"id": "..\\evil", "projectID": "proj"}).to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode session id"), "{error}");
    assert!(error.contains("path separators"), "{error}");
}

#[cfg(unix)]
#[test]
fn windows_separator_in_a_message_filename_identity_is_rejected() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    write_valid_session(&storage);
    let message_dir = storage.join("message/sess-safe");
    fs::create_dir_all(&message_dir).unwrap();
    fs::write(
        message_dir.join("..\\evil.json"),
        json!({
            "id": "..\\evil",
            "role": "user",
            "sessionID": "sess-safe",
            "time": {"created": 1733000000}
        })
        .to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode message id"), "{error}");
    assert!(error.contains("path separators"), "{error}");
}

#[cfg(unix)]
#[test]
fn windows_separator_in_a_part_filename_identity_is_rejected() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    write_valid_session(&storage);
    write_valid_message(&storage);
    let part_dir = storage.join("part/msg-safe");
    fs::create_dir_all(&part_dir).unwrap();
    fs::write(
        part_dir.join("..\\evil.json"),
        json!({
            "id": "..\\evil",
            "messageID": "msg-safe",
            "type": "text",
            "text": "escaped"
        })
        .to_string(),
    )
    .unwrap();

    let error = scan_error(&storage);
    assert!(error.contains("unsafe OpenCode part id"), "{error}");
    assert!(error.contains("path separators"), "{error}");
}

#[cfg(unix)]
#[test]
fn discovery_rejects_a_windows_separator_filename_identity() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    let session_dir = storage.join("session/proj");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("..\\evil.json"),
        json!({"id": "..\\evil", "projectID": "proj"}).to_string(),
    )
    .unwrap();

    let connector = OpenCodeConnector::new();
    let ctx = remote_scan_context(&storage, &storage);
    let error = connector.discover_source_files(&ctx).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("unsafe OpenCode session id"), "{error}");
}

#[cfg(unix)]
#[test]
fn invalid_message_stem_is_recorded_once_across_freshness_and_load() {
    let dir = TempDir::new().unwrap();
    let storage = create_opencode_storage(&dir);
    write_valid_session(&storage);
    let session_file = storage.join("session/proj/sess-safe.json");
    let message_dir = storage.join("message/sess-safe");
    fs::create_dir_all(&message_dir).unwrap();
    fs::write(
        message_dir.join("..\\evil.json"),
        json!({
            "id": "..\\evil",
            "role": "user",
            "sessionID": "sess-safe",
            "time": {"created": 1733000000}
        })
        .to_string(),
    )
    .unwrap();

    let mut failures =
        crate::connectors::checked_scan::ScanFailures::sources("OpenCode test");
    assert!(session_has_updates(
        &session_file,
        &storage.join("message"),
        &storage.join("part"),
        Some(i64::MAX),
        &mut failures
    ));
    let messages = load_messages_with_exclusions(
        &message_dir,
        &storage.join("part"),
        &[],
        &mut failures,
    )
    .unwrap();
    assert!(messages.is_empty());

    let rendered = format!("{:#}", failures.finish().unwrap_err());
    assert!(
        rendered.contains("scan incomplete: 1 source(s) failed"),
        "invalid stem must be recorded exactly once: {rendered}"
    );
}
