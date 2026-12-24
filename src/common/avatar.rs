/// Deterministic default avatars derived from an e-mail address.
///
/// Mirrors `packages/ebichu-auth/src/avatar.ts` from the ebichu monorepo so the
/// same e-mail maps to the same background color and initial everywhere.
pub const AVATAR_PALETTE: [u32; 10] = [
    0xFCA5A5, 0xFDBA74, 0xFCD34D, 0xBEF264, 0x86EFAC, 0x6EE7B7, 0x67E8F9, 0x93C5FD, 0xC4B5FD,
    0xF0ABFC,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultAvatar {
    /// Background color from [`AVATAR_PALETTE`], as 24-bit RGB.
    pub bg_color: u32,
    /// Single uppercase character shown in the center.
    pub initial: String,
}

fn normalize(email: &str) -> String {
    email.trim().to_lowercase()
}

/// FNV-1a (32-bit) over UTF-16 code units, matching JavaScript's `charCodeAt`
/// loop and `Math.imul` semantics.
fn hash(value: &str) -> u32 {
    let mut result: u32 = 0x811c_9dc5;
    for unit in value.encode_utf16() {
        result ^= u32::from(unit);
        result = result.wrapping_mul(0x0100_0193);
    }
    result
}

/// Background color for an e-mail address, stable for the same address.
pub fn avatar_bg_color(email: &str) -> u32 {
    let normalized = normalize(email);
    let index = (hash(&normalized) as usize) % AVATAR_PALETTE.len();
    AVATAR_PALETTE[index]
}

/// First letter or digit of the address, uppercased, skipping punctuation such
/// as a leading `.` or `+`. Falls back to `?`.
pub fn avatar_initial(email: &str) -> String {
    for character in email.trim().chars() {
        if character.is_alphanumeric() {
            return character.to_uppercase().collect();
        }
    }
    "?".to_string()
}

/// Convenience helper for rendering: color and initial in one call.
pub fn avatar_for(email: &str) -> DefaultAvatar {
    DefaultAvatar {
        bg_color: avatar_bg_color(email),
        initial: avatar_initial(email),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_reference_vectors() {
        assert_eq!(avatar_for("alice@example.com").bg_color, 0xC4B5FD);
        assert_eq!(avatar_for("bob@example.com").bg_color, 0x6EE7B7);
        assert_eq!(avatar_for("  ALICE@example.com  ").bg_color, 0xC4B5FD);
    }

    #[test]
    fn skips_punctuation_and_uppercases() {
        assert_eq!(avatar_initial(".alice+tag@example.com"), "A");
        assert_eq!(avatar_initial("+tag@example.com"), "T");
        assert_eq!(avatar_initial("用户@example.com"), "用");
        assert_eq!(avatar_initial("  "), "?");
        assert_eq!(avatar_initial("+++"), "?");
    }

    #[test]
    fn produces_palette_color() {
        for email in ["alice@example.com", "bob@example.com", "用户@example.com"] {
            assert!(AVATAR_PALETTE.contains(&avatar_bg_color(email)));
        }
    }
}
