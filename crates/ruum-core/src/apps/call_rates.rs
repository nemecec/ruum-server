//! The rate limit of app-to-app API calls (card B-3b, review of the B-3b branch, required
//! change 2; design 9.10 "rate limits" of the internal gateway).
//!
//! Every app-to-app call costs the core one uncached check: store reads, up to 50 SpiceDB
//! checks and one telemetry row. So the core counts the checks of each calling principal
//! (`app:<principal>` of one tenant) in a fixed one-minute window, in this process, before any
//! of that work:
//!
//! - `POST /internal/runtime/v1/call` (the internal gateway, each request);
//! - `POST /internal/runtime/v1/binding-token` (`issueBindingToken`);
//! - `POST /internal/gateway/v1/app-binding` (each request of an `app_binding` token at the app
//!   gateway; a WebSocket recheck does not count).
//!
//! Over the limit the answer is `rate_limited` with the seconds until the window ends; the edge
//! answers `429` with `Retry-After`. The limit is per core process: with several replicas a
//! caller gets at most the limit times the replicas.
//!
//! The default ([`DEFAULT_CALLS_PER_MINUTE`]) is not measured: it is a provisional bound, to be
//! replaced by a measured limit chosen with the person (a backlog row of run 32).
//!
//! A held call (card INT-COLD) counts once: the later questions of the call carry a held-call
//! mark that every replica checks ([`held`], card LIMITS-3, backlog T-312).

pub mod held;

use crate::TenantId;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The checks of one calling principal per minute in one core process (provisional, not
/// measured; see the module docs).
pub const DEFAULT_CALLS_PER_MINUTE: u32 = 1200;

/// The window of the count.
pub const WINDOW: Duration = Duration::from_secs(60);

/// The callers with a live window that the limiter holds at most. A caller without a slot
/// waits until the oldest window ends (fail closed; never resets a live counter).
pub const MAX_CALLERS: usize = 65_536;

struct Window {
    start: Instant,
    count: u32,
}

/// Fixed one-minute window per `(tenant, principal)` (see the module docs).
pub struct AppCallLimiter {
    limit: AtomicU32,
    windows: Mutex<HashMap<(TenantId, Uuid), Window>>,
    /// The held-call marks that this process took (card LIMITS-3).
    held: held::HeldCalls,
}

impl Default for AppCallLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_CALLS_PER_MINUTE)
    }
}

impl AppCallLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self {
            limit: AtomicU32::new(per_minute),
            windows: Mutex::new(HashMap::new()),
            held: held::HeldCalls::new(),
        }
    }

    /// The held-call marks that this process took ([`held`]).
    pub fn held(&self) -> &held::HeldCalls {
        &self.held
    }

    /// The checks per minute of one caller.
    pub fn limit(&self) -> u32 {
        self.limit.load(Ordering::Relaxed)
    }

    /// Sets the checks per minute of one caller (the server's setting; tests).
    pub fn set_limit(&self, per_minute: u32) {
        self.limit.store(per_minute, Ordering::Relaxed);
    }

    /// Counts one check of `principal` in `tenant`. `None` when allowed; `Some(seconds)` until
    /// the window ends when over the limit.
    pub fn hit(&self, tenant: TenantId, principal: Uuid) -> Option<u64> {
        self.hit_at(tenant, principal, Instant::now())
    }

    /// [`Self::hit`] at a given instant (unit tests).
    pub fn hit_at(&self, tenant: TenantId, principal: Uuid, now: Instant) -> Option<u64> {
        let limit = self.limit();
        if limit == 0 {
            return Some(WINDOW.as_secs());
        }
        let key = (tenant, principal);
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() >= MAX_CALLERS && !w.contains_key(&key) {
            w.retain(|_, x| now.duration_since(x.start) < WINDOW);
            if w.len() >= MAX_CALLERS {
                let oldest = w.values().map(|x| x.start).min().unwrap_or(now);
                let left = WINDOW.saturating_sub(now.duration_since(oldest));
                return Some(left.as_secs().max(1));
            }
        }
        let x = w.entry(key).or_insert(Window {
            start: now,
            count: 0,
        });
        if now.duration_since(x.start) >= WINDOW {
            *x = Window {
                start: now,
                count: 0,
            };
        }
        if x.count >= limit {
            let left = WINDOW.saturating_sub(now.duration_since(x.start));
            return Some(left.as_secs().max(1));
        }
        x.count += 1;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_per_caller_and_window() {
        let l = AppCallLimiter::new(2);
        let t = TenantId(Uuid::now_v7());
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let now = Instant::now();
        assert_eq!(l.hit_at(t, a, now), None);
        assert_eq!(l.hit_at(t, a, now), None);
        assert_eq!(l.hit_at(t, a, now), Some(60));
        // Another caller, and the same principal ID in another tenant, have their own window.
        assert_eq!(l.hit_at(t, b, now), None);
        assert_eq!(l.hit_at(TenantId(Uuid::now_v7()), a, now), None);
        assert_eq!(
            l.hit_at(t, a, now + Duration::from_secs(45)),
            Some(15),
            "the retry is the rest of the window"
        );
        assert_eq!(l.hit_at(t, a, now + WINDOW), None, "a new window");
    }

    #[test]
    fn zero_refuses_everything() {
        let l = AppCallLimiter::new(0);
        assert_eq!(
            l.hit(TenantId(Uuid::now_v7()), Uuid::now_v7()),
            Some(WINDOW.as_secs())
        );
    }
}
