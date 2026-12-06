//! Cursor paging. Lists return `{ items, next_cursor }`; the cursor is opaque to the client.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// The nonce of [`seal_cursor`] (AES-GCM, 96 bits).
const CURSOR_NONCE_LEN: usize = 12;

/// Encrypts the position `plain` of a list with `key` (AES-256-GCM, a random nonce, `aad`
/// bound: for example the operation, the tenant and the caller). The client can neither read
/// nor change it. For lists that scan rows the caller may not see: the cursor can name the
/// last row a call looked at without telling the caller anything about it (review of card
/// X-1). The key comes from [`crate::identity::TokenIssuer::derive_key`].
pub fn seal_cursor(key: &[u8; 32], aad: &str, plain: &str) -> String {
    let mut nonce = [0u8; CURSOR_NONCE_LEN];
    rand::fill(&mut nonce[..]);
    let cipher = Aes256Gcm::new(key.into());
    let sealed = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plain.as_bytes(),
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
    String::from_utf8(plain).ok()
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
        assert!(!c.contains("123") && !c.contains("abc"), "{c}");
        assert_eq!(
            open_cursor(&key, "listIssues:t1:u1", &c).as_deref(),
            Some("u.123.abc")
        );
        assert_eq!(open_cursor(&key, "listIssues:t1:u2", &c), None);
        assert_eq!(open_cursor(&[8u8; 32], "listIssues:t1:u1", &c), None);
        assert_eq!(open_cursor(&key, "listIssues:t1:u1", "u.123.abc"), None);
        let mut bytes = URL_SAFE_NO_PAD.decode(&c).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let changed = URL_SAFE_NO_PAD.encode(bytes);
        assert_eq!(open_cursor(&key, "listIssues:t1:u1", &changed), None);
    }
}
