//! Bounded recovery of complete session records after a torn JSONL prefix.

use serde_json::Value;

/// Largest malformed physical line inspected for a complete suffix (8 MiB).
pub const MAX_JSONL_RECOVERY_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum total suffix bytes parsed while recovering one line (16 MiB).
pub const MAX_JSONL_RECOVERY_PARSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum candidate record starts tried while recovering one line.
pub const MAX_JSONL_RECOVERY_ATTEMPTS: usize = 64;
/// Maximum complete records recovered from one physical line.
pub const MAX_JSONL_RECOVERY_RECORDS: usize = 1024;

/// Complete trailing records and the exact malformed prefix that precedes them.
///
/// Byte offsets refer to the supplied string, including any whitespace or BOM.
/// If recovery fails, `records` is empty and `discarded_bytes` is the whole
/// line length. The caller retains the original source and can quarantine just
/// `&line[..discarded_bytes]` without discarding successfully recovered records.
#[derive(Debug, Default)]
pub struct JsonlRecovery {
    pub records: Vec<Value>,
    pub discarded_bytes: usize,
    pub limited: bool,
}

/// Recognise session envelopes, never arbitrary nested text or tool blocks.
/// Intact JSONL records bypass this recovery-only restriction.
fn is_recoverable_record(value: &Value) -> bool {
    fn content(value: &Value) -> bool {
        value
            .get("content")
            .is_some_and(|content| content.is_string() || content.is_array())
    }

    fn message(value: &Value) -> bool {
        matches!(
            value.get("role").and_then(Value::as_str),
            Some(
                "user"
                    | "assistant"
                    | "system"
                    | "developer"
                    | "tool"
                    | "toolResult"
                    | "tool_result"
                    | "function"
            )
        ) && content(value)
    }

    fn has_id(value: &Value) -> bool {
        value
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
    }

    if message(value) {
        return true;
    }
    match value.get("type").and_then(Value::as_str) {
        Some("message") => has_id(value) && value.get("message").is_some_and(message),
        Some(role @ ("user" | "assistant")) => value.get("message").is_some_and(|inner| {
            message(inner) && inner.get("role").and_then(Value::as_str) == Some(role)
        }),
        Some("session") => has_id(value),
        Some("model_change") => {
            has_id(value)
                && value
                    .get("modelId")
                    .or_else(|| value.get("model"))
                    .is_some_and(Value::is_string)
        }
        Some("thinking_level_change") => {
            has_id(value) && value.get("thinkingLevel").is_some_and(Value::is_string)
        }
        Some("session_info") => has_id(value) && value.get("name").is_some_and(Value::is_string),
        Some("label") => has_id(value) && value.get("targetId").is_some_and(Value::is_string),
        Some("custom") => has_id(value) && value.get("customType").is_some_and(Value::is_string),
        Some("custom_message") => has_id(value) && content(value),
        Some("compaction" | "branch_summary") => {
            has_id(value) && value.get("summary").is_some_and(Value::is_string)
        }
        Some("title" | "ai-title") => value.get("title").is_some_and(Value::is_string),
        Some("session_meta" | "response_item" | "event_msg" | "turn_context") => {
            let timestamp = value
                .get("timestamp")
                .is_some_and(|timestamp| timestamp.is_string() || timestamp.is_number());
            let Some(payload) = value.get("payload").filter(|payload| payload.is_object()) else {
                return false;
            };
            timestamp
                && match value.get("type").and_then(Value::as_str) {
                    Some("session_meta") => has_id(payload),
                    Some("turn_context") => true,
                    _ => payload
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| !kind.is_empty()),
                }
        }
        _ => false,
    }
}

/// Recover a complete suffix of session records after a torn JSONL prefix.
#[must_use]
pub fn recover_jsonl_suffix(line: &str) -> JsonlRecovery {
    let mut unrecovered = JsonlRecovery {
        discarded_bytes: line.len(),
        ..JsonlRecovery::default()
    };
    if line.len() > MAX_JSONL_RECOVERY_LINE_BYTES {
        unrecovered.limited = true;
        return unrecovered;
    }

    let mut remaining_parse_bytes = MAX_JSONL_RECOVERY_PARSE_BYTES;
    let mut attempts = 0;
    let mut previous_non_whitespace = None;
    for (offset, byte) in line.bytes().enumerate() {
        let previous = previous_non_whitespace;
        if !byte.is_ascii_whitespace() {
            previous_non_whitespace = Some(byte);
        }
        if byte != b'{' || matches!(previous, Some(b':' | b'[' | b',')) {
            continue;
        }

        let suffix = &line[offset..];
        if suffix[1..]
            .trim_start_matches(|ch: char| ch.is_ascii_whitespace())
            .as_bytes()
            .first()
            != Some(&b'"')
        {
            continue;
        }
        if attempts >= MAX_JSONL_RECOVERY_ATTEMPTS || suffix.len() > remaining_parse_bytes {
            unrecovered.limited = true;
            return unrecovered;
        }
        attempts += 1;
        remaining_parse_bytes -= suffix.len();

        let mut records = Vec::new();
        let mut complete = true;
        for parsed in serde_json::Deserializer::from_str(suffix).into_iter::<Value>() {
            let Ok(record) = parsed else {
                complete = false;
                break;
            };
            if !is_recoverable_record(&record) {
                complete = false;
                break;
            }
            if records.len() >= MAX_JSONL_RECOVERY_RECORDS {
                unrecovered.limited = true;
                return unrecovered;
            }
            records.push(record);
        }
        if complete && !records.is_empty() {
            return JsonlRecovery {
                records,
                discarded_bytes: offset,
                limited: false,
            };
        }
    }
    unrecovered
}

#[cfg(test)]
mod n93_a04_007_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn n93_message_requires_both_valid_role_and_content() {
        // Kills line 51 BOOL_AND_OR: role match && content(value)
        assert!(!is_recoverable_record(&json!({
            "type": "message",
            "id": "m1",
            "message": { "role": "user" }
        })));
        assert!(!is_recoverable_record(&json!({
            "type": "message",
            "id": "m2",
            "message": { "role": "unknown_role", "content": "hello" }
        })));
        assert!(is_recoverable_record(&json!({
            "type": "message",
            "id": "m3",
            "message": { "role": "user", "content": "hello" }
        })));
    }

    #[test]
    fn n93_role_typed_record_requires_matching_inner_role_and_valid_message() {
        // Kills line 67 BOOL_AND_OR: message(inner) && inner.role == Some(role)
        assert!(!is_recoverable_record(&json!({
            "type": "user",
            "message": { "role": "assistant", "content": "mismatch" }
        })));
        assert!(!is_recoverable_record(&json!({
            "type": "user",
            "message": { "role": "user" }
        })));
        assert!(is_recoverable_record(&json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": "ok" }
        })));
    }

    #[test]
    fn n93_custom_record_requires_both_id_and_string_custom_type() {
        // Kills line 82 BOOL_AND_OR: has_id(value) && value.get("customType").is_some_and(Value::is_string)
        assert!(!is_recoverable_record(&json!({
            "type": "custom",
            "id": "c1"
        })));
        assert!(!is_recoverable_record(&json!({
            "type": "custom",
            "customType": "ext"
        })));
        assert!(!is_recoverable_record(&json!({
            "type": "custom",
            "id": "c2",
            "customType": 42
        })));
        assert!(is_recoverable_record(&json!({
            "type": "custom",
            "id": "c3",
            "customType": "ext"
        })));
    }

    #[test]
    fn n93_codex_record_requires_both_timestamp_and_valid_payload() {
        // Kills line 96 BOOL_AND_OR: timestamp && match value.get("type") ...
        assert!(!is_recoverable_record(&json!({
            "type": "turn_context",
            "payload": {}
        })));
        assert!(!is_recoverable_record(&json!({
            "type": "session_meta",
            "timestamp": "2026-01-01T00:00:00Z",
            "payload": {}
        })));
        assert!(is_recoverable_record(&json!({
            "type": "turn_context",
            "timestamp": "2026-01-01T00:00:00Z",
            "payload": {}
        })));
        assert!(is_recoverable_record(&json!({
            "type": "session_meta",
            "timestamp": 1700000000,
            "payload": { "id": "sess-1" }
        })));
    }
}
