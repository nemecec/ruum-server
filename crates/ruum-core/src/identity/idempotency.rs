//! Idempotency keys of writes (table `idempotency_keys`; the `Idempotency-Key` header of
//! `contracts/openapi.yaml`).
//!
//! A retry with the same key and the same request within 24 hours gets the first response. The
//! same key with another request fails with `409 idempotency_key_reused`. While the first request
//! runs, a retry fails with `409 conflict`. A first request that ends with a server error leaves
//! no row, so the retry runs again.
//!
//! Keys belong to the actor and a tenant: the tenant the credentials are bound to, else the
//! tenant of the request (the `Ruum-Tenant` header or the `/v1/tenants/{id}` path) when the
//! caller is a member or guest there, else the user's home tenant. The HTTP layer
//! (`ruum_api::auth::idempotency`) calls this store.
//!
//! A response that holds a secret shown once (an agent API key, an app password, a refresh
//! token, an OAuth client secret, an invitation token, a share link token), or that says
//! `Cache-Control: no-store` (for example the share-link access token of `resolveShareLink`),
//! is never kept: the stores keep [`secret_withheld`] in its place, so a retry gets
//! `409 conflict` and the secret is never in the database (decision 0001-7: only SHA-256). The
//! same holds for an answer larger than [`MAX_STORED_BODY`], so no caller can fill the platform
//! database that all tenants share with stored answers (card IDEMP-1, WEB-2).
//!
//! The trigger `idempotency_keys_answer` (migration 0076) keeps the rows of a tenant's database,
//! OAuth codes and large answers out of the table also for a server of the previous release. Rows
//! from before the trigger end with their key after [`KEY_HOURS`]; until then [`replayable`]
//! never gives such an answer out.
//!
//! A server error gives the key up, unless the write is known to be committed ([`CommitMark`]):
//! then the key stays taken, and a retry gets [`failed_after_commit`].

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::secret;
use crate::ids::TenantId;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use uuid::Uuid;

/// How long a key is kept.
pub const KEY_HOURS: i64 = 24;

/// The largest response body that is kept for a retry (256 KiB). Provisional: chosen from the
/// review of WEB-2, not measured. Migration 0076 has the same number.
pub const MAX_STORED_BODY: usize = 256 * 1024;

/// A stored response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The length of the random part of a secret (`secret::random_secret`: 43 base64url characters).
const SECRET_BODY_LEN: usize = 43;

/// Whether `body` holds a whole secret: one of [`secret::PLATFORM_SECRET_PREFIXES`] followed by
/// at least 43 base64url characters. A display prefix (`ruum_agent_AbCd`) is not a secret.
pub fn body_holds_secret(body: &[u8]) -> bool {
    secret::PLATFORM_SECRET_PREFIXES.iter().any(|p| {
        let p = p.as_bytes();
        body.windows(p.len()).enumerate().any(|(i, w)| {
            w == p
                && body[i + p.len()..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    .count()
                    >= SECRET_BODY_LEN
        })
    })
}

/// Whether a response must not be kept: it is larger than [`MAX_STORED_BODY`], holds a secret, or
/// says `Cache-Control: no-store`.
pub fn must_not_store(response: &StoredResponse) -> bool {
    response.body.len() > MAX_STORED_BODY
        || body_holds_secret(&response.body)
        || response.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("cache-control") && v.to_ascii_lowercase().contains("no-store")
        })
}

/// What is kept in place of a response that must not be kept: `409 conflict`, which tells the
/// client that the first request succeeded but its answer is not shown again.
pub fn secret_withheld(status: u16) -> StoredResponse {
    let error = ApiError::new(
        ErrorCode::Conflict,
        format!(
            "the first request with this Idempotency-Key has ended (HTTP {status}); its answer \
             is not kept (a secret that is shown only once, rows of a database, or an answer \
             that is too large)"
        ),
    )
    .with_hint(
        "read the resource to find what the first request did; if a secret is lost, revoke it \
         and make a new one with a new key",
    );
    StoredResponse {
        status: 409,
        headers: vec![("content-type".into(), "application/json".into())],
        body: serde_json::to_vec(&serde_json::json!({ "error": error })).unwrap_or_default(),
    }
}

/// The response as it may be kept: `response`, or [`secret_withheld`] when it must not be kept.
/// Every [`IdempotencyStore::finish`] stores this.
pub fn storable(response: &StoredResponse) -> StoredResponse {
    if must_not_store(response) {
        secret_withheld(response.status)
    } else {
        response.clone()
    }
}

/// A stored answer as a retry may get it. A server of the previous release could store the rows of
/// `queryDatabase` and the OAuth code of `oauthConsent` before migration 0076; such an answer is
/// replaced by [`secret_withheld`]. The rule is that of the trigger of the migration.
pub fn replayable(path: &str, stored: StoredResponse) -> StoredResponse {
    let query = path
        .strip_prefix("/v1/databases/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(_, tail)| tail == "query");
    let keep = if path == "/v1/oauth/consent" {
        stored.status >= 400
    } else if query && stored.status != 409 {
        stored.status == 200
            && serde_json::from_slice::<serde_json::Value>(&stored.body)
                .is_ok_and(|v| v["rows"].as_array().is_some_and(Vec::is_empty))
    } else {
        true
    };
    if keep {
        stored
    } else {
        secret_withheld(stored.status)
    }
}

/// What is kept when a request failed after its write was committed ([`CommitMark`]): `409
/// conflict`, so a retry does not write a second time.
pub fn failed_after_commit(status: u16) -> StoredResponse {
    let error = ApiError::new(
        ErrorCode::Conflict,
        format!(
            "the first request with this Idempotency-Key wrote its change and then failed \
             (HTTP {status})"
        ),
    )
    .with_hint("read the resource to see the change; use a new key for a new request");
    StoredResponse {
        status: 409,
        headers: vec![("content-type".into(), "application/json".into())],
        body: serde_json::to_vec(&serde_json::json!({ "error": error })).unwrap_or_default(),
    }
}

tokio::task_local! {
    /// The mark of the request that runs in this task.
    static COMMITTED: Arc<AtomicBool>;
    /// True while the one write of the request runs ([`single_write`]), false in a [`step`] of it.
    static SINGLE_WRITE: bool;
}

/// Whether the write of a request is known to be committed. The idempotency layer runs the
/// request in [`Self::watch`]; the code that commits calls [`write_committed`].
#[derive(Clone, Debug, Default)]
pub struct CommitMark(Arc<AtomicBool>);

impl CommitMark {
    /// Runs `f`; a [`write_committed`] in it sets this mark. Not in tasks that `f` spawns.
    pub async fn watch<F: Future>(&self, f: F) -> F::Output {
        COMMITTED.scope(self.0.clone(), f).await
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Says that the write which the request asked for is committed, so a later server error does not
/// give its idempotency key up. Call it only for that write, right after its commit, not for a
/// side effect that a retry may repeat. Outside [`CommitMark::watch`] it does nothing.
pub fn write_committed() {
    let _ = COMMITTED.try_with(|c| c.store(true, Ordering::SeqCst));
}

/// Runs `f`, the store call that is the whole write of the request: the commit of the store in it
/// ([`store_committed`]) counts as [`write_committed`]. So a failure between that commit and the
/// answer (the read of the new row, the caller's rights) keeps the key, and a retry does not
/// create a second item. Not for an operation of several steps, whose retry must go on with the
/// same key. Not in tasks that `f` spawns.
pub async fn single_write<F: Future>(f: F) -> F::Output {
    SINGLE_WRITE.scope(true, f).await
}

/// Runs `f`, a store call that is only a part of the write around it: its commit says nothing.
pub async fn step<F: Future>(f: F) -> F::Output {
    SINGLE_WRITE.scope(false, f).await
}

/// A store calls it right after the commit of a write and before any step that can fail. It does
/// nothing outside [`single_write`], because the store does not know whether its write is the
/// whole request.
pub fn store_committed() {
    if SINGLE_WRITE.try_with(|single| *single).unwrap_or(false) {
        write_committed();
    }
}

/// What [`IdempotencyStore::begin`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begin {
    /// The key is new; the request runs and its response is stored with `finish`.
    Fresh,
    /// The same request ran before: send this response again.
    Replay(StoredResponse),
}

/// Who and where a key belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyRef {
    pub tenant: TenantId,
    pub actor: Uuid,
    pub key: String,
}

/// The hash of a request: method, path and query, tenant header and body.
pub fn request_hash(method: &str, uri: &str, tenant_header: Option<&str>, body: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(method.as_bytes());
    h.update([0]);
    h.update(uri.as_bytes());
    h.update([0]);
    h.update(tenant_header.unwrap_or_default().as_bytes());
    h.update([0]);
    h.update(body);
    h.finalize().into()
}

/// Checks the key: 8 to 255 printable characters.
pub fn check_key(key: &str) -> Result<()> {
    if (8..=255).contains(&key.len()) && key.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        Ok(())
    } else {
        Err(Error::Api(
            ApiError::new(
                ErrorCode::BadRequest,
                "the Idempotency-Key must have 8 to 255 printable characters",
            )
            .with_hint("use a UUID"),
        ))
    }
}

pub fn key_reused() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::IdempotencyKeyReused,
            "this Idempotency-Key was used for another request",
        )
        .with_hint("use a new key for a new request"),
    )
}

pub fn in_flight() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "a request with this Idempotency-Key is still running",
        )
        .with_hint("retry in a moment"),
    )
}

#[async_trait]
pub trait IdempotencyStore: Send + Sync {
    /// Claims the key for a request, or finds the stored response. Fails with
    /// `idempotency_key_reused` for another request and `conflict` while the first one runs.
    async fn begin(
        &self,
        key: &KeyRef,
        method: &str,
        path: &str,
        request_hash: [u8; 32],
    ) -> Result<Begin> {
        self.begin_kept(
            key,
            method,
            path,
            request_hash,
            time::Duration::hours(KEY_HOURS),
        )
        .await
    }
    /// As [`Self::begin`], but a new key is kept for `keep`, not [`KEY_HOURS`] (card G-3d): a
    /// claim of a short-lived token only needs to outlive the token, whose `exp` refuses every
    /// later use. An expired key is free again.
    async fn begin_kept(
        &self,
        key: &KeyRef,
        method: &str,
        path: &str,
        request_hash: [u8; 32],
        keep: time::Duration,
    ) -> Result<Begin>;
    /// Stores the response of the request that claimed the key, as [`storable`] gives it (never
    /// a secret).
    async fn finish(&self, key: &KeyRef, response: &StoredResponse) -> Result<()>;
    /// Gives the key up (the request failed with a server error and no known commit), so a retry
    /// runs again.
    async fn abandon(&self, key: &KeyRef) -> Result<()>;
}

struct Row {
    hash: [u8; 32],
    response: Option<StoredResponse>,
    expires_at: OffsetDateTime,
}

/// The in-memory store.
#[derive(Default)]
pub struct MemoryIdempotencyStore {
    rows: Mutex<HashMap<KeyRef, Row>>,
}

impl MemoryIdempotencyStore {
    /// Inspect a cached response without claiming a key or expiring other rows.
    pub fn stored_response(&self, key: &KeyRef) -> Option<StoredResponse> {
        let rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        rows.get(key)?.response.clone()
    }
}

#[cfg(test)]
impl MemoryIdempotencyStore {
    /// Test clock (backlog T-282): moves every row's expiry `by` into the past, the same as the
    /// clock moving `by` forward, so a test of a short claim needs no wall-clock sleep.
    pub(crate) fn advance(&self, by: time::Duration) {
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        for r in rows.values_mut() {
            r.expires_at -= by;
        }
    }
}

#[async_trait]
impl IdempotencyStore for MemoryIdempotencyStore {
    async fn begin_kept(
        &self,
        key: &KeyRef,
        _method: &str,
        _path: &str,
        request_hash: [u8; 32],
        keep: time::Duration,
    ) -> Result<Begin> {
        let now = crate::now();
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        rows.retain(|_, r| r.expires_at > now);
        match rows.get(key) {
            Some(r) if r.hash != request_hash => Err(key_reused()),
            Some(Row {
                response: Some(resp),
                ..
            }) => Ok(Begin::Replay(resp.clone())),
            Some(_) => Err(in_flight()),
            None => {
                rows.insert(
                    key.clone(),
                    Row {
                        hash: request_hash,
                        response: None,
                        expires_at: now + keep,
                    },
                );
                Ok(Begin::Fresh)
            }
        }
    }

    async fn finish(&self, key: &KeyRef, response: &StoredResponse) -> Result<()> {
        if let Some(r) = self
            .rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(key)
        {
            r.response = Some(storable(response));
        }
        Ok(())
    }

    async fn abandon(&self, key: &KeyRef) -> Result<()> {
        self.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(body: &str, headers: Vec<(&str, &str)>) -> StoredResponse {
        StoredResponse {
            status: 201,
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn secrets_are_found_but_display_prefixes_are_not() {
        let key = crate::identity::secret::random_secret(crate::agents::API_KEY_PREFIX);
        let pw = crate::identity::secret::random_secret(crate::identity::APP_PASSWORD_PREFIX);
        assert!(body_holds_secret(
            format!(r#"{{"secret":"{key}"}}"#).as_bytes()
        ));
        assert!(body_holds_secret(
            format!(r#"{{"secret":"{pw}"}}"#).as_bytes()
        ));
        assert!(!body_holds_secret(
            br#"{"prefix":"ruum_agent_AbCd","name":"bot"}"#
        ));
        assert!(!body_holds_secret(b"{}"));
    }

    #[test]
    fn a_secret_or_no_store_is_withheld() {
        let key = crate::identity::secret::random_secret(crate::agents::API_KEY_PREFIX);
        let kept = storable(&resp(&format!(r#"{{"secret":"{key}"}}"#), vec![]));
        assert_eq!(kept.status, 409);
        assert!(!String::from_utf8_lossy(&kept.body).contains("ruum_agent_"));
        let kept = storable(&resp("{}", vec![("cache-control", "no-store")]));
        assert_eq!(kept.status, 409);
        let plain = resp(r#"{"id":"x"}"#, vec![("content-type", "application/json")]);
        assert_eq!(storable(&plain), plain);
    }

    /// Card IDEMP-1 (WEB-2): an answer over the size limit is not kept; one at the limit is.
    #[test]
    fn a_large_answer_is_withheld() {
        let at_the_limit = resp(&"x".repeat(MAX_STORED_BODY), vec![]);
        assert_eq!(storable(&at_the_limit), at_the_limit);
        let kept = storable(&resp(&"x".repeat(MAX_STORED_BODY + 1), vec![]));
        assert_eq!(kept.status, 409);
        assert!(kept.body.len() < 1024);
    }

    /// Card IDEMP-1 (WEB-2, AUTH-8): an answer that the previous release stored with rows or a
    /// code is not given out.
    #[test]
    fn an_old_answer_with_rows_is_not_replayed() {
        let query = "/v1/databases/0190b6c4-5f3e-7cc1-9a4b-1f2e3d4c5b6a/query";
        let old = |status: u16, body: &str| StoredResponse {
            status,
            ..resp(body, vec![])
        };
        for (path, status, body, given) in [
            (query, 200, r#"{"rows":[["Rosa"]]}"#, false),
            (query, 200, r#"{"rows":[],"rows_affected":2}"#, true),
            (query, 200, "Rosa is not JSON", false),
            (query, 422, r#"{"error":{"message":"Rosa"}}"#, false),
            (query, 409, r#"{"error":{"code":"conflict"}}"#, true),
            (
                "/v1/oauth/consent",
                200,
                r#"{"redirect_to":"x?code=Rosa"}"#,
                false,
            ),
            ("/v1/oauth/consent", 422, r#"{"error":{}}"#, true),
            ("/v1/nodes", 201, r#"{"rows":[["Rosa"]]}"#, true),
        ] {
            let stored = old(status, body);
            let got = replayable(path, stored.clone());
            if given {
                assert_eq!(got, stored, "{path} {status}");
            } else {
                assert_eq!(got.status, 409, "{path} {status}");
                let text = String::from_utf8_lossy(&got.body);
                assert!(!text.contains("Rosa"));
                // The first request may have been refused: the text must not say it succeeded.
                assert!(
                    text.contains(&format!("has ended (HTTP {status})")),
                    "{text}"
                );
                assert!(!text.contains("succeeded"), "{text}");
            }
        }
    }

    /// Only the commit of a store inside [`single_write`] marks the request.
    #[tokio::test]
    async fn only_a_single_write_marks_the_commit_of_its_store() {
        let mark = CommitMark::default();
        mark.watch(async { store_committed() }).await;
        assert!(!mark.is_set(), "a step of a longer operation");
        mark.watch(single_write(async {})).await;
        assert!(!mark.is_set(), "nothing was committed");
        mark.watch(single_write(step(async { store_committed() })))
            .await;
        assert!(!mark.is_set(), "a part of the write");
        mark.watch(single_write(async { store_committed() })).await;
        assert!(mark.is_set());
        // Without the idempotency layer it does nothing.
        single_write(async { store_committed() }).await;
    }

    /// The answer of `createShareLink` holds the link token (`ruum_link_...`) in `token` and in
    /// the URL fragment; it is a secret like the others (decision 0001-7, `share_links` keeps only
    /// the hash).
    #[test]
    fn share_link_tokens_are_secrets() {
        let token = crate::sharing::rules::new_link_token();
        assert!(body_holds_secret(
            format!(r#"{{"token":"{token}"}}"#).as_bytes()
        ));
        assert!(body_holds_secret(
            format!(r#"{{"url":"https://ruum.localhost/s#{token}"}}"#).as_bytes()
        ));
        let kept = storable(&resp(
            &format!(r#"{{"share_link":{{"token":"{token}"}}}}"#),
            vec![],
        ));
        assert_eq!(kept.status, 409);
        assert!(!String::from_utf8_lossy(&kept.body).contains("ruum_link_"));
        // A link listed later carries no token.
        assert!(!body_holds_secret(br#"{"token":null,"role":"view"}"#));
    }

    #[tokio::test]
    async fn the_memory_store_never_keeps_a_secret() {
        let store = MemoryIdempotencyStore::default();
        let k = KeyRef {
            tenant: TenantId::new(),
            actor: Uuid::now_v7(),
            key: "key-00000001".into(),
        };
        assert_eq!(
            store.begin(&k, "POST", "/x", [1; 32]).await.unwrap(),
            Begin::Fresh
        );
        let key = crate::identity::secret::random_secret(crate::agents::API_KEY_PREFIX);
        store
            .finish(&k, &resp(&format!(r#"{{"secret":"{key}"}}"#), vec![]))
            .await
            .unwrap();
        let Begin::Replay(r) = store.begin(&k, "POST", "/x", [1; 32]).await.unwrap() else {
            panic!("expected a replay");
        };
        assert_eq!(r.status, 409);
        assert!(!String::from_utf8_lossy(&r.body).contains(&key));
    }
}
