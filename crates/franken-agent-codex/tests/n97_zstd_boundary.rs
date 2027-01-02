#![cfg(feature = "codex-zstd")]
use franken_agent_codex::compressed_rollout_declared_len;
use std::io::{Cursor, Seek};
#[test]
fn n97_fad_018_empty_valid_trailing_skippable_frame_preserves_declared_length() {
    let payload = br#"{"type":"session_meta"}"#;
    let mut compressed = zstd::bulk::compress(payload, 1).unwrap();
    let before = compressed_rollout_declared_len(&mut Cursor::new(compressed.clone())).unwrap();
    assert_eq!(before, Some(payload.len() as u64));
    // RFC 8878 skippable frame: valid magic, four-byte length 0, no payload.
    compressed.extend_from_slice(&0x184D_2A50_u32.to_le_bytes());
    compressed.extend_from_slice(&0_u32.to_le_bytes());
    let mut src = Cursor::new(compressed);
    let after = compressed_rollout_declared_len(&mut src);
    assert_eq!(
        after.ok(),
        Some(before),
        "N97-FAD-018 valid final empty skippable frame"
    );
    assert_eq!(src.stream_position().unwrap(), 0);
}
