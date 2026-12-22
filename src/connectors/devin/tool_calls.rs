//! Decode native and OpenAI-style tool calls without changing store access.

use serde_json::Value;

pub(super) fn extract_tool_call_fields(call: &Value) -> (String, Option<String>, Option<Value>) {
    let name = [
        call.pointer("/function/name"),
        call.get("function_name"),
        call.get("name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|name| !name.is_empty())
    .unwrap_or("unknown")
    .to_owned();
    let call_id = ["id", "tool_call_id", "call_id", "toolCallId", "tool_id"]
        .into_iter()
        .filter_map(|key| call.get(key).and_then(Value::as_str))
        .map(str::trim)
        .find(|id| !id.is_empty())
        .map(str::to_owned);
    let arguments = [
        call.pointer("/function/arguments"),
        call.get("input"),
        call.get("arguments"),
    ]
    .into_iter()
    .flatten()
    .find(|value| {
        !value.is_null()
            && value.as_str().is_none_or(|text| {
                let trimmed = text.trim();
                !trimmed.is_empty() && trimmed != "null"
            })
    })
    .cloned()
    .map(super::bound_tool_arguments)
    .map(|value| match value {
        Value::String(ref text) => serde_json::from_str(text).unwrap_or(value),
        _ => value,
    })
    .filter(|v| !v.is_null());
    (name, call_id, arguments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_and_function_calls_keep_identity_and_decoded_arguments() {
        let value = json!({"role":"assistant","content":"","tool_calls":[
            {"tool_call_id":"nested","function":{"name":"read_file","arguments":"{\"path\":\"lib.rs\"}"}},
            {"id":"native","name":"run","arguments":{"command":"pwd"}}
        ]});
        let message =
            super::super::message_from_chat_message(&value.to_string(), None, None).unwrap();
        assert_eq!(message.invocations.len(), 2);
        assert_eq!(message.invocations[0].name, "read_file");
        assert_eq!(message.invocations[0].call_id.as_deref(), Some("nested"));
        assert_eq!(
            message.invocations[0].arguments,
            Some(json!({"path":"lib.rs"}))
        );
        assert_eq!(
            message.invocations[1].arguments,
            Some(json!({"command":"pwd"}))
        );
    }

    #[test]
    fn invalid_preferred_aliases_do_not_hide_valid_fallbacks() {
        let (name, id, arguments) = extract_tool_call_fields(&json!({
            "function":{"name":"  ","arguments":""},
            "function_name":"run","id":" ","call_id":"fallback",
            "input":null,"arguments":{"command":"pwd"}
        }));
        assert_eq!(name, "run");
        assert_eq!(id.as_deref(), Some("fallback"));
        assert_eq!(arguments, Some(json!({"command":"pwd"})));
    }

    #[test]
    fn json_null_string_arguments_fall_back_or_return_none() {
        let (_, _, fallback) = extract_tool_call_fields(&json!({
            "function":{"name":"run","arguments":" null "},
            "arguments":{"command":"pwd"}
        }));
        assert_eq!(fallback, Some(json!({"command":"pwd"})));

        let (_, _, none) = extract_tool_call_fields(&json!({
            "name":"run",
            "arguments":"null"
        }));
        assert_eq!(none, None);
    }
}
