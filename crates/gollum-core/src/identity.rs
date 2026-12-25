/// Returns whether `id` is safe to use as an account directory name.
pub fn is_valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
}

/// Normalizes an e-mail address for case-insensitive lookup.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_account_ids() {
        assert!(is_valid_account_id("0e79032e-6a37-491e-878e-82c9ab9567ce"));
        assert!(is_valid_account_id("ok-id_123"));
        assert!(!is_valid_account_id(""));
        assert!(!is_valid_account_id("."));
        assert!(!is_valid_account_id(".."));
        assert!(!is_valid_account_id("../escape"));
        assert!(!is_valid_account_id("a/b"));
        assert!(!is_valid_account_id(&"a".repeat(129)));
    }

    #[test]
    fn normalizes_email_addresses() {
        assert_eq!(normalize_email("  Alice@Example.com "), "alice@example.com");
    }
}
