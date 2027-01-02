//! Compatibility facade for the shared connector utilities. Keep the existing
//! public surface distinct from the scan-core helpers used within the crate.

#[cfg(feature = "chatgpt")]
pub(crate) use franken_agent_scan_core::utils::read_capped_bytes;
pub(crate) use franken_agent_scan_core::utils::{
    MAX_SCAN_FILE_BYTES, capped_scan_reader, dedupe_path_key, env_path_nonempty,
    excluded_scan_paths_from_env, file_identity_key, is_injected_context_message,
    open_regular_no_follow, path_is_excluded, projection_content_part, read_capped,
};
pub use franken_agent_scan_core::utils::{
    extract_invocations_from_content_blocks, file_modified_since, flatten_content, parse_timestamp,
    percent_decode_utf8, unwrap_skill_invocations,
};
