//! Input sanitization helpers for user-facing tool arguments and hook metadata.

use regex::Regex;
use std::sync::LazyLock;

use crate::error::MemoryError;

const MAX_NAME_LENGTH: usize = 128;

static SAFE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_ .'\-]{0,126}[a-zA-Z0-9]$").unwrap());

// Logical keys are not filesystem names. Permit `:` as a namespace separator
// while retaining the path-traversal and bounded-length protections below.
static SAFE_LOGICAL_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_ .':\-]{0,126}[a-zA-Z0-9]$").unwrap());

/// Validate and sanitize a wing/room/entity name or task tag.
///
/// Called for: wing names, room names, entity names, and explicit task tags
/// set via the `status` tool's `set_task_tag` argument.
pub fn sanitize_name(value: &str, field_name: &str) -> Result<String, MemoryError> {
    let value = value.trim();

    if value.is_empty() {
        return Err(MemoryError::Validation(format!(
            "{field_name} must be a non-empty string"
        )));
    }

    if value.len() < 2 {
        return Err(MemoryError::Validation(format!(
            "{field_name} must be at least 2 characters long"
        )));
    }

    if value.len() > MAX_NAME_LENGTH {
        return Err(MemoryError::Validation(format!(
            "{field_name} exceeds maximum length of {MAX_NAME_LENGTH}"
        )));
    }

    if value.contains("..") || value.contains('/') || value.contains('\\') {
        return Err(MemoryError::Validation(format!(
            "{field_name} contains invalid path characters"
        )));
    }

    if value.contains('\0') {
        return Err(MemoryError::Validation(format!(
            "{field_name} contains null bytes"
        )));
    }

    if !SAFE_NAME_RE.is_match(value) {
        return Err(MemoryError::Validation(format!(
            "{field_name} contains invalid characters"
        )));
    }

    Ok(value.to_string())
}

/// Validate a stable key used to replace mutable drawer content.
///
/// Logical keys may use `:` to namespace independent current-state records,
/// unlike wing and room names which remain restricted to filesystem-safe names.
pub fn sanitize_logical_key(value: &str, field_name: &str) -> Result<String, MemoryError> {
    let value = value.trim();

    if value.is_empty() {
        return Err(MemoryError::Validation(format!(
            "{field_name} must be a non-empty string"
        )));
    }

    if value.len() < 2 {
        return Err(MemoryError::Validation(format!(
            "{field_name} must be at least 2 characters long"
        )));
    }

    if value.len() > MAX_NAME_LENGTH {
        return Err(MemoryError::Validation(format!(
            "{field_name} exceeds maximum length of {MAX_NAME_LENGTH}"
        )));
    }

    if value.contains("..") || value.contains('/') || value.contains('\\') {
        return Err(MemoryError::Validation(format!(
            "{field_name} contains invalid path characters"
        )));
    }

    if value.contains('\0') {
        return Err(MemoryError::Validation(format!(
            "{field_name} contains null bytes"
        )));
    }

    if !SAFE_LOGICAL_KEY_RE.is_match(value) {
        return Err(MemoryError::Validation(format!(
            "{field_name} contains invalid characters"
        )));
    }

    Ok(value.to_string())
}

/// Validate content length and null bytes.
pub fn sanitize_content(value: &str, max_length: usize) -> Result<&str, MemoryError> {
    let value = value.trim();

    if value.is_empty() {
        return Err(MemoryError::Validation(
            "content must be a non-empty string".into(),
        ));
    }

    if value.len() > max_length {
        return Err(MemoryError::Validation(format!(
            "content exceeds maximum length of {max_length}"
        )));
    }

    if value.contains('\0') {
        return Err(MemoryError::Validation(
            "content contains null bytes".into(),
        ));
    }

    Ok(value)
}

/// Sanitize a harness or hook name for safe inclusion in diary entries.
///
/// Keeps only `[a-zA-Z0-9_-]`, truncates to 64 characters, and returns
/// `"unknown"` if the result would be empty — preventing shell metacharacter
/// injection into durable diary content.
pub fn sanitize_harness(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();

    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

/// Unicode characters, most of them `Cf` (format), that render as nothing but change how the
/// surrounding text is displayed — zero-width joiners, bidi embedding/override
/// controls, bidi isolates, and the zero-width no-break space / BOM. Neither
/// `char::is_control` (`Cc` only) nor `char::is_whitespace` (`White_Space`
/// only) matches any of them, and they are what let untrusted text visually
/// reorder or hide the rest of a line in a terminal, a log viewer, or a
/// dashboard (Trojan-Source-style spoofing) even after control characters and
/// whitespace have been collapsed.
pub fn is_forgeable_invisible(ch: char) -> bool {
    matches!(ch,
        // Soft hyphen, grapheme joiner, Arabic letter mark, and the Mongolian
        // variation selectors and vowel separator.
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{180B}'..='\u{180F}'
        // Hangul fillers, which are letters that render as nothing.
        | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}'
        // Zero-width space/non-joiner/joiner and the bidi marks.
        | '\u{200B}'..='\u{200F}'
        // Bidi embedding/override controls (LRE, RLE, PDF, LRO, RLO).
        | '\u{202A}'..='\u{202E}'
        // Word joiner, invisible operators, and the bidi isolates.
        // Then the deprecated format controls.
        | '\u{2060}'..='\u{206F}'
        // Variation selectors, which can also carry hidden data.
        | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}'
        // Zero-width no-break space / BOM, and the interlinear annotation marks.
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}'
        // Tag characters, which can spell out hidden text.
        | '\u{E0000}'..='\u{E007F}'
    )
}

/// Collapse runs of whitespace and `Cc` control characters — plus, when
/// `strip_invisible` is set, the `Cf` characters matched by
/// [`is_forgeable_invisible`] — into a single space. Leading/trailing
/// `White_Space` is trimmed before the scan; a run of collapsed characters at
/// either end still leaves a single space, which callers that need a fully
/// trimmed result strip themselves (as content sanitizers do) or accept (as
/// error-message formatters do, before their own final trim).
///
/// Shared by every site that neutralizes hostile or malformed text before it
/// reaches a log line, error message, or model-visible excerpt — each caller
/// layers its own truncation and fence-handling on top of this collapse.
pub fn collapse_whitespace_and_control(value: &str, strip_invisible: bool) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;

    for ch in value.trim().chars() {
        if ch.is_whitespace() || ch.is_control() || (strip_invisible && is_forgeable_invisible(ch))
        {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }

    out
}

/// Sanitize a session ID to prevent path traversal. Bounded to 128 chars so an
/// attacker-controlled `sessionId` (e.g. from MCP `initialize`) cannot become an
/// unbounded primary key in `session_summary` / `token_usage` / `occupancy_samples`.
pub fn sanitize_session_id(session_id: &str) -> String {
    let sanitized: String = session_id
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .take(128)
        .collect();

    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_name_valid() {
        assert_eq!(sanitize_name("projects", "wing").unwrap(), "projects");
        assert_eq!(sanitize_name("my notes", "room").unwrap(), "my notes");
        assert_eq!(sanitize_name("v2.0", "tag").unwrap(), "v2.0");
    }

    #[test]
    fn test_sanitize_name_trims() {
        assert_eq!(sanitize_name("  hello  ", "field").unwrap(), "hello");
    }

    #[test]
    fn test_sanitize_name_rejects_empty() {
        assert!(sanitize_name("", "field").is_err());
        assert!(sanitize_name("   ", "field").is_err());
    }

    #[test]
    fn test_sanitize_name_rejects_path_traversal() {
        assert!(sanitize_name("../etc/passwd", "field").is_err());
        assert!(sanitize_name("foo/bar", "field").is_err());
        assert!(sanitize_name("foo\\bar", "field").is_err());
    }

    #[test]
    fn test_sanitize_name_rejects_null_bytes() {
        assert!(sanitize_name("hello\0world", "field").is_err());
    }

    #[test]
    fn test_sanitize_name_rejects_too_long() {
        let long = "a".repeat(200);
        assert!(sanitize_name(&long, "field").is_err());
    }

    #[test]
    fn test_sanitize_name_rejects_single_char() {
        let err = sanitize_name("a", "field").unwrap_err();
        assert!(
            err.to_string().contains("at least 2 characters"),
            "Expected length error, got: {err}"
        );
    }

    #[test]
    fn test_sanitize_name_rejects_special_chars() {
        assert!(sanitize_name("<script>", "field").is_err());
        assert!(sanitize_name("DROP TABLE;", "field").is_err());
    }

    #[test]
    fn test_sanitize_logical_key_allows_namespaced_key_only() {
        assert_eq!(
            sanitize_logical_key("collab-checkpoint:test-session", "logical_key").unwrap(),
            "collab-checkpoint:test-session"
        );
        assert!(sanitize_name("collab-checkpoint:test-session", "room").is_err());
        assert!(sanitize_logical_key("checkpoint/../escape", "logical_key").is_err());
    }

    #[test]
    fn test_sanitize_content_valid() {
        assert_eq!(
            sanitize_content("hello world", 1000).unwrap(),
            "hello world"
        );
    }

    #[test]
    fn test_sanitize_content_rejects_empty() {
        assert!(sanitize_content("", 1000).is_err());
    }

    #[test]
    fn test_sanitize_content_rejects_too_long() {
        let long = "x".repeat(1001);
        assert!(sanitize_content(&long, 1000).is_err());
    }

    #[test]
    fn test_sanitize_content_rejects_null_bytes() {
        assert!(sanitize_content("hello\0world", 1000).is_err());
    }

    #[test]
    fn test_sanitize_session_id_strips_unsafe() {
        assert_eq!(sanitize_session_id("abc-123_def"), "abc-123_def");
        assert_eq!(sanitize_session_id("../../../etc"), "etc");
        assert_eq!(sanitize_session_id(""), "unknown");
    }

    #[test]
    fn test_sanitize_session_id_caps_length() {
        let long = "a".repeat(10_000);
        assert_eq!(sanitize_session_id(&long).len(), 128);
        // A normal UUID-length id is untouched.
        let uuid = "a6dc3420-1ee6-49b8-b5c4-e8f8d15f5139";
        assert_eq!(sanitize_session_id(uuid), uuid);
    }

    #[test]
    fn sanitize_harness_passes_valid_values_unchanged() {
        assert_eq!(sanitize_harness("claude-code"), "claude-code");
        assert_eq!(sanitize_harness("codex"), "codex");
        assert_eq!(sanitize_harness("claude_code_2"), "claude_code_2");
    }

    #[test]
    fn sanitize_harness_strips_metacharacters() {
        // `-` is allowed (needed for "claude-code"); spaces, semicolons, slashes are stripped
        assert_eq!(sanitize_harness("codex; rm -rf /"), "codexrm-rf");
        assert_eq!(sanitize_harness("$(evil)"), "evil");
        assert_eq!(sanitize_harness("a&b|c`d"), "abcd");
    }

    #[test]
    fn sanitize_harness_truncates_to_64_chars() {
        let long = "a".repeat(100);
        assert_eq!(sanitize_harness(&long).len(), 64);
    }

    #[test]
    fn sanitize_harness_returns_unknown_for_empty_result() {
        assert_eq!(sanitize_harness(""), "unknown");
        assert_eq!(sanitize_harness(";;;"), "unknown");
    }

    #[test]
    fn collapse_whitespace_and_control_collapses_runs_to_single_space() {
        let out = collapse_whitespace_and_control("  line one\nline\ttwo\r\nthree  ", false);
        assert_eq!(out, "line one line two three");
        assert!(!out.contains('\n') && !out.contains('\t') && !out.contains('\r'));
    }

    #[test]
    fn collapse_whitespace_and_control_leaves_forgeable_invisible_when_not_stripping() {
        let out = collapse_whitespace_and_control("a\u{200B}b", false);
        assert!(
            out.contains('\u{200B}'),
            "expected zero-width space to survive when strip_invisible is false: {out:?}"
        );
    }

    #[test]
    fn hidden_format_characters_are_forgeable() {
        for ch in [
            '\u{00AD}',
            '\u{034F}',
            '\u{3164}',
            '\u{206A}',
            '\u{FE0F}',
            '\u{E0100}',
            '\u{061C}',
            '\u{180E}',
            '\u{200D}',
            '\u{202E}',
            '\u{FEFF}',
            '\u{E0041}',
        ] {
            assert!(is_forgeable_invisible(ch), "{ch:?}");
        }
        assert!(!is_forgeable_invisible('a') && !is_forgeable_invisible('é'));
    }

    #[test]
    fn collapse_whitespace_and_control_strips_forgeable_invisible_when_requested() {
        let out = collapse_whitespace_and_control("a\u{200B}\u{202E}b", true);
        assert!(
            !out.chars().any(is_forgeable_invisible),
            "invisible/bidi character survived strip_invisible=true: {out:?}"
        );
    }
}
