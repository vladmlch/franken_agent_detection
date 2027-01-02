use franken_agent_token_usage::{TokenDataSource, extract_tokens_for_agent};
use serde_json::json;

#[test]
fn claude_content_without_tool_use_is_not_a_tool_call() {
    // Exercise both public counts and presence, for raw content (not compact metadata).
    let no_tool = json!({"message":{"content":[{"type":"text","text":"done"}]}});
    let no_tool_usage = extract_tokens_for_agent("claude_code", &no_tool, "", "assistant");
    assert!(!no_tool_usage.has_tool_calls, "N96-FAD-095 no tool use");
    assert_eq!(no_tool_usage.tool_call_count, 0);

    let one_tool =
        json!({"message":{"content":[{"type":"text","text":"ready"},{"type":"tool_use"}]}});
    let one_tool_usage = extract_tokens_for_agent("claude_code", &one_tool, "", "assistant");
    assert!(one_tool_usage.has_tool_calls);
    assert_eq!(one_tool_usage.tool_call_count, 1);
}

#[test]
fn gemini_full_cache_subset_keeps_only_tool_input_uncached() {
    let equal = json!({"tokens":{"input":100,"cached":100,"tool":7,"output":20}});
    let eq_usage = extract_tokens_for_agent("gemini", &equal, "", "assistant");
    assert_eq!(
        eq_usage.cache_read_tokens,
        Some(100),
        "N96-FAD-099 exact subset"
    );
    assert_eq!(eq_usage.input_tokens, Some(7));
    assert_eq!(eq_usage.output_tokens, Some(20));
    assert_eq!(eq_usage.data_source, TokenDataSource::Api);

    let impossible = json!({"tokens":{"input":100,"cached":101,"tool":7,"output":20}});
    let impossible_usage = extract_tokens_for_agent("gemini", &impossible, "", "assistant");
    assert_eq!(impossible_usage.cache_read_tokens, None);
    assert_eq!(impossible_usage.input_tokens, Some(107));
}

#[test]
fn gemini_uncached_prompt_and_tool_and_thoughts_are_additive() {
    let split = json!({"tokens":{"input":100,"cached":25,"tool":5,"output":30,"thoughts":2}});
    let usage = extract_tokens_for_agent("gemini", &split, "", "assistant");
    assert_eq!(
        usage.input_tokens,
        Some(80),
        "N96-FAD-100 tool-inclusive uncached input"
    );
    assert_eq!(usage.cache_read_tokens, Some(25));
    assert_eq!(usage.output_tokens, Some(32));
    assert_eq!(usage.thinking_tokens, Some(2));
    assert_eq!(usage.data_source, TokenDataSource::Api);
}
