//! The activity of open connections (card LR-2; `docs/STEP3.md` "Open connections keep an app
//! awake").
//!
//! The core touches an instance when it routes a request to it, and stops it after its idle time.
//! An app that lives on one WebSocket or one long answer gets no further request, so without this
//! it would sleep under its visitors. The gateway keeps the time of the last data per deployment
//! ([`Activity`]) and reports it to the core ([`crate::Gateway::report_activity`]).
//!
//! - **Bounded.** One item per deployment and [`REPORT_EVERY`], however many connections it has and
//!   however much they move. A [`Meter`] counts nothing in the first [`REPORT_EVERY`] of its
//!   connection: the request that opened it has just touched the app. So ordinary short requests
//!   cost no item and no lock. An entry goes after its last connection ended, once its data is
//!   reported or older than [`MAX_AGE`]; so there are never more of them than open connections and
//!   those that just ended.
//! - **What counts.** Bytes of a request's or an answer's body, and WebSocket data frames
//!   ([`crate::proxy::FrameTracker`]), both ways. Not ping, pong and close frames, and not the
//!   comments and empty lines of server-sent events ([`EventLines`]): heartbeats keep the
//!   connection open and let the app sleep, so a forgotten browser tab does not keep it
//!   awake for ever. A heartbeat that the app itself sends as data looks like data.
//! - **It decides nothing.** The core checks each item against its own records: it keeps only a
//!   running instance of a deployment that serves awake, and starts none.
//!
//! The runtime API needs no such report: an app-to-app call ends within its deadline of 30 s.

use ruum_core::identity::app_sign_in::wire::{ActivityItem, MAX_ACTIVITY_AGE_SECS, UpstreamQuery};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

/// How often the gateway reports: a fifteenth of the idle time of an app (15 minutes).
pub const REPORT_EVERY: Duration = Duration::from_secs(60);
/// Data older than this is not reported any more (the core did not answer for so long).
pub const MAX_AGE: Duration = Duration::from_secs(MAX_ACTIVITY_AGE_SECS);

/// The last data of one deployment, in milliseconds after [`Activity::started`] (at least 1;
/// 0: never).
#[derive(Debug, Default)]
struct Seen {
    last: AtomicU64,
    /// The value of `last` that the core took.
    taken: AtomicU64,
}

/// The deployments whose open connections moved data (see the module docs).
#[derive(Debug)]
pub struct Activity {
    started: Instant,
    every: Duration,
    seen: Mutex<HashMap<UpstreamQuery, Arc<Seen>>>,
}

/// One item that waits for the core, with what [`Activity::taken`] needs.
#[derive(Clone, Debug)]
pub struct Waiting {
    of: UpstreamQuery,
    last: u64,
}

impl Default for Activity {
    fn default() -> Self {
        Self::new(REPORT_EVERY)
    }
}

impl Activity {
    pub fn new(every: Duration) -> Self {
        Self {
            started: Instant::now(),
            every,
            seen: Mutex::default(),
        }
    }

    /// The time between two reports.
    pub fn every(&self) -> Duration {
        self.every
    }

    fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .max(1)
    }

    /// The meter of a connection to the deployment `of` that opens now.
    pub fn meter(self: &Arc<Self>, of: UpstreamQuery) -> Meter {
        Meter {
            activity: self.clone(),
            of,
            opened: Instant::now(),
            seen: OnceLock::new(),
        }
    }

    /// The deployments with data that the core has not taken, in a random order: a report that
    /// the core cannot finish does not always leave out the same ones. Entries that nobody
    /// needs any more go.
    pub fn waiting(&self) -> Vec<Waiting> {
        let oldest = self
            .now()
            .saturating_sub(u64::try_from(MAX_AGE.as_millis()).unwrap_or(u64::MAX));
        let mut out = Vec::new();
        self.seen.lock().expect("activity lock").retain(|of, seen| {
            let last = seen.last.load(Ordering::Relaxed);
            let waits = last > seen.taken.load(Ordering::Relaxed) && last >= oldest;
            if waits {
                out.push(Waiting {
                    of: of.clone(),
                    last,
                });
            }
            // A meter takes its entry and gives it back under this lock, so an entry that only
            // the map holds gets no more data, and `last` above was its newest.
            waits || Arc::strong_count(seen) > 1
        });
        out.sort_by_cached_key(|_| rand::random::<u64>());
        out
    }

    /// The items of a report that is sent now.
    pub fn items(&self, waiting: &[Waiting]) -> Vec<ActivityItem> {
        let now = self.now();
        waiting
            .iter()
            .map(|w| ActivityItem {
                of: w.of.clone(),
                age_secs: now.saturating_sub(w.last) / 1000,
            })
            .collect()
    }

    /// The core took these. Data that came since waits for the next report.
    pub fn taken(&self, done: &[Waiting]) {
        let seen = self.seen.lock().expect("activity lock");
        for w in done {
            if let Some(s) = seen.get(&w.of) {
                s.taken.fetch_max(w.last, Ordering::Relaxed);
            }
        }
    }

    /// The deployments kept now (for tests).
    pub fn tracked(&self) -> usize {
        self.seen.lock().expect("activity lock").len()
    }
}

/// Notes the data of one open connection.
#[derive(Debug)]
pub struct Meter {
    activity: Arc<Activity>,
    of: UpstreamQuery,
    opened: Instant,
    seen: OnceLock<Arc<Seen>>,
}

impl Meter {
    /// Data moved on the connection just now.
    pub fn data(&self) {
        if self.opened.elapsed() < self.activity.every {
            return;
        }
        let seen = self.seen.get_or_init(|| {
            let mut all = self.activity.seen.lock().expect("activity lock");
            all.entry(self.of.clone()).or_default().clone()
        });
        seen.last.fetch_max(self.activity.now(), Ordering::Relaxed);
    }
}

impl Drop for Meter {
    /// Gives the entry back under the lock of the map: [`Activity::waiting`] never drops an entry
    /// whose last data it has not seen.
    fn drop(&mut self) {
        if self.seen.get().is_some() {
            let all = self.activity.seen.lock();
            drop(self.seen.take());
            drop(all);
        }
    }
}

/// Reads a `text/event-stream` body, whose chunks may end anywhere, for lines that are more than a
/// comment (`:` at the start) or empty.
#[derive(Debug, Default)]
pub struct EventLines {
    at: Line,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Line {
    #[default]
    Start,
    Comment,
    Field,
}

impl EventLines {
    /// Whether `chunk` holds a byte of a field line.
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        let mut data = false;
        for b in chunk {
            self.at = match (self.at, b) {
                (_, b'\r' | b'\n') => Line::Start,
                (Line::Start, b':') => Line::Comment,
                (Line::Start, _) => Line::Field,
                (line, _) => line,
            };
            data |= self.at == Line::Field;
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_api::{CoreApi, CoreError, CoreResult};
    use ruum_core::identity::app_sign_in::AppEnv;
    use ruum_core::identity::app_sign_in::wire::{
        AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest,
        GatewayActivityReport, MAX_ACTIVITY_ITEMS, PartnerKeyInfo, PartnerKeyQuery, RedeemRequest,
        RedeemResponse, SessionInfo, SessionRequest,
    };
    use ruum_core::{NodeId, TenantId};

    fn app() -> UpstreamQuery {
        UpstreamQuery {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: uuid::Uuid::now_v7(),
            environment: AppEnv::Live,
        }
    }

    #[test]
    fn only_field_lines_of_an_event_stream_are_data() {
        let mut l = EventLines::default();
        for quiet in [&b": ping\n\n"[..], b"\r\n", b":", b" data: x", b"\n", b""] {
            assert!(!l.feed(quiet), "{quiet:?}");
        }
        for data in [&b"data: 1\n\n"[..], b": c\ndata: 2\n", b"d", b"ata: 3"] {
            assert!(l.feed(data), "{data:?}");
        }
        // The line of the last chunk ends, and a comment begins.
        assert!(!l.feed(b"\r: ping\r"));
        assert!(l.feed(b"id: 4"));
    }

    #[tokio::test(start_paused = true)]
    async fn one_item_per_deployment_and_nothing_for_short_or_quiet_connections() {
        let a = Arc::new(Activity::default());
        let (one, two) = (app(), app());
        // A short request: no entry at all.
        a.meter(one.clone()).data();
        assert_eq!(a.tracked(), 0);
        let meters = [
            a.meter(one.clone()),
            a.meter(one.clone()),
            a.meter(two.clone()),
        ];
        tokio::time::advance(REPORT_EVERY).await;
        assert!(a.waiting().is_empty(), "no data yet");
        meters[0].data();
        meters[1].data();
        tokio::time::advance(Duration::from_secs(5)).await;
        let w = a.waiting();
        assert_eq!(
            a.items(&w),
            vec![ActivityItem {
                of: one.clone(),
                age_secs: 5
            }]
        );
        // Not taken (the core failed): it waits with its age. Data during the report waits too.
        meters[2].data();
        assert_eq!(a.waiting().len(), 2);
        meters[1].data();
        a.taken(&w);
        assert_eq!(a.waiting().len(), 2);
        a.taken(&a.waiting());
        assert!(a.waiting().is_empty());
        // Closed connections leave once their last data is taken.
        assert_eq!(a.tracked(), 2);
        tokio::time::advance(Duration::from_secs(1)).await;
        meters[0].data();
        drop(meters);
        let w = a.waiting();
        assert_eq!((w.len(), a.tracked()), (1, 1));
        a.taken(&w);
        assert!(a.waiting().is_empty());
        assert_eq!(a.tracked(), 0);
    }

    /// A connection that ends while a report is put together keeps its entry until that is done.
    #[tokio::test(start_paused = true)]
    async fn the_last_data_of_a_closing_connection_is_reported() {
        let a = Arc::new(Activity::default());
        let of = app();
        let m = a.meter(of.clone());
        tokio::time::advance(REPORT_EVERY).await;
        m.data();
        a.taken(&a.waiting());
        tokio::time::advance(Duration::from_secs(1)).await;
        let all = a.seen.lock().unwrap();
        m.data();
        let closing = std::thread::spawn(move || drop(m));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(Arc::strong_count(&all[&of]), 2);
        drop(all);
        closing.join().unwrap();
        assert_eq!(a.waiting().len(), 1);
    }

    /// A core that gives these answers to the reports, in order.
    struct Core {
        answers: Mutex<Vec<CoreResult<bool>>>,
        got: Mutex<Vec<Vec<ActivityItem>>>,
    }

    #[async_trait::async_trait]
    impl CoreApi for Core {
        async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
            Ok(None)
        }
        async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
            Ok(None)
        }
        async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
            Ok(None)
        }
        async fn end_session(&self, _: &EndSessionRequest) -> CoreResult<()> {
            Ok(())
        }
        async fn agent(&self, _: &AgentRequest) -> CoreResult<AgentAnswer> {
            Ok(AgentAnswer::Foreign)
        }
        async fn partner_key(&self, _: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
            Ok(None)
        }
        async fn report_activity(&self, r: &GatewayActivityReport) -> CoreResult<bool> {
            self.got.lock().unwrap().push(r.items.clone());
            self.answers.lock().unwrap().remove(0)
        }
    }

    /// A report that fails loses nothing, and one that one part of the items fails is sent again
    /// without holding up the others.
    #[tokio::test(start_paused = true)]
    async fn a_failed_report_loses_nothing() {
        let core = Arc::new(Core {
            answers: Mutex::new(vec![
                Err(CoreError("test".into())),
                Ok(false),
                Ok(true),
                Ok(true),
            ]),
            got: Mutex::default(),
        });
        let gw = crate::Gateway::new(
            crate::Config {
                apps_domain: "ruumapps.localhost".into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            Arc::new(crate::host::MemoryHostLookup::default()),
            core.clone(),
            crate::token::UserTokenSigner::generate("https://ruum.localhost"),
            Arc::new(crate::static_files::NoSiteFiles),
        );
        let meters: Vec<_> = (0..MAX_ACTIVITY_ITEMS + 1)
            .map(|_| gw.activity.meter(app()))
            .collect();
        tokio::time::advance(REPORT_EVERY).await;
        meters.iter().for_each(Meter::data);
        let sizes = || -> Vec<usize> { core.got.lock().unwrap().iter().map(Vec::len).collect() };
        // The core does not answer: the rest is not sent now.
        assert!(gw.report_activity().await.is_err());
        assert_eq!(sizes(), [MAX_ACTIVITY_ITEMS]);
        assert_eq!(gw.activity.waiting().len(), MAX_ACTIVITY_ITEMS + 1);
        // It fails for some of the first report, and takes the second.
        assert_eq!(gw.report_activity().await.unwrap(), 1);
        assert_eq!(gw.activity.waiting().len(), MAX_ACTIVITY_ITEMS);
        assert_eq!(gw.report_activity().await.unwrap(), MAX_ACTIVITY_ITEMS);
        assert!(gw.activity.waiting().is_empty());
        // Nothing to say: the core is not asked.
        assert_eq!(gw.report_activity().await.unwrap(), 0);
        assert_eq!(sizes().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn old_data_is_not_reported() {
        let a = Arc::new(Activity::default());
        let m = a.meter(app());
        tokio::time::advance(REPORT_EVERY).await;
        m.data();
        tokio::time::advance(MAX_AGE).await;
        assert_eq!(a.items(&a.waiting())[0].age_secs, MAX_ACTIVITY_AGE_SECS);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(a.waiting().is_empty());
        // The open connection keeps its entry, and its next data is reported.
        assert_eq!(a.tracked(), 1);
        m.data();
        assert_eq!(a.waiting().len(), 1);
        // The core never answers: the entry goes with the age of its data.
        drop(m);
        tokio::time::advance(MAX_AGE + Duration::from_secs(1)).await;
        assert!(a.waiting().is_empty());
        assert_eq!(a.tracked(), 0);
    }
}
