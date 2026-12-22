//! Portable validation for OpenCode flat-storage identifier path components.

use std::path::Path;

fn invalid(kind: &str, id: &str, reason: &str) -> String {
    format!("unsafe OpenCode {kind} id {id:?}: {reason}")
}

fn is_windows_device_name(id: &str) -> bool {
    let base = id
        .split('.')
        .next()
        .unwrap_or(id)
        .trim_end_matches([' ', '.']);
    if matches!(
        base.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let chars: Vec<char> = base.chars().collect();
    if chars.len() != 4 {
        return false;
    }
    let prefix: String = chars[..3].iter().collect();
    (prefix.eq_ignore_ascii_case("com") || prefix.eq_ignore_ascii_case("lpt"))
        && (chars[3].is_ascii_digit() || matches!(chars[3], '¹' | '²' | '³'))
}

pub(super) fn validate_storage_id_component(id: &str, kind: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err(invalid(
            kind,
            id,
            "empty identifiers are not valid file components",
        ));
    }
    if id.trim().is_empty() {
        return Err(invalid(
            kind,
            id,
            "whitespace-only identifiers are not valid",
        ));
    }
    if id == "." || id == ".." {
        return Err(invalid(
            kind,
            id,
            "dot segments may escape the storage root",
        ));
    }
    if id.contains('\0') {
        return Err(invalid(
            kind,
            id,
            "NUL is not valid in a filesystem component",
        ));
    }
    if id.contains(['/', '\\']) {
        return Err(invalid(
            kind,
            id,
            "path separators are not valid in an identifier",
        ));
    }
    if id.contains(':') {
        return Err(invalid(
            kind,
            id,
            "a colon can denote a Windows drive prefix or stream separator",
        ));
    }
    if id.chars().any(char::is_control) {
        return Err(invalid(kind, id, "control characters are not portable"));
    }
    if is_windows_device_name(id) {
        return Err(invalid(
            kind,
            id,
            "Windows device names are not portable filesystem components",
        ));
    }
    if id.ends_with(['.', ' ']) {
        return Err(invalid(
            kind,
            id,
            "trailing dots and spaces are normalized away on Windows",
        ));
    }
    Ok(())
}

pub(super) fn storage_id_from_file_stem(path: &Path, kind: &str) -> Result<String, String> {
    let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return Err(format!(
            "unsafe OpenCode {kind} id in {}: missing or non-UTF-8 file stem",
            path.display()
        ));
    };
    validate_storage_id_component(id, kind)?;
    Ok(id.to_string())
}

pub(super) fn validate_json_id_against_file(
    json_id: &str,
    path: &Path,
    kind: &str,
) -> Result<(), String> {
    validate_storage_id_component(json_id, kind)?;
    let file_id = storage_id_from_file_stem(path, kind)?;
    if json_id != file_id {
        return Err(format!(
            "unsafe OpenCode {kind} id mismatch in {}: JSON id {json_id:?} != filename id {file_id:?}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_id_component_matrix_rejects_traversal_and_accepts_plain_ids() {
        for id in [
            "",
            " ",
            ".",
            "..",
            "../escape",
            "..\\escape",
            "/absolute",
            "\\absolute",
            "nested/id",
            "nested\\id",
            "C:drive-relative",
            "bad\0id",
            "bad\nid",
            "trailing.",
            "trailing ",
            "...",
            "NUL",
            "nul.txt",
            "COM1",
            "lpt9",
            "CON .x",
            "NUL .x",
            "COM1 .x",
            "CONIN$",
            "CONOUT$",
            "COM¹",
            "LPT²",
        ] {
            assert!(
                validate_storage_id_component(id, "session").is_err(),
                "{id:?} must be rejected"
            );
        }
        for id in ["ses_01HQ", "msg-001", "prt.alpha", "unicode-✓", ".json"] {
            assert!(
                validate_storage_id_component(id, "message").is_ok(),
                "{id:?} must be accepted"
            );
        }
    }

    #[test]
    fn json_identity_must_match_the_storage_filename() {
        let path = Path::new("session/proj/ses-1.json");
        assert!(validate_json_id_against_file("ses-1", path, "session").is_ok());
        let error = validate_json_id_against_file("ses-other", path, "session").unwrap_err();
        assert!(error.contains("mismatch"));
    }
}
