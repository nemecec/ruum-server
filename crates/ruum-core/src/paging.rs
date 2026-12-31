//! Cursor paging. Lists return `{ items, next_cursor }`; the cursor is opaque to the client.

use crate::actor::Context;
use crate::error::{ApiError, Error, ErrorCode, Result};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// The key derivation purpose for sealed list cursors.
pub const CURSOR_KEY_PURPOSE: &str = "cursor:list";
/// Whether a row of the platform can have the time `at` of a cursor. A cursor is the client's text: any
/// other time is refused before it reaches the store, which cannot hold every time of [`time`].
pub fn is_row_time(at: time::OffsetDateTime) -> bool {
    at.year() >= 1970
}

/// The default number of raw rows one permission-filtered list page scans before stopping early
/// with a sealed continuation cursor.
pub const DEFAULT_SCAN_PAGE: usize = 1_000;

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

/// The `400 bad_request` error for an invalid, tampered, cross-caller, or old-format cursor.
pub fn bad_cursor() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::BadRequest, "the cursor is not valid")
            .with_hint("pass the next_cursor of the last call, or no cursor to start over"),
    )
}

/// Associated data binding a sealed cursor to one operation, tenant, and calling principal.
pub fn cursor_aad(op: &str, ctx: &Context) -> String {
    format!(
        "{op}:{}:{:?}:{}",
        ctx.tenant.0.simple(),
        ctx.actor.actor.kind,
        ctx.actor.actor.id.0.simple()
    )
}

/// Seals a JSON-serializable cursor position for `(op, ctx)`.
pub fn seal_value<T: Serialize>(key: &[u8; 32], op: &str, ctx: &Context, value: &T) -> Cursor {
    let plain = serde_json::to_string(value).unwrap_or_default();
    Cursor(seal_cursor(key, &cursor_aad(op, ctx), &plain))
}

/// Opens and deserializes a sealed cursor for `(op, ctx)`. Any unsealed (old-format),
/// malformed, wrong-operation, wrong-tenant, or wrong-caller cursor returns [`bad_cursor`].
pub fn open_value<T: for<'de> Deserialize<'de>>(
    key: &[u8; 32],
    op: &str,
    ctx: &Context,
    cursor: &Cursor,
) -> Result<T> {
    let plain = open_cursor(key, &cursor_aad(op, ctx), &cursor.0).ok_or_else(bad_cursor)?;
    serde_json::from_str(&plain).map_err(|_| bad_cursor())
}

/// One bounded scan over an ordered list whose rows are filtered by permission after reading.
///
/// Reads raw batches up to `budget` rows in all (`fetch(after, take)`). Each batch is filtered
/// to visible items (`filter`). When more than `limit` visible items are found, returns `limit`
/// items and the cursor position of the last returned visible item. When `budget` runs out
/// before the underlying rows end, returns the visible items found so far (possibly none) and
/// the position of the last raw row checked, which the caller seals with [`seal_value`]. When
/// the underlying rows end before filling `limit`, returns `None` as the next position.
pub async fn scan_page<K, R, T, Fetch, FetchFut, Filter, FilterFut>(
    limit: usize,
    budget: usize,
    start: Option<K>,
    mut fetch: Fetch,
    row_pos: impl Fn(&R) -> K,
    mut filter: Filter,
    item_pos: impl Fn(&T) -> K,
) -> Result<(Vec<T>, Option<K>)>
where
    K: Clone,
    Fetch: FnMut(Option<K>, usize) -> FetchFut,
    FetchFut: std::future::Future<Output = Result<Vec<R>>>,
    Filter: FnMut(Vec<R>) -> FilterFut,
    FilterFut: std::future::Future<Output = Result<Vec<T>>>,
{
    let budget = budget.max(1);
    let batch = (limit + 1).max(100);
    let mut items: Vec<T> = Vec::new();
    let mut cursor = start;
    let mut scanned = 0usize;
    let mut ended = false;
    loop {
        if scanned >= budget {
            break;
        }
        let take = batch.min(budget - scanned);
        let raw = fetch(cursor.clone(), take).await?;
        let read = raw.len();
        scanned += read;
        if let Some(last) = raw.last() {
            cursor = Some(row_pos(last));
        }
        if !raw.is_empty() {
            items.extend(filter(raw).await?);
        }
        if read < take {
            ended = true;
            break;
        }
        if items.len() > limit {
            break;
        }
    }
    let next = if items.len() > limit {
        items.truncate(limit);
        items.last().map(item_pos)
    } else if !ended && scanned > 0 {
        cursor
    } else {
        None
    };
    Ok((items, next))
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

    /// Pages through the numbers `1..=rows` of which `visible` picks some, until the end.
    /// Returns the items and the number of pages; no page reads more than `budget` rows.
    async fn walk(
        rows: u32,
        limit: usize,
        budget: usize,
        visible: fn(u32) -> bool,
    ) -> (Vec<u32>, u32) {
        let (mut all, mut pages, mut start) = (Vec::new(), 0, None);
        loop {
            let read = std::cell::Cell::new(0usize);
            let read_ref = &read;
            let (items, next) = scan_page(
                limit,
                budget,
                start,
                |after: Option<u32>, take| async move {
                    let from = after.unwrap_or(0) + 1;
                    let batch: Vec<u32> = (from..=rows).take(take).collect();
                    read_ref.set(read_ref.get() + batch.len());
                    Ok(batch)
                },
                |r| *r,
                |batch| async move { Ok(batch.into_iter().filter(|r| visible(*r)).collect()) },
                |r| *r,
            )
            .await
            .unwrap();
            assert!(read.get() <= budget && items.len() <= limit);
            pages += 1;
            assert!(pages < 1_000, "the list ends");
            all.extend(items);
            start = next;
            if start.is_none() {
                return (all, pages);
            }
        }
    }

    #[tokio::test]
    async fn a_scan_finds_every_visible_row_once() {
        for rows in [0, 1, 2, 7, 99, 100, 101, 250] {
            for limit in [1, 3, 100, 120] {
                for budget in [1, 2, 100, 1_000] {
                    let (all, _) = walk(rows, limit, budget, |_| true).await;
                    assert_eq!(all, (1..=rows).collect::<Vec<_>>());
                    let (some, _) = walk(rows, limit, budget, |r| r % 7 == 0).await;
                    assert_eq!(some, (1..=rows).filter(|r| r % 7 == 0).collect::<Vec<_>>());
                }
            }
        }
        // Pages without an item go on: only the last row is visible.
        assert_eq!(walk(50, 10, 10, |r| r == 50).await, (vec![50], 6));
        // Hidden rows after the last visible one make no further page inside one scan.
        assert_eq!(walk(50, 1, 1_000, |r| r == 1).await, (vec![1], 1));
    }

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
