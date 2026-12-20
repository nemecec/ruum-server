//! Held-call marks (card LIMITS-3, backlog T-312).
//!
//! The internal gateway holds an app-to-app call while the called app wakes (card INT-COLD):
//! while the core's `POST /call` answers `starting`, the runtime API asks again after a pause.
//! Before this card each question counted one check of the caller's rate
//! ([`super::AppCallLimiter`]), so 16 held calls of one caller during a long wake could use up
//! the caller's rate, and its other calls got `429`.
//!
//! Now the first question of a call counts as before, and the core's `starting` answer carries
//! a **held-call mark**. The runtime API sends it with the next question of the same call. A
//! question with a mark that a core made with the caller's key, for the same caller (tenant,
//! app, principal, deployment), binding and API, within the life of the call's first check
//! ([`HELD_CALL_MARK_LIFE`]), that this core process did not take before and that is not past
//! [`MAX_HELD_QUESTIONS`], does not count against the rate again. Every other question counts.
//!
//! - **Every replica** (Kimi review of LIMITS-3, round 3, finding 2): the MAC key is derived
//!   from the tenant's key and the caller app ([`mark_key`]), so each core replica checks the
//!   marks of the others. The runtime API's connections to the core do not keep one call on
//!   one replica, and a mark that another replica made does not count again.
//! - **One use per process, a fixed chain** (Kimi review of LIMITS-3, round 1, finding 2): a
//!   first mark has a random nonce. A `starting` answer to a question with a mark gives the
//!   next mark of the chain: the next question number, the same end of life and a nonce
//!   derived from the last one with the key ([`HeldCalls::next`]), so every replica gives the
//!   same next mark. Each process keeps the nonces it took until their life ends, and a mark
//!   that it took before counts. So one counted check gives at most [`MAX_HELD_QUESTIONS`]
//!   uncounted questions in each replica (the replicas times that in all), within its life,
//!   and only while the answers are `starting` (an `allowed` answer gives no mark). The rate
//!   windows are per process too ([`super`]): with several replicas a caller gets at most the
//!   limit times the replicas.
//! - **Bounded memory**: at most [`MAX_HELD_MARKS`] nonces per process; when that many live
//!   ones are kept, a mark counts (fail closed).
//!
//! A mark is `base64url(version || expires || question || nonce || mac)`: version 1, the end of
//! the life in Unix milliseconds (8 bytes, big endian), the question number (1 byte), the nonce
//! (16 bytes) and a keyed BLAKE3 MAC (32 bytes) over the bound values and the rest, compared in
//! constant time.

use crate::apps::runtime_api::sealing_key;
use crate::apps::runtime_api::wire::Caller;
use crate::ids::NodeId;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// How long the marks of a call are valid after its first check: the longest call deadline of
/// the runtime API (30 s, `ruum_runtime_api::internal::MAX_CALL_DEADLINE`) and a margin for
/// the last question in flight.
pub const HELD_CALL_MARK_LIFE: Duration = Duration::from_secs(35);

/// The most uncounted questions after one counted check. The runtime API pauses at least
/// 100 ms, doubling to 1 s, and the core waits up to 4 s for a wake before it answers
/// `starting`, so a held call asks about 8 to 30 times in 30 s.
pub const MAX_HELD_QUESTIONS: u8 = 40;

/// The most nonces of used marks that one process keeps (each until its mark's life ends).
pub const MAX_HELD_MARKS: usize = 65_536;

/// How far another replica's clock may be ahead: a mark whose end is further away than its
/// life and this is not valid.
pub const CLOCK_SKEW: Duration = Duration::from_secs(5);

const VERSION: u8 = 1;
const LEN: usize = 1 + 8 + 1 + 16 + 32;
/// A mark is 78 characters; anything longer is not one (and is not decoded).
const MAX_TEXT: usize = 96;

/// A held-call mark on the wire between the core and the runtime API. Never printed by
/// `Debug`: it lets one question pass the rate.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HeldCallMark(pub String);

impl std::fmt::Debug for HeldCallMark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldCallMark([redacted])")
    }
}

/// What a mark is bound to: the first check of one call.
#[derive(Clone, Copy)]
pub struct Bound<'a> {
    pub caller: &'a Caller,
    pub binding: &'a str,
    pub api: &'a str,
}

/// A mark that [`HeldCalls::take`] accepted: the chain it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taken {
    expires_ms: u64,
    question: u8,
    nonce: [u8; 16],
}

/// The MAC key of the held-call marks of `app` in a tenant with the key `tenant_key`: the same
/// on every core replica.
pub fn mark_key(tenant_key: &[u8; 32], app: NodeId) -> [u8; 32] {
    sealing_key(tenant_key, app, "held-call")
}

/// The nonces of the marks that one core process took.
pub struct HeldCalls {
    used: Mutex<HashMap<[u8; 16], u64>>,
}

impl Default for HeldCalls {
    fn default() -> Self {
        Self::new()
    }
}

fn now_ms(now: time::OffsetDateTime) -> u64 {
    u64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap_or(0)
}

fn mac(key: &[u8; 32], b: &Bound<'_>, expires_ms: u64, question: u8, nonce: &[u8; 16]) -> [u8; 32] {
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
    h.update(&[question]);
    h.update(nonce);
    *h.finalize().as_bytes()
}

/// The nonce of the mark after the one with `nonce`: derived with the key, so every replica
/// gives the same next mark, and a chain is one fixed list of marks.
fn next_nonce(key: &[u8; 32], nonce: &[u8; 16]) -> [u8; 16] {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(b"ruum held call next nonce v1");
    h.update(nonce);
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

fn make(
    key: &[u8; 32],
    b: &Bound<'_>,
    expires_ms: u64,
    question: u8,
    nonce: [u8; 16],
) -> HeldCallMark {
    let mut raw = Vec::with_capacity(LEN);
    raw.push(VERSION);
    raw.extend_from_slice(&expires_ms.to_be_bytes());
    raw.push(question);
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&mac(key, b, expires_ms, question, &nonce));
    HeldCallMark(URL_SAFE_NO_PAD.encode(raw))
}

impl HeldCalls {
    pub fn new() -> Self {
        Self {
            used: Mutex::new(HashMap::new()),
        }
    }

    /// The mark for the `starting` answer to a counted question (the first check of a call)
    /// at `now`.
    pub fn first(&self, key: &[u8; 32], b: &Bound<'_>, now: time::OffsetDateTime) -> HeldCallMark {
        let expires = now_ms(now).saturating_add(HELD_CALL_MARK_LIFE.as_millis() as u64);
        make(key, b, expires, 0, rand::random())
    }

    /// The mark for the `starting` answer to a question whose mark [`Self::take`] accepted: the
    /// next of the chain, with the same end of life and a nonce derived from the taken one (the
    /// same on every replica). `None` past [`MAX_HELD_QUESTIONS`] (the next question counts).
    pub fn next(&self, key: &[u8; 32], b: &Bound<'_>, taken: Taken) -> Option<HeldCallMark> {
        let question = taken.question.checked_add(1)?;
        (question < MAX_HELD_QUESTIONS).then(|| {
            make(
                key,
                b,
                taken.expires_ms,
                question,
                next_nonce(key, &taken.nonce),
            )
        })
    }

    /// Takes `mark` for a question of the call `b` at `now`: `Some` when a core made it with
    /// `key` for `b`, its life has not ended, its question number is under
    /// [`MAX_HELD_QUESTIONS`] and this process did not take it before (it cannot be taken here
    /// again). `None` otherwise: the question counts.
    pub fn take(
        &self,
        key: &[u8; 32],
        b: &Bound<'_>,
        mark: &HeldCallMark,
        now: time::OffsetDateTime,
    ) -> Option<Taken> {
        if mark.0.len() > MAX_TEXT {
            return None;
        }
        let raw = URL_SAFE_NO_PAD.decode(mark.0.as_bytes()).ok()?;
        if raw.len() != LEN || raw[0] != VERSION {
            return None;
        }
        let expires_ms = u64::from_be_bytes(raw[1..9].try_into().ok()?);
        let question = raw[9];
        let nonce: [u8; 16] = raw[10..26].try_into().ok()?;
        let got: [u8; 32] = raw[26..].try_into().ok()?;
        let now = now_ms(now);
        let longest = (HELD_CALL_MARK_LIFE + CLOCK_SKEW).as_millis() as u64;
        if expires_ms <= now || expires_ms > now.saturating_add(longest) {
            return None;
        }
        if question >= MAX_HELD_QUESTIONS {
            return None;
        }
        if blake3::Hash::from(got) != blake3::Hash::from(mac(key, b, expires_ms, question, &nonce))
        {
            return None;
        }
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        if used.len() >= MAX_HELD_MARKS {
            used.retain(|_, end| *end > now);
            if used.len() >= MAX_HELD_MARKS {
                return None;
            }
        }
        if used.insert(nonce, expires_ms).is_some() {
            return None;
        }
        Some(Taken {
            expires_ms,
            question,
            nonce,
        })
    }

    /// How many nonces the process keeps (tests).
    #[cfg(test)]
    fn kept(&self) -> usize {
        self.used.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::app_sign_in::AppEnv;
    use crate::ids::{NodeId, TenantId};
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

    /// The mark key of the tests' caller (in the core: [`mark_key`] of the tenant key).
    const K: [u8; 32] = [7; 32];

    #[test]
    fn a_mark_holds_once_for_its_call_and_only_for_its_life() {
        let held = HeldCalls::new();
        let c = caller();
        let b = Bound {
            caller: &c,
            binding: "orders",
            api: "api",
        };
        let t0 = time::OffsetDateTime::now_utc();
        // Another binding, API, principal, deployment, app or tenant, another key: not valid,
        // and not used up by the attempts.
        let m = held.first(&K, &b, t0);
        for (binding, api) in [("other", "api"), ("orders", "other"), ("orders\0", "api")] {
            let o = Bound {
                caller: &c,
                binding,
                api,
            };
            assert!(held.take(&K, &o, &m, t0).is_none(), "{binding} {api}");
        }
        for change in 0..4 {
            let mut o = c.clone();
            match change {
                0 => o.principal = Uuid::now_v7(),
                1 => o.deployment_id = Uuid::now_v7(),
                2 => o.app_id = NodeId(Uuid::now_v7()),
                _ => o.tenant_id = TenantId(Uuid::now_v7()),
            }
            assert!(held.take(&K, &Bound { caller: &o, ..b }, &m, t0).is_none());
        }
        assert!(held.take(&[8; 32], &b, &m, t0).is_none(), "another key");
        assert!(
            held.take(&K, &b, &m, t0 + HELD_CALL_MARK_LIFE).is_none(),
            "past its life"
        );
        // Taken once; a second use counts.
        let taken = held.take(&K, &b, &m, t0 + Duration::from_secs(1)).unwrap();
        assert!(held.take(&K, &b, &m, t0 + Duration::from_secs(2)).is_none());
        // The chain: each next mark once, the same end of life, at most MAX_HELD_QUESTIONS.
        let mut last = taken;
        let mut count = 1;
        while let Some(n) = held.next(&K, &b, last) {
            last = held.take(&K, &b, &n, t0 + Duration::from_secs(3)).unwrap();
            assert!(held.take(&K, &b, &n, t0 + Duration::from_secs(3)).is_none());
            count += 1;
        }
        assert_eq!(count, usize::from(MAX_HELD_QUESTIONS));
        assert!(
            held.take(
                &K,
                &b,
                &held.first(&K, &b, t0),
                t0 + HELD_CALL_MARK_LIFE - Duration::from_millis(1)
            )
            .is_some(),
            "a new first mark starts a new chain"
        );
        let n = held.next(&K, &b, taken);
        assert!(n.is_some_and(|n| held.take(&K, &b, &n, t0 + HELD_CALL_MARK_LIFE).is_none()));
        // Changed bytes, garbage and a long value: not valid.
        for at in [1, 9, 12, 40] {
            let m = held.first(&K, &b, t0);
            let mut raw = URL_SAFE_NO_PAD.decode(m.0.as_bytes()).unwrap();
            raw[at] ^= 1;
            let changed = HeldCallMark(URL_SAFE_NO_PAD.encode(&raw));
            assert!(held.take(&K, &b, &changed, t0).is_none(), "byte {at}");
            assert!(
                held.take(&K, &b, &m, t0).is_some(),
                "the unchanged mark, byte {at}"
            );
        }
        assert!(
            held.take(&K, &b, &HeldCallMark("not a mark".into()), t0)
                .is_none()
        );
        assert!(
            held.take(&K, &b, &HeldCallMark("A".repeat(200)), t0)
                .is_none()
        );
        // A mark whose life is longer than allowed (a clock far ahead) is not valid; a clock a
        // little ahead (another replica) is.
        let ahead = held.first(&K, &b, t0 + Duration::from_secs(60));
        assert!(held.take(&K, &b, &ahead, t0).is_none());
        let skew = held.first(&K, &b, t0 + CLOCK_SKEW - Duration::from_millis(1));
        assert!(held.take(&K, &b, &skew, t0).is_some());
        assert!(mark_key(&[1; 32], c.app_id) != mark_key(&[2; 32], c.app_id));
        assert!(mark_key(&[1; 32], c.app_id) != mark_key(&[1; 32], NodeId(Uuid::now_v7())));
        assert_eq!(format!("{m:?}"), "HeldCallMark([redacted])");
    }

    #[test]
    fn the_used_marks_are_bounded_and_fail_closed() {
        let held = HeldCalls::new();
        let c = caller();
        let b = Bound {
            caller: &c,
            binding: "orders",
            api: "api",
        };
        let t0 = time::OffsetDateTime::now_utc();
        {
            let mut used = held.used.lock().unwrap();
            let end = now_ms(t0) + 10_000;
            for i in 0..MAX_HELD_MARKS {
                let mut n = [0u8; 16];
                n[..8].copy_from_slice(&(i as u64).to_be_bytes());
                used.insert(n, end);
            }
        }
        assert!(
            held.take(&K, &b, &held.first(&K, &b, t0), t0).is_none(),
            "full: counts"
        );
        // Once those end, a mark is taken again.
        let later = t0 + Duration::from_secs(11);
        assert!(
            held.take(&K, &b, &held.first(&K, &b, later), later)
                .is_some()
        );
        assert_eq!(held.kept(), 1);
    }

    /// Two core replicas with the same key (Kimi review of LIMITS-3, round 3, finding 2): the
    /// questions of one call may reach either; a chain goes on across them, both give the same
    /// next mark, and each takes each mark of the chain once, so one counted check gives at
    /// most `MAX_HELD_QUESTIONS` uncounted questions per replica.
    #[test]
    fn a_chain_goes_on_across_replicas_and_is_bounded_per_replica() {
        let (a, r) = (HeldCalls::new(), HeldCalls::new());
        let c = caller();
        let b = Bound {
            caller: &c,
            binding: "orders",
            api: "api",
        };
        let t0 = time::OffsetDateTime::now_utc();
        // An honest call that alternates replicas: every question passes.
        let mut mark = a.first(&K, &b, t0);
        let mut chain = vec![mark.clone()];
        for q in 1..usize::from(MAX_HELD_QUESTIONS) {
            let (this, other) = if q % 2 == 1 { (&r, &a) } else { (&a, &r) };
            let taken = this.take(&K, &b, &mark, t0).expect("an honest question");
            let next = this.next(&K, &b, taken).unwrap();
            // The other replica gives the same next mark for the same taken mark.
            let again = other.take(&K, &b, &mark, t0).expect("not taken there yet");
            assert!(
                other.next(&K, &b, again) == Some(next.clone()),
                "question {q}"
            );
            mark = next;
            chain.push(mark.clone());
        }
        let last = r.take(&K, &b, &mark, t0).unwrap();
        assert!(r.next(&K, &b, last).is_none(), "the end of the chain");
        // Every mark of the chain was taken once on each replica: no more there.
        let mut uncounted = 0;
        for m in &chain {
            for p in [&a, &r] {
                if p.take(&K, &b, m, t0).is_some() {
                    uncounted += 1;
                }
            }
        }
        assert_eq!(uncounted, 1, "only the last mark on replica a was left");
        assert_eq!(a.kept() + r.kept(), 2 * usize::from(MAX_HELD_QUESTIONS));
    }

    /// The wire change is additive: a runtime API of the earlier release (a unit `starting`)
    /// reads the new answer, this release reads the earlier answer and the earlier question.
    #[test]
    fn the_mark_is_additive_on_the_wire() {
        use crate::apps::runtime_api::wire::{ApiCallAnswer, ApiCallQuery};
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
