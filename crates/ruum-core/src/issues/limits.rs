//! The rate limit of filing (`createIssue`, decision 0006 open question 7): per principal, a
//! fixed window of one minute and one of one hour.
//!
//! The counters are **per process** (as the rate limits of `ruum-api/src/limits.rs` and the
//! telemetry read budget). With `n` server replicas a principal can file up to `n` times the
//! limits; the defaults are sized so that two replicas stay sane (20 a minute, 120 an hour per
//! principal at most). Moving them to shared counters is a later card.

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::TenantId;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The limits of one principal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilingLimits {
    pub per_minute: u32,
    pub per_hour: u32,
}

impl Default for FilingLimits {
    fn default() -> Self {
        FilingLimits {
            per_minute: 10,
            per_hour: 60,
        }
    }
}

#[derive(Clone, Copy)]
struct Window {
    start: Instant,
    count: u32,
}

impl Window {
    fn roll(&mut self, now: Instant, len: Duration) {
        if now.duration_since(self.start) >= len {
            *self = Window {
                start: now,
                count: 0,
            };
        }
    }

    fn left(&self, now: Instant, len: Duration) -> u64 {
        len.saturating_sub(now.duration_since(self.start))
            .as_secs()
            .max(1)
    }
}

/// When the table holds this many principals, the idle ones are dropped.
const PRUNE_AT: usize = 100_000;

/// The counters; see the module docs.
pub struct FilingLimiter {
    limits: FilingLimits,
    windows: Mutex<HashMap<(TenantId, Uuid), (Window, Window)>>,
}

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

impl FilingLimiter {
    pub fn new(limits: FilingLimits) -> Self {
        Self {
            limits,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Counts one filing of `principal` (the actor's ID) in `tenant`, or refuses it with `429
    /// rate_limited` and `Retry-After`.
    pub fn hit(&self, tenant: TenantId, principal: Uuid) -> Result<()> {
        self.hit_at(tenant, principal, Instant::now())
    }

    fn hit_at(&self, tenant: TenantId, principal: Uuid, now: Instant) -> Result<()> {
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() >= PRUNE_AT {
            w.retain(|_, (_, h)| now.duration_since(h.start) < HOUR);
        }
        let fresh = Window {
            start: now,
            count: 0,
        };
        let (m, h) = w.entry((tenant, principal)).or_insert((fresh, fresh));
        m.roll(now, MINUTE);
        h.roll(now, HOUR);
        if m.count >= self.limits.per_minute {
            return Err(limited("in a minute", m.left(now, MINUTE)));
        }
        if h.count >= self.limits.per_hour {
            return Err(limited("in an hour", h.left(now, HOUR)));
        }
        m.count += 1;
        h.count += 1;
        Ok(())
    }
}

fn limited(what: &str, retry: u64) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::RateLimited,
            format!("too many issues filed by this caller {what}"),
        )
        .with_hint("wait and try again")
        .with_retry_after(retry),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_minute_and_the_hour_are_counted_per_principal() {
        let l = FilingLimiter::new(FilingLimits {
            per_minute: 2,
            per_hour: 3,
        });
        let (t, a, b) = (TenantId::new(), Uuid::now_v7(), Uuid::now_v7());
        let start = Instant::now();
        assert!(l.hit_at(t, a, start).is_ok());
        assert!(l.hit_at(t, a, start).is_ok());
        let e = l.hit_at(t, a, start).unwrap_err();
        assert_eq!(e.http_status(), 429);
        // Another principal has its own counters.
        assert!(l.hit_at(t, b, start).is_ok());
        // After the minute the hour still counts.
        let later = start + Duration::from_secs(61);
        assert!(l.hit_at(t, a, later).is_ok());
        assert_eq!(l.hit_at(t, a, later).unwrap_err().http_status(), 429);
        assert!(l.hit_at(t, a, start + HOUR + MINUTE).is_ok());
    }
}
