//! When an instance is replaced because its database password ends (card DB-RENEW; design
//! proposal `docs/design-proposals/2026-12-22-long-running-apps.md`, "Replacement before the
//! password ends").
//!
//! An instance gets its database password in its environment, once, at its start
//! ([`super::AppService::binding_env_for_start`]). A wake from zero keeps the values of the
//! start, and a program cannot be given a new environment. So the
//! [`super::sandboxes::SandboxDirectory`] replaces the instance:
//!
//! - **Asleep:** an instance older than [`RenewalAges::wake`] is not woken. It is stopped and a new
//!   one starts, which costs the visitor what a wake costs.
//! - **Running:** the sweep replaces it at an age between [`RenewalAges::wake`] and that plus
//!   [`RenewalAges::spread`]. The age is fixed for each instance and comes from its ID, so apps
//!   that started together do not all start again together. The old instance stops first (its
//!   requests have the driver's stop time to end), then the new one starts at once; the gateway
//!   holds the requests of that time.
//!
//! The age counts from the time in the instance's ID (UUIDv7). The directory makes the ID before
//! the password is issued, so the password is never older than the age says. An app without a
//! database binding is never replaced.
//!
//! **Clocks.** The clock of the data cluster ends a password; the servers' clocks make the IDs and
//! compare the ages. The hour between the last age and the end of the password covers a
//! difference of up to 45 minutes ([`MAX_CLOCK_LEAD`]) and leaves the rest for the time between two
//! sweeps and for a stop that is tried again. A server that sees an instance of more than that in
//! the future takes its age as unknown and replaces it.
//!
//! **An answer that is missing.** The sweep asks whether an instance holds a password while it is
//! young, and remembers the answer. When a server never heard one, it asks again at each sweep; at
//! the last age ([`RenewalAges::last_due`]) it takes the answer as yes.

use super::store::Environment;
use crate::TenantId;
use crate::ids::NodeId;
use crate::runtime::InstanceId;
use futures::future::BoxFuture;
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// Whether the instances of a deployment (tenant, app, deployment, environment) hold a database
/// password. `None`: not known (a store error).
pub type HoldsPassword = Arc<
    dyn Fn(TenantId, NodeId, Uuid, Environment) -> BoxFuture<'static, Option<bool>> + Send + Sync,
>;

/// The most instances that one sweep replaces: after a time without any sweep all of them can
/// be due at once. Provisional.
pub const MAX_PER_SWEEP: usize = 10;

/// How far ahead of a server's clock the time in an instance's ID may be: less than the hour
/// that a day's password has left at the last age of a replacement.
pub const MAX_CLOCK_LEAD: Duration = Duration::from_secs(45 * 60);

/// The ages at which an instance is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenewalAges {
    /// From this age an instance is not woken any more.
    pub wake: Duration,
    /// A running instance is replaced at most this long after [`Self::wake`].
    pub spread: Duration,
    /// From this age an instance that cannot be stopped gets no request any more: a little
    /// before its password ends.
    pub end: Duration,
}

impl RenewalAges {
    /// The ages for passwords that live for `lifetime`: 20 hours and 3 more for 24 hours, so a
    /// running instance has at least an hour left when it is replaced, and 23 hours 30 minutes as
    /// the end. Provisional.
    pub fn for_lifetime(lifetime: Duration) -> Self {
        Self {
            wake: lifetime * 5 / 6,
            spread: lifetime / 8,
            end: lifetime * 47 / 48,
        }
    }

    /// Whether the instance `id` is too old to be woken at `now`.
    pub fn wake_due(&self, id: InstanceId, now: OffsetDateTime) -> bool {
        age(id, now).is_none_or(|a| a >= self.wake)
    }

    /// Whether the instance `id` is past the last age of a replacement at `now`.
    pub fn last_due(&self, id: InstanceId, now: OffsetDateTime) -> bool {
        age(id, now).is_none_or(|a| a >= self.wake + self.spread)
    }

    /// Whether the password of the instance `id` ends about `now`, or has ended.
    pub fn ended(&self, id: InstanceId, now: OffsetDateTime) -> bool {
        age(id, now).is_none_or(|a| a >= self.end)
    }

    /// Whether the running instance `id` is to be replaced at `now`.
    pub fn run_due(&self, id: InstanceId, now: OffsetDateTime) -> bool {
        // The last bytes of a UUIDv7 are random: a share of the spread for each instance.
        let share = u32::from_be_bytes([
            id.0.as_bytes()[12],
            id.0.as_bytes()[13],
            id.0.as_bytes()[14],
            id.0.as_bytes()[15],
        ]);
        let at = self.wake + self.spread.mul_f64(f64::from(share) / f64::from(u32::MAX));
        age(id, now).is_none_or(|a| a >= at)
    }
}

/// The age of an instance by the time in its ID; zero for one of the near future (another
/// server's clock). `None` for an ID without a time, or more than [`MAX_CLOCK_LEAD`] ahead: its
/// password can be of any age.
fn age(id: InstanceId, now: OffsetDateTime) -> Option<Duration> {
    if id.0.get_version_num() != 7 {
        return None;
    }
    let (secs, nanos) = id.0.get_timestamp()?.to_unix();
    let made = OffsetDateTime::from_unix_timestamp(i64::try_from(secs).ok()?).ok()?
        + Duration::from_nanos(u64::from(nanos));
    match Duration::try_from(now - made) {
        Ok(age) => Some(age),
        Err(_) => (made - now <= MAX_CLOCK_LEAD).then_some(Duration::ZERO),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(at: OffsetDateTime, last: u8) -> InstanceId {
        let ms = (at.unix_timestamp_nanos() / 1_000_000) as u64;
        InstanceId(uuid::Builder::from_unix_timestamp_millis(ms, &[last; 10]).into_uuid())
    }

    #[test]
    fn a_day_gives_twenty_hours_and_three_more() {
        let ages = RenewalAges::for_lifetime(crate::databases::app_roles::MAX_CREDENTIAL_LIFETIME);
        let hour = Duration::from_secs(3600);
        assert_eq!((ages.wake, ages.spread), (hour * 20, hour * 3));
        let now = crate::now();
        let second = Duration::from_secs(1);
        assert!(!ages.wake_due(made(now - hour * 20 + second, 1), now));
        assert!(ages.wake_due(made(now - hour * 20, 1), now));
        // The first and the last share of the spread.
        assert!(ages.run_due(made(now - hour * 20 - second, 0), now));
        assert!(!ages.run_due(made(now - hour * 23 + second, 0xff), now));
        assert!(ages.run_due(made(now - hour * 23, 0xff), now));
        // A clock that is behind, and an ID without a time.
        let lead = MAX_CLOCK_LEAD;
        assert!(!ages.wake_due(made(now + lead - second, 1), now));
        assert!(!ages.run_due(made(now + lead - second, 1), now));
        assert!(ages.wake_due(made(now + lead + second, 1), now));
        assert!(ages.run_due(made(now + lead + second, 1), now));
        // The last age for an unknown answer; with the clock difference, two sweeps and more
        // still fit before the password ends.
        assert!(!ages.last_due(made(now - hour * 23 + second, 1), now));
        assert!(ages.last_due(made(now - hour * 23, 1), now));
        assert!(!ages.ended(made(now - hour * 47 / 2 + second, 1), now));
        assert!(ages.ended(made(now - hour * 47 / 2, 1), now));
        let left = hour * 24 - (ages.wake + ages.spread) - lead;
        assert!(left >= Duration::from_secs(10 * 60), "{left:?}");
        assert!(ages.wake_due(InstanceId(Uuid::nil()), now));
        assert!(ages.run_due(InstanceId(Uuid::nil()), now));
    }

    #[test]
    fn instances_of_one_moment_are_spread() {
        let ages = RenewalAges::for_lifetime(Duration::from_secs(24 * 3600));
        let start = crate::now();
        let ids: Vec<_> = (0..200).map(|_| InstanceId(Uuid::now_v7())).collect();
        let due = |h: f64| {
            let now = start + Duration::from_secs_f64(h * 3600.0);
            ids.iter().filter(|i| ages.run_due(**i, now)).count()
        };
        assert_eq!(due(19.9), 0);
        let half = due(21.5);
        assert!(
            (60..=140).contains(&half),
            "{half} of 200 at half the spread"
        );
        assert_eq!(due(23.01), 200);
    }
}
