//! The alarms of events between apps (card R-6d2; `docs/design-proposals/2026-12-22-app-events.md`,
//! sections 9, 18 and 20).
//!
//! [`super::upkeep::run`] looks once a minute at two things: [`Gauges`], the state of the delivery over all
//! tenants in the store, and [`Counters`], what this process counted in the last [`SPAN`]. Each number over
//! its limit is an [`Alarm`]: one line at the level ERROR whose message begins with `alarm: `, at most once in
//! [`AGAIN`] while it lasts. `deploy/staging/ops/error-log-check.sh` fails on one such line.
//!
//! Every server process does this, so each replica raises an alarm of the store itself.
//!
//! **No alarm names a space, an app, a topic or an event.** An alarm has a number and its limit; what the numbers
//! come from has no field for more.
//!
//! An alarm is for the people who run Ruum. So paused subscriptions and dead letters count by subscription:
//! one broken app, whatever it gets, raises none. All numbers are PROVISIONAL, not measured.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How long the counters are added up before they start again.
pub const SPAN: Duration = Duration::from_secs(600);
/// How often an alarm that lasts is raised again.
pub const AGAIN: Duration = Duration::from_secs(3600);
/// How far back the dead letters of [`Gauges::dead`] go.
pub const DEAD_SPAN: Duration = Duration::from_secs(3600);
/// The looks in a row without an answer of the store before [`Alarm::NoState`].
const BLIND: u32 = 3;

/// The longest that a due subscription waits for its turn. A poll is a second, so this is a delivery that
/// stands still.
pub const MAX_DUE: Duration = Duration::from_secs(900);
/// What all tenants store: half of where the cap of the platform begins.
pub const MAX_STORED: i64 = 1024 * 1024 * 1024;
pub const MAX_PAUSED: u64 = 10;
pub const MAX_DEAD: u64 = 10;
pub const MAX_RAN_OUT: u64 = 10;
pub const MAX_CLAIMS_FAILED: u64 = 5;
pub const MAX_RECORDS_LOST: u64 = 10;

/// The state of the delivery over all tenants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gauges {
    /// How long the subscription that waits longest is due and had no turn. One that is served now, is
    /// paused or whose app is not ready is not due.
    pub oldest_due: Duration,
    pub stored_bytes: i64,
    /// The active subscriptions that are paused after failures.
    pub paused: u64,
    /// The subscriptions that got a dead letter in the last [`DEAD_SPAN`].
    pub dead: u64,
}

/// What a process counts while it delivers.
#[derive(Debug, Default)]
pub struct Counters {
    ran_out: AtomicU64,
    claims_failed: AtomicU64,
    records_lost: AtomicU64,
}

impl Counters {
    /// A lease ran out: its server never said how the delivery ended.
    pub fn lease_ran_out(&self) {
        self.ran_out.fetch_add(1, Relaxed);
    }

    /// A claim failed, or a round did not come to its end in time.
    pub fn claim_failed(&self) {
        self.claims_failed.fetch_add(1, Relaxed);
    }

    /// A record for the log of an app was not written.
    pub fn record_lost(&self) {
        self.records_lost.fetch_add(1, Relaxed);
    }

    /// The leases that ran out, the claims that failed and the records that were lost.
    pub fn counted(&self) -> [u64; 3] {
        [&self.ran_out, &self.claims_failed, &self.records_lost].map(|c| c.load(Relaxed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Alarm {
    OldestDue,
    Stored,
    Paused,
    Dead,
    RanOut,
    ClaimsFailed,
    RecordsLost,
    /// The store did not say how it stands.
    NoState,
}

impl Alarm {
    pub const ALL: [Alarm; 8] = [
        Alarm::OldestDue,
        Alarm::Stored,
        Alarm::Paused,
        Alarm::Dead,
        Alarm::RanOut,
        Alarm::ClaimsFailed,
        Alarm::RecordsLost,
        Alarm::NoState,
    ];
}

/// One alarm with its number and the limit that it passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Raised {
    pub alarm: Alarm,
    pub value: u64,
    pub limit: u64,
}

impl Raised {
    /// Writes the line. Each message is a literal of its own: the check of the logs prints only those.
    pub fn log(&self) {
        let (value, limit) = (self.value, self.limit);
        match self.alarm {
            Alarm::OldestDue => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: due app events wait too long (seconds)")
            }
            Alarm::Stored => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: the stored app events of all spaces take much room (bytes)")
            }
            Alarm::Paused => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: many subscriptions to app events are paused")
            }
            Alarm::Dead => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: many subscriptions got dead letters in the last hour")
            }
            Alarm::RanOut => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: leases of app events ran out")
            }
            Alarm::ClaimsFailed => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: claims of app events fail")
            }
            Alarm::RecordsLost => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: records of app events were lost")
            }
            Alarm::NoState => {
                tracing::error!(target: "ruum::app_events", value, limit, "alarm: the state of app events cannot be read")
            }
        }
    }
}

/// What the looks of one process remember.
#[derive(Debug, Default)]
pub struct Watch {
    /// When the span of the counters began, and what they were.
    span: Option<(Instant, [u64; 3])>,
    raised: Vec<(Alarm, Instant)>,
    blind: u32,
}

impl Watch {
    /// The alarms of one look at `now`. `gauges`: `None` when the store gave no answer.
    pub fn look(
        &mut self,
        gauges: Option<&Gauges>,
        counters: &Counters,
        now: Instant,
    ) -> Vec<Raised> {
        let counted = counters.counted();
        // A process starts at zero, so what it counted before its first look is in the first span.
        let (began, base) = *self.span.get_or_insert((now, [0; 3]));
        let [ran_out, claims, records] =
            std::array::from_fn(|i| counted[i].saturating_sub(base[i]));
        if now.duration_since(began) >= SPAN {
            self.span = Some((now, counted));
        }
        self.blind = if gauges.is_some() { 0 } else { self.blind + 1 };
        let g = gauges.copied().unwrap_or_default();
        let bytes = |n: i64| u64::try_from(n).unwrap_or_default();
        let all = [
            (Alarm::OldestDue, g.oldest_due.as_secs(), MAX_DUE.as_secs()),
            (Alarm::Stored, bytes(g.stored_bytes), bytes(MAX_STORED)),
            (Alarm::Paused, g.paused, MAX_PAUSED),
            (Alarm::Dead, g.dead, MAX_DEAD),
            (Alarm::RanOut, ran_out, MAX_RAN_OUT),
            (Alarm::ClaimsFailed, claims, MAX_CLAIMS_FAILED),
            (Alarm::RecordsLost, records, MAX_RECORDS_LOST),
            (Alarm::NoState, u64::from(self.blind), u64::from(BLIND)),
        ];
        self.raised
            .retain(|(_, at)| now.duration_since(*at) < AGAIN);
        let mut out = Vec::new();
        for (alarm, value, limit) in all {
            if value >= limit && !self.raised.iter().any(|(a, _)| *a == alarm) {
                self.raised.push((alarm, now));
                out.push(Raised {
                    alarm,
                    value,
                    limit,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn names(raised: &[Raised]) -> Vec<Alarm> {
        raised.iter().map(|r| r.alarm).collect()
    }

    #[test]
    fn each_number_raises_its_alarm_at_its_limit_and_not_below() {
        let gauges = |over: i64| Gauges {
            oldest_due: MAX_DUE - Duration::from_secs(1) + Duration::from_secs(over as u64),
            stored_bytes: MAX_STORED - 1 + over,
            paused: MAX_PAUSED - 1 + over as u64,
            dead: MAX_DEAD - 1 + over as u64,
        };
        let c = Counters::default();
        let count = |n: u64, f: fn(&Counters)| (0..n).for_each(|_| f(&c));
        count(MAX_RAN_OUT - 1, Counters::lease_ran_out);
        count(MAX_CLAIMS_FAILED - 1, Counters::claim_failed);
        count(MAX_RECORDS_LOST - 1, Counters::record_lost);
        let (mut w, now) = (Watch::default(), Instant::now());
        assert_eq!(w.look(Some(&gauges(0)), &c, now), []);
        c.lease_ran_out();
        c.claim_failed();
        c.record_lost();
        let raised = w.look(Some(&gauges(1)), &c, now + MINUTE);
        assert_eq!(names(&raised), Alarm::ALL[..7]);
        assert!(raised.iter().all(|r| r.value == r.limit), "{raised:?}");
        for r in raised {
            r.log();
        }
    }

    #[test]
    fn an_alarm_that_lasts_comes_once_an_hour() {
        let g = Gauges {
            paused: 50,
            ..Gauges::default()
        };
        let (mut w, c, now) = (Watch::default(), Counters::default(), Instant::now());
        let looks = (0..=120).map(|m| w.look(Some(&g), &c, now + MINUTE * m).len());
        assert_eq!(looks.sum::<usize>(), 3);
    }

    /// A failure now and then is none, and what one span counted is not in the next.
    #[test]
    fn the_counters_start_again() {
        let (mut w, c, now) = (Watch::default(), Counters::default(), Instant::now());
        for m in 0..600 {
            if m % 3 == 0 {
                c.claim_failed();
            }
            let raised = w.look(Some(&Gauges::default()), &c, now + MINUTE * m);
            assert_eq!(raised, [], "minute {m}");
        }
    }

    #[test]
    fn a_store_that_does_not_answer_raises_an_alarm_and_hides_no_other() {
        let (mut w, c, now) = (Watch::default(), Counters::default(), Instant::now());
        for _ in 0..MAX_RAN_OUT {
            c.lease_ran_out();
        }
        assert_eq!(names(&w.look(None, &c, now)), [Alarm::RanOut]);
        assert_eq!(w.look(None, &c, now + MINUTE), []);
        assert_eq!(w.look(Some(&Gauges::default()), &c, now + MINUTE), []);
        for m in 2..4 {
            assert_eq!(w.look(None, &c, now + MINUTE * m), []);
        }
        assert_eq!(names(&w.look(None, &c, now + MINUTE * 4)), [Alarm::NoState]);
    }

    #[test]
    fn a_quiet_system_raises_none() {
        let (mut w, c, now) = (Watch::default(), Counters::default(), Instant::now());
        for m in 0..300 {
            assert_eq!(w.look(Some(&Gauges::default()), &c, now + MINUTE * m), []);
        }
    }
}
