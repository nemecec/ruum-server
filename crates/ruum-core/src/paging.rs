//! Cursor paging. Lists return `{ items, next_cursor }`; the cursor is opaque to the client.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// The nonce of [`seal_cursor`] (AES-GCM, 96 bits).
const CURSOR_NONCE_LEN: usize = 12;
/// The plain text of a sealed cursor is padded to a multiple of this many bytes.
const CURSOR_PAD: usize = 128;

/// Encrypts the position `plain` of a list with `key` (AES-256-GCM, a random nonce, `aad`
/// bound: for example the operation, the tenant and the caller). The client can neither read
/// nor change it. For lists that scan rows the caller may not see: the cursor can name the
/// last row a call looked at without telling the caller anything about it (review of card
/// X-1). The key comes from [`crate::identity::TokenIssuer::derive_key`].
pub fn seal_cursor(key: &[u8; 32], aad: &str, plain: &str) -> String {
    // Padded with NUL bytes to a multiple of CURSOR_PAD, so the length of a cursor tells
    // nothing about the values in it (third Kimi review of X-1).
    let mut msg = plain.as_bytes().to_vec();
    let padded = msg.len().div_ceil(CURSOR_PAD).max(1) * CURSOR_PAD;
    msg.resize(padded, 0);
    let mut nonce = [0u8; CURSOR_NONCE_LEN];
    rand::fill(&mut nonce[..]);
    let cipher = Aes256Gcm::new(key.into());
    let sealed = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &msg,
                aad: aad.as_bytes(),
            },
        )
        .expect("AES-GCM encrypts a short cursor");
    let mut bytes = Vec::with_capacity(CURSOR_NONCE_LEN + sealed.len());
    bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&sealed);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The position of a cursor of [`seal_cursor`] with the same `key` and `aad`; `None` for any
/// other text.
pub fn open_cursor(key: &[u8; 32], aad: &str, text: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
    if bytes.len() <= CURSOR_NONCE_LEN {
        return None;
    }
    let (nonce, sealed) = bytes.split_at(CURSOR_NONCE_LEN);
    let nonce = <[u8; CURSOR_NONCE_LEN]>::try_from(nonce).ok()?;
    let plain = Aes256Gcm::new(key.into())
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: sealed,
                aad: aad.as_bytes(),
            },
        )
        .ok()?;
    let end = plain.iter().position(|b| *b == 0).unwrap_or(plain.len());
    String::from_utf8(plain[..end].to_vec()).ok()
}

/// The largest page size that a list returns.
pub const MAX_PAGE_SIZE: u32 = 1000;
/// The page size when the client does not ask for one.
pub const DEFAULT_PAGE_SIZE: u32 = 100;

/// An opaque cursor (base64url of an internal position).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub String);

/// A request for one page.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PageRequest {
    pub cursor: Option<Cursor>,
    pub limit: Option<u32>,
}

impl PageRequest {
    /// The page size, clamped to `1..=MAX_PAGE_SIZE`.
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE)
    }
}

/// One page of results.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// The cursor for the next page, or `None` on the last page.
    pub next_cursor: Option<Cursor>,
}

impl<T> Page<T> {
    pub fn empty() -> Self {
        Self {
            items: Vec::new(),
            next_cursor: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_cursor_opens_only_with_its_key_and_aad() {
        let key = [7u8; 32];
        let c = seal_cursor(&key, "listIssues:t1:u1", "u.123.abc");
        // The plain text is not in the cursor, neither as text nor as bytes. Random output can
        // hold a short string like "123" (backlog T-260); it cannot hold "u.123.abc" as text
        // ('.' is not in the base64url alphabet), and nine given bytes at one place have odds
        // of 2^-72.
        assert!(!c.contains("u.123.abc"), "{c}");
        let raw = URL_SAFE_NO_PAD.decode(&c).unwrap();
        assert!(
            !raw.windows(b"u.123.abc".len()).any(|w| w == b"u.123.abc"),
            "{c}"
        );
        assert_eq!(
            open_cursor(&key, "listIssues:t1:u1", &c).as_deref(),
            Some("u.123.abc")
        );
        assert_eq!(open_cursor(&key, "listIssues:t1:u2", &c), None);
        assert_eq!(open_cursor(&[8u8; 32], "listIssues:t1:u1", &c), None);
        assert_eq!(open_cursor(&key, "listIssues:t1:u1", "u.123.abc"), None);
        // The length does not depend on the values.
        let short = seal_cursor(&key, "a", "n.1.0123456789abcdef0123456789abcdef");
        let long = seal_cursor(
            &key,
            "a",
            "l.1765000000000000000.0123456789abcdef0123456789abcdef",
        );
        assert_eq!(short.len(), long.len());
        let mut bytes = URL_SAFE_NO_PAD.decode(&c).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let changed = URL_SAFE_NO_PAD.encode(bytes);
        assert_eq!(open_cursor(&key, "listIssues:t1:u1", &changed), None);
    }
}
