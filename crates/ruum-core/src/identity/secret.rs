//! Secrets: random tokens with a visible prefix, their SHA-256 hashes, and PKCE.
//!
//! Every secret that Ruum hands out (session cookies, agent keys, app passwords, invitation
//! tokens, OAuth codes and refresh tokens) has 256 random bits, so a fast hash (SHA-256) is enough
//! to store it. Only the hash is stored.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// The visible prefix of every secret that Ruum hands out: the one list of them (card GW-2). A
/// new kind of secret joins it here ([`random_secret`] checks that in debug builds, so its first
/// test fails without it). Used by:
///
/// - the idempotency store, which never keeps an answer with such a secret
///   ([`crate::identity::idempotency`]);
/// - the app gateway, which never forwards an `Authorization` with one to an app
///   (`ruum_gateway::check`).
///
/// Session cookies and OAuth codes have no prefix, so no list can name them.
pub const PLATFORM_SECRET_PREFIXES: &[&str] = &[
    crate::agents::API_KEY_PREFIX,
    crate::apps::apis::PARTNER_KEY_PREFIX,
    crate::identity::APP_PASSWORD_PREFIX,
    crate::agents::oauth::REFRESH_PREFIX,
    crate::agents::oauth::CLIENT_PREFIX,
    crate::tenants::INVITATION_PREFIX,
    crate::sharing::rules::LINK_TOKEN_PREFIX,
    crate::issues::reports::RECEIPT_TOKEN_PREFIX,
];

/// The prefix of [`PLATFORM_SECRET_PREFIXES`] that `text` holds anywhere, in any case (a prefix
/// with its case changed still gives the secret away).
pub fn platform_secret_in(text: &[u8]) -> Option<&'static str> {
    PLATFORM_SECRET_PREFIXES.iter().copied().find(|p| {
        text.windows(p.len())
            .any(|w| w.eq_ignore_ascii_case(p.as_bytes()))
    })
}

/// 32 random bytes from the operating system's CSPRNG (through the thread RNG of `rand`).
pub fn random_bytes() -> [u8; 32] {
    let mut b = [0u8; 32];
    rand::fill(&mut b[..]);
    b
}

/// A new secret: `prefix` and 43 characters of base64url (256 bits). `prefix` is empty or one of
/// [`PLATFORM_SECRET_PREFIXES`] (a debug build refuses any other `ruum_` prefix).
pub fn random_secret(prefix: &str) -> String {
    debug_assert!(
        !prefix.starts_with("ruum_") || PLATFORM_SECRET_PREFIXES.contains(&prefix),
        "the secret prefix {prefix} is not in PLATFORM_SECRET_PREFIXES"
    );
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(random_bytes()))
}

/// The SHA-256 of a secret, as stored.
pub fn sha256(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// The part of a secret that is shown again to recognise it: the prefix and 4 characters.
pub fn display_prefix(secret: &str, prefix: &str) -> String {
    let rest: String = secret[prefix.len().min(secret.len())..]
        .chars()
        .take(4)
        .collect();
    format!("{prefix}{rest}")
}

/// The PKCE `S256` challenge of a verifier (RFC 7636): base64url(SHA-256(verifier)).
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Whether `s` is a valid PKCE verifier or challenge: 43 to 128 unreserved characters.
pub fn is_pkce_value(s: &str) -> bool {
    (43..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Compares two byte strings in constant time.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_have_the_prefix_and_256_bits() {
        let s = random_secret("ruum_agent_");
        assert!(s.starts_with("ruum_agent_"));
        assert_eq!(s.len(), "ruum_agent_".len() + 43);
        assert_ne!(s, random_secret("ruum_agent_"));
        assert_eq!(
            display_prefix(&s, "ruum_agent_").len(),
            "ruum_agent_".len() + 4
        );
    }

    /// Card GW-2: the list holds every kind of secret, and a text that holds one is found.
    #[test]
    fn every_platform_secret_prefix_is_found_in_a_text() {
        let all = [
            "ruum_agent_",
            "ruum_app_",
            "ruum_appkey_",
            "ruum_client_",
            "ruum_inv_",
            "ruum_link_",
            "ruum_rcpt_",
            "ruum_rt_",
        ];
        let mut listed = PLATFORM_SECRET_PREFIXES.to_vec();
        listed.sort_unstable();
        assert_eq!(listed, all);
        for p in all {
            let s = random_secret(p);
            for text in [s.clone(), format!("x {s}"), s.to_ascii_uppercase()] {
                assert_eq!(platform_secret_in(text.as_bytes()), Some(p), "{p}");
            }
        }
        for other in ["", "ruum", "ruum_", "ruum agent", "ruum_agents", "app_x"] {
            assert_eq!(platform_secret_in(other.as_bytes()), None, "{other}");
        }
    }

    #[test]
    #[should_panic(expected = "is not in PLATFORM_SECRET_PREFIXES")]
    fn a_secret_with_an_unlisted_prefix_is_refused_in_tests() {
        let _ = random_secret("ruum_new_");
    }

    #[test]
    fn pkce_matches_rfc_7636() {
        // The example of RFC 7636, appendix B.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!(is_pkce_value("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!is_pkce_value("short"));
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
