//! Shared validation for free-text fields (backlog P-123, W3B-8).
//!
//! Postgres `text` columns cannot hold U+0000 (NUL): checking at the validation border returns
//! `422 validation_failed` on both memory and Postgres instead of `500` on Postgres.

use crate::error::{ApiError, Error, ErrorCode, Result};

/// Checks a free-text field `name` at JSON pointer `pointer`: at most `max_chars` Unicode
/// scalar values and no NUL (`\0`) character.
pub fn check_free_text(value: &str, name: &str, pointer: &str, max_chars: usize) -> Result<()> {
    let refuse = |message: String| {
        Err(Error::Api(
            ApiError::new(ErrorCode::ValidationFailed, message)
                .with_hint(pointer)
                .with_details(serde_json::json!({ "pointer": pointer })),
        ))
    };
    if value.chars().count() > max_chars {
        return refuse(format!("{name} has at most {max_chars} characters"));
    }
    if value.contains('\0') {
        return refuse(format!("{name} must not contain a NUL character"));
    }
    Ok(())
}

/// [`check_free_text`] for an optional field.
pub fn check_optional_free_text(
    value: Option<&str>,
    name: &str,
    pointer: &str,
    max_chars: usize,
) -> Result<()> {
    match value {
        Some(v) => check_free_text(v, name, pointer, max_chars),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_plain_and_unicode_text_up_to_the_limit() {
        assert!(check_optional_free_text(None, "comment", "/comment", 500).is_ok());
        assert!(check_free_text("", "comment", "/comment", 500).is_ok());
        assert!(check_free_text(&"ä".repeat(500), "comment", "/comment", 500).is_ok());
    }

    #[test]
    fn refuses_over_limit_and_nul_with_422_and_pointer() {
        let err = check_free_text(&"a".repeat(501), "comment", "/comment", 500).unwrap_err();
        let api = err.to_api();
        assert_eq!(api.code, ErrorCode::ValidationFailed);
        assert_eq!(api.hint.as_deref(), Some("/comment"));
        assert_eq!(api.details.unwrap()["pointer"], "/comment");
        assert_eq!(api.message, "comment has at most 500 characters");

        let err = check_free_text("ok\0bad", "comment", "/comment", 500).unwrap_err();
        let api = err.to_api();
        assert_eq!(api.code, ErrorCode::ValidationFailed);
        assert_eq!(api.hint.as_deref(), Some("/comment"));
        assert_eq!(api.details.unwrap()["pointer"], "/comment");
        assert_eq!(api.message, "comment must not contain a NUL character");
    }
}
