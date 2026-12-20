//! The held-call mark (card LIMITS-3, backlog T-312).
//!
//! The internal gateway holds an app-to-app call while the called app wakes (card INT-COLD):
//! while the core's `POST /call` answers `starting`, the runtime API asks again after a pause.
//! Before this card each question counted one check of the caller's rate
//! (`apps::call_rates`), so 16 held calls of one caller during a long wake could use up the
//! caller's rate and its other calls got `429`.
//!
//! Now the first question of a call counts as before, and the core's `starting` answer carries
//! a **held-call mark**: a value that only the core can make, bound to that first check (the
//! caller's tenant, app, principal and deployment, the binding and the API) and valid for
//! [`HELD_CALL_MARK_LIFE`] from it. The runtime API sends the mark with each later question of
//! the same call; a question with a valid mark does not count against the rate again, and a
//! `starting` answer to it returns the same mark (the life does not grow). A question without a
//! mark, or with a mark that is not valid (another caller, binding or API, expired, forged, or
//! made by a core without the same tenant key), counts as before. So the rate still bounds
//! the calls a caller makes; the questions of a held call are bounded by the hold itself (the
//! runtime API's bound of held calls per tenant and in all, its pauses and the call deadline).
//!
//! The mark is `base64url(version || expires || mac)`: version 1 (one byte), the end of its
//! life in Unix milliseconds (8 bytes, big endian) and a keyed BLAKE3 MAC (32 bytes) over the
//! bound values and the end. The MAC key is derived from the tenant's key and the caller app
//! (`sealing_key(.., "held-call")`), so every core replica of a tenant checks the marks of the
//! others, and a mark of one tenant or app never passes for another.

use super::sealing_key;
use super::wire::Caller;
use crate::ids::NodeId;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How long a held-call mark is valid after the first check of its call: the longest call
/// deadline of the runtime API (30 s, `ruum_runtime_api::internal::MAX_CALL_DEADLINE`) and a
/// margin for the last question in flight.
pub const HELD_CALL_MARK_LIFE: Duration = Duration::from_secs(35);

/// How far another replica's clock may be ahead: a mark whose end is further away than its life
/// and this is not valid.
const CLOCK_SKEW: Duration = Duration::from_secs(5);

const VERSION: u8 = 1;
const LEN: usize = 1 + 8 + 32;

/// A held-call mark on the wire between the core and the runtime API. Never printed by
/// `Debug`: it lets questions pass the rate.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HeldCallMark(pub String);

impl std::fmt::Debug for HeldCallMark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldCallMark([redacted])")
    }
}

/// What a mark is bound to: the first check of one call.
pub struct Bound<'a> {
    pub caller: &'a Caller,
    pub binding: &'a str,
    pub api: &'a str,
}

fn mac(key: &[u8; 32], b: &Bound<'_>, expires_ms: u64) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(b"ruum held call mark v1");
    h.update(b.caller.tenant_id.0.as_bytes());
    h.update(b.caller.app_id.0.as_bytes());
    h.update(b.caller.principal.as_bytes());
    h.update(b.caller.deployment_id.as_bytes());
    for part in [b.binding, b.api] {
        h.update(&(part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    h.update(&expires_ms.to_be_bytes());
    *h.finalize().as_bytes()
}

/// The MAC key of the marks of `app` in a tenant with the key `tenant_key`.
pub fn mark_key(tenant_key: &[u8; 32], app: NodeId) -> [u8; 32] {
    sealing_key(tenant_key, app, "held-call")
}

fn now_ms(now: time::OffsetDateTime) -> u64 {
    u64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap_or(0)
}

/// A new mark for the first check of a call at `now`.
pub fn mint(key: &[u8; 32], b: &Bound<'_>, now: time::OffsetDateTime) -> HeldCallMark {
    let expires = now_ms(now).saturating_add(HELD_CALL_MARK_LIFE.as_millis() as u64);
    let mut raw = Vec::with_capacity(LEN);
    raw.push(VERSION);
    raw.extend_from_slice(&expires.to_be_bytes());
    raw.extend_from_slice(&mac(key, b, expires));
    HeldCallMark(URL_SAFE_NO_PAD.encode(raw))
}

/// True when `mark` was made by [`mint`] with `key` for the same `b`, and its life has not
/// ended at `now`. The MAC is compared in constant time.
pub fn valid(
    key: &[u8; 32],
    b: &Bound<'_>,
    mark: &HeldCallMark,
    now: time::OffsetDateTime,
) -> bool {
    // A mark is short; anything longer is not one (and is not decoded).
    if mark.0.len() > 64 {
        return false;
    }
    let Ok(raw) = URL_SAFE_NO_PAD.decode(mark.0.as_bytes()) else {
        return false;
    };
    if raw.len() != LEN || raw[0] != VERSION {
        return false;
    }
    let mut e = [0u8; 8];
    e.copy_from_slice(&raw[1..9]);
    let expires = u64::from_be_bytes(e);
    let now = now_ms(now);
    let longest = (HELD_CALL_MARK_LIFE + CLOCK_SKEW).as_millis() as u64;
    if expires <= now || expires > now.saturating_add(longest) {
        return false;
    }
    let mut got = [0u8; 32];
    got.copy_from_slice(&raw[9..]);
    blake3::Hash::from(got) == blake3::Hash::from(mac(key, b, expires))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::app_sign_in::AppEnv;
    use crate::ids::TenantId;
    use uuid::Uuid;

    fn caller() -> Caller {
        Caller {
            tenant_id: TenantId(Uuid::now_v7()),
            app_id: NodeId(Uuid::now_v7()),
            principal: Uuid::now_v7(),
            deployment_id: Uuid::now_v7(),
            environment: AppEnv::Live,
        }
    }

    #[test]
    fn a_mark_holds_for_its_call_only_and_only_for_its_life() {
        let c = caller();
        let tk = [7u8; 32];
        let key = mark_key(&tk, c.app_id);
        let b = Bound {
            caller: &c,
            binding: "orders",
            api: "api",
        };
        let t0 = time::OffsetDateTime::now_utc();
        let m = mint(&key, &b, t0);
        assert!(valid(&key, &b, &m, t0));
        assert!(valid(&key, &b, &m, t0 + Duration::from_secs(34)));
        assert!(
            !valid(&key, &b, &m, t0 + HELD_CALL_MARK_LIFE),
            "past its life"
        );
        // Another binding, API, principal, deployment, app or tenant key: not valid.
        for (binding, api) in [("other", "api"), ("orders", "other"), ("orders\0", "api")] {
            let o = Bound {
                caller: &c,
                binding,
                api,
            };
            assert!(!valid(&key, &o, &m, t0), "{binding} {api}");
        }
        let mut c2 = c.clone();
        c2.principal = Uuid::now_v7();
        assert!(!valid(&key, &Bound { caller: &c2, ..b }, &m, t0));
        let mut c3 = c.clone();
        c3.deployment_id = Uuid::now_v7();
        assert!(!valid(&key, &Bound { caller: &c3, ..b }, &m, t0));
        let mut c4 = c.clone();
        c4.tenant_id = TenantId(Uuid::now_v7());
        assert!(!valid(&key, &Bound { caller: &c4, ..b }, &m, t0));
        assert!(!valid(&mark_key(&tk, NodeId(Uuid::now_v7())), &b, &m, t0));
        assert!(!valid(&mark_key(&[8u8; 32], c.app_id), &b, &m, t0));
        // A changed end of life, a changed MAC, garbage and a long value: not valid.
        let mut raw = URL_SAFE_NO_PAD.decode(m.0.as_bytes()).unwrap();
        raw[8] ^= 1;
        assert!(!valid(
            &key,
            &b,
            &HeldCallMark(URL_SAFE_NO_PAD.encode(&raw)),
            t0
        ));
        let mut raw = URL_SAFE_NO_PAD.decode(m.0.as_bytes()).unwrap();
        raw[40] ^= 1;
        assert!(!valid(
            &key,
            &b,
            &HeldCallMark(URL_SAFE_NO_PAD.encode(&raw)),
            t0
        ));
        assert!(!valid(&key, &b, &HeldCallMark("not a mark".into()), t0));
        assert!(!valid(&key, &b, &HeldCallMark("A".repeat(200)), t0));
        // A mark from a clock far ahead (a life longer than allowed) is not valid.
        let ahead = mint(&key, &b, t0 + Duration::from_secs(60));
        assert!(!valid(&key, &b, &ahead, t0));
        assert_eq!(format!("{m:?}"), "HeldCallMark([redacted])");
    }

    /// The wire change is additive: a runtime API of the earlier release (a unit `starting`)
    /// reads the new answer, this release reads the earlier answer and the earlier question.
    #[test]
    fn the_mark_is_additive_on_the_wire() {
        use super::super::wire::{ApiCallAnswer, ApiCallQuery};
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(tag = "state", rename_all = "snake_case")]
        enum Earlier {
            Starting,
            Denied,
        }
        let new = ApiCallAnswer::Starting {
            held: Some(HeldCallMark("abc".into())),
        };
        let text = serde_json::to_string(&new).unwrap();
        assert_eq!(text, r#"{"state":"starting","held":"abc"}"#);
        assert_eq!(
            serde_json::from_str::<Earlier>(&text).unwrap(),
            Earlier::Starting
        );
        assert_eq!(
            serde_json::from_str::<ApiCallAnswer>(r#"{"state":"starting"}"#).unwrap(),
            ApiCallAnswer::Starting { held: None }
        );
        assert_eq!(
            serde_json::to_string(&ApiCallAnswer::Starting { held: None }).unwrap(),
            r#"{"state":"starting"}"#
        );
        let c = caller();
        let q = serde_json::json!({ "caller": c, "binding": "orders", "api": "api" });
        let q: ApiCallQuery = serde_json::from_value(q).unwrap();
        assert!(q.held.is_none());
        assert!(!serde_json::to_string(&q).unwrap().contains("held"));
    }
}
