//! The delivery of events to the subscribing apps (card R-6c; design 9.10, decision 0011-4): the loop, and
//! the request to the app.
//!
//! The core decides what is due and who may get it, and holds the leases
//! (`ruum_core::apps::events::delivery`, whose module docs have the rules); this side only calls the app.
//! Every replica runs a [`Deliverer`]. It asks the core for due deliveries every [`POLL`], and at once when
//! the core said that more is due. Each delivery goes on in a task of its own:
//!
//! 1. `start` at the core, again while the app wakes, for at most [`delivery::WAKE_LIMIT`]. The answer has the
//!    path, the body and the `Ruum-User` (`actor: event`), signed by the core.
//! 2. `POST <path>` to the app with the headers of an internal gateway call (`Ruum-User`, `Ruum-Request-Id`
//!    and `traceparent`), the content type and no other. No redirect is followed, no proxy of the environment
//!    is used, and no connection is kept. Only a try that did not connect is repeated here (nothing was sent),
//!    for at most [`delivery::CONNECT_LIMIT`]. Right before every try it asks the core for the `address` and
//!    never uses one twice, as the job scheduler ([`crate::scheduler`]) and for the same reason.
//! 3. At most [`MAX_ANSWER_BYTES`] of the answer are read and thrown away, in at most
//!    [`delivery::ANSWER_LIMIT`].
//! 4. `done` at the core. When it does not get through, the lease runs out and the event is sent again: an app
//!    gets each event at least once.
//!
//! The places of a replica ([`PLACES`]) are for all tenants; the core gives one tenant only a few at a time, so
//! slow apps of one tenant leave places for the others. A quarter of the places is only for spaces that hold no
//! delivery ([`Settings::reserved`]; card R-6d2): so many busy spaces together do not hold up a quiet one.
//!
//! **After the signal to stop** ([`StopSignal`]) it claims nothing, gives back what it did not start, and ends
//! what it started.
//!
//! It talks to the core with the credential of the job scheduler. No log line has the content, the token or
//! the address. All numbers are PROVISIONAL, not measured.

use crate::RuntimeApi;
use crate::core_api::{CORE_TIMEOUT, CoreResult};
use crate::internal::{WAKE_RETRY_FIRST, WAKE_RETRY_MAX};
use crate::scheduler::{CONNECT_TIMEOUT, HttpJobCore};
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue};
use futures::StreamExt;
use ruum_core::apps::events::delivery::wire::{
    ADDRESS, AddressAnswer, AddressQuery, CLAIM, ClaimAnswer, ClaimQuery, DONE, DeliveryDone,
    DeliveryEnd, DeliveryRef, DoneAnswer, EventRequest, NotCalled, START, StartAnswer,
};
use ruum_core::apps::events::delivery::{self, MAX_CLAIM};
use ruum_core::apps::jobs::in_a_task;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, Semaphore, watch};
use tokio::time::Instant;

/// How often a replica asks for due deliveries.
pub const POLL: Duration = Duration::from_secs(1);
/// The shortest time between two claims of a replica: a claim reads the queues of all tenants.
pub const CLAIM_PAUSE: Duration = Duration::from_millis(50);
/// The deliveries of one replica at a time, of all tenants: 32 busy tenants.
pub const PLACES: usize = 128;
/// The most bytes of an app's answer that are read; the rest is not waited for.
pub const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// How often `done` is sent before the lease is left to run out.
const DONE_TRIES: u32 = 4;
/// How long the core may take to answer `claim`, `start` and `address`. A claim stops itself after 3 s.
const ASK_TIMEOUT: Duration = CORE_TIMEOUT.saturating_mul(2);

/// Says that the process stops. The sender must live as long as the loop.
#[derive(Clone)]
pub struct StopSignal(watch::Receiver<bool>);

impl StopSignal {
    /// The signal, and what gives it: `send(true)`.
    pub fn new() -> (watch::Sender<bool>, Self) {
        let (tx, rx) = watch::channel(false);
        (tx, Self(rx))
    }

    pub fn is_stopped(&self) -> bool {
        *self.0.borrow()
    }

    /// Waits for the signal; for ever when nobody can give it any more.
    pub async fn stopped(&self) {
        if self.0.clone().wait_for(|s| *s).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The core's routes of the delivery.
#[async_trait]
pub trait EventCore: Send + Sync {
    async fn claim(&self, q: &ClaimQuery) -> CoreResult<Vec<DeliveryRef>>;
    async fn start(&self, r: &DeliveryRef) -> CoreResult<StartAnswer>;
    async fn address(&self, q: &AddressQuery) -> CoreResult<AddressAnswer>;
    async fn done(&self, d: &DeliveryDone) -> CoreResult<DoneAnswer>;
}

/// Over the core's internal listener, as the job scheduler and with its credential.
#[async_trait]
impl EventCore for HttpJobCore {
    async fn claim(&self, q: &ClaimQuery) -> CoreResult<Vec<DeliveryRef>> {
        let a: ClaimAnswer = self.post(CLAIM, ASK_TIMEOUT, q).await?;
        Ok(a.deliveries)
    }
    async fn start(&self, r: &DeliveryRef) -> CoreResult<StartAnswer> {
        self.post(START, ASK_TIMEOUT, r).await
    }
    async fn address(&self, q: &AddressQuery) -> CoreResult<AddressAnswer> {
        self.post(ADDRESS, ASK_TIMEOUT, q).await
    }
    async fn done(&self, d: &DeliveryDone) -> CoreResult<DoneAnswer> {
        self.post(DONE, CORE_TIMEOUT, d).await
    }
}

/// The settings of a [`Deliverer`]; tests set them shorter.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub poll: Duration,
    pub places: usize,
    pub wake_limit: Duration,
    pub connect_limit: Duration,
    pub answer_limit: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            poll: POLL,
            places: PLACES,
            wake_limit: delivery::WAKE_LIMIT,
            connect_limit: delivery::CONNECT_LIMIT,
            answer_limit: delivery::ANSWER_LIMIT,
        }
    }
}

impl Settings {
    /// The places that only spaces without a delivery get.
    pub fn reserved(&self) -> usize {
        self.places / 4
    }
}

/// The delivery of one replica.
pub struct Deliverer {
    rt: Arc<RuntimeApi>,
    core: Arc<dyn EventCore>,
    settings: Settings,
    stop: StopSignal,
    http: reqwest::Client,
    free: Arc<Semaphore>,
    /// More is due: claim at once.
    more: Notify,
}

impl Deliverer {
    pub fn new(
        rt: Arc<RuntimeApi>,
        core: Arc<dyn EventCore>,
        settings: Settings,
        stop: StopSignal,
    ) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(0)
            .build()
            .expect("the HTTP client of the events builds");
        Arc::new(Self {
            rt,
            core,
            settings,
            stop,
            http,
            free: Arc::new(Semaphore::new(settings.places)),
            more: Notify::new(),
        })
    }

    /// Asks for due deliveries until the signal to stop.
    pub async fn run(self: Arc<Self>) {
        while !self.stop.is_stopped() {
            let me = self.clone();
            let round = in_a_task("the delivery of events", async move { me.round().await });
            if let Some(Err(e)) = round.await {
                tracing::warn!(target: "ruum::app_events", error = %e, "no due events from the core");
            }
            tokio::select! {
                () = self.stop.stopped() => {}
                () = async {
                    tokio::time::sleep(CLAIM_PAUSE.min(self.settings.poll)).await;
                    let _ = tokio::time::timeout(self.settings.poll, self.more.notified()).await;
                } => {}
            }
        }
    }

    /// Waits until no claim and no delivery goes on. After the signal to stop none begins any more: a round
    /// takes its places first and then looks at the signal.
    pub async fn idle(&self) {
        let all = u32::try_from(self.settings.places).unwrap_or(u32::MAX);
        let _ = self.free.acquire_many(all).await;
    }

    /// One round: claims due deliveries and starts a task for each. The tasks (for tests).
    pub async fn round(self: &Arc<Self>) -> CoreResult<Vec<tokio::task::JoinHandle<()>>> {
        let free = self.free.available_permits();
        // With only reserved places left, the core gives one delivery to each space that holds none.
        let ordinary = free.saturating_sub(self.settings.reserved());
        let idle_spaces = ordinary == 0;
        let usable = if idle_spaces { free } else { ordinary };
        let limit = u32::try_from(usable).unwrap_or(MAX_CLAIM).min(MAX_CLAIM);
        let query = ClaimQuery { limit, idle_spaces };
        // The places are taken before the claim: so each claimed delivery has one, and `idle` waits also
        // for a claim that is on its way.
        let Ok(mut places) = self.free.clone().try_acquire_many_owned(limit) else {
            return Ok(Vec::new());
        };
        if self.stop.is_stopped() || limit == 0 {
            return Ok(Vec::new());
        }
        let claimed = self.core.claim(&query).await?;
        if claimed.len() >= limit as usize {
            self.more.notify_one();
        }
        let mut tasks = Vec::with_capacity(claimed.len());
        for r in claimed {
            // `None` only when the core gives more than it was asked for.
            let Some(place) = places.split(1) else {
                break;
            };
            let me = self.clone();
            tasks.push(tokio::spawn(async move {
                me.deliver(r).await;
                let full = me.free.available_permits() <= me.settings.reserved();
                drop(place);
                if full {
                    me.more.notify_one();
                }
            }));
        }
        Ok(tasks)
    }

    async fn deliver(&self, r: DeliveryRef) {
        let not_called = |reason| DeliveryEnd::NotCalled { reason };
        let begun = Instant::now();
        let (deployment_id, end) = match self.start(&r).await {
            Err(reason) => (None, not_called(reason)),
            Ok(request) => {
                let end = match headers(&request) {
                    Some(headers) => self.call(&r, &request, headers).await,
                    None => not_called(NotCalled::Error),
                };
                (Some(request.deployment_id), end)
            }
        };
        let done = DeliveryDone {
            delivery: r,
            deployment_id,
            end,
            duration_ms: u64::try_from(begun.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        let mut pause = Duration::from_millis(500);
        for _ in 0..DONE_TRIES {
            match self.core.done(&done).await {
                Ok(a) => {
                    if a.more {
                        self.more.notify_one();
                    }
                    return;
                }
                Err(e) => tracing::warn!(
                    target: "ruum::app_events", tenant = %r.tenant_id, app = %r.app_id,
                    delivery = %r.delivery_id, error = %e,
                    "the end of a delivery did not reach the core"
                ),
            }
            tokio::time::sleep(pause).await;
            pause *= 2;
        }
    }

    /// Asks the core to start the delivery until the app is there.
    async fn start(&self, r: &DeliveryRef) -> Result<EventRequest, NotCalled> {
        let end = Instant::now() + self.settings.wake_limit;
        let mut pause = WAKE_RETRY_FIRST;
        loop {
            // Also a claim that was on its way when the signal came.
            if self.stop.is_stopped() {
                return Err(NotCalled::Stopping);
            }
            let reason = match self.core.start(r).await {
                Ok(StartAnswer::Ready(request)) => return Ok(request),
                Ok(StartAnswer::Wait { reason }) => reason,
                Ok(StartAnswer::No { reason }) => return Err(reason),
                // Asked again: when the core had started it before its answer got lost, it says
                // `not_claimed` now, and the event comes again a little later.
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::app_events", tenant = %r.tenant_id, app = %r.app_id,
                        delivery = %r.delivery_id, error = %e, "the core could not start a delivery"
                    );
                    NotCalled::Error
                }
            };
            if Instant::now() + pause >= end {
                return Err(reason);
            }
            tokio::select! {
                () = self.stop.stopped() => {}
                () = tokio::time::sleep(pause) => {}
            }
            pause = (pause * 2).min(WAKE_RETRY_MAX);
        }
    }

    /// Calls the app. Every try asks the core for the address.
    async fn call(
        &self,
        r: &DeliveryRef,
        request: &EventRequest,
        headers: HeaderMap,
    ) -> DeliveryEnd {
        let not_called = |reason| DeliveryEnd::NotCalled { reason };
        let connect_end = Instant::now() + self.settings.connect_limit;
        let query = AddressQuery {
            delivery: *r,
            deployment_id: request.deployment_id,
        };
        let mut pause = WAKE_RETRY_FIRST;
        loop {
            let ask = tokio::time::timeout_at(connect_end, self.core.address(&query));
            let reason = match ask.await {
                Ok(Ok(AddressAnswer::Ready { upstream_url })) => {
                    let Some(base) = self.rt.upstreams.get(r.app_id).or(upstream_url) else {
                        return not_called(NotCalled::NotRunning);
                    };
                    // This process can have stood still: the address and the token are old then.
                    if Instant::now() >= connect_end {
                        return not_called(NotCalled::Error);
                    }
                    match self.send(r, &base, request, headers.clone()).await {
                        Some(end) => return end,
                        None => NotCalled::NotListening,
                    }
                }
                Ok(Ok(AddressAnswer::Wait { reason })) => reason,
                Ok(Ok(AddressAnswer::No { reason })) => return not_called(reason),
                Ok(Err(e)) => {
                    tracing::warn!(
                        target: "ruum::app_events", tenant = %r.tenant_id, app = %r.app_id,
                        delivery = %r.delivery_id, error = %e, "the core gave no address"
                    );
                    NotCalled::Error
                }
                Err(_) => return not_called(NotCalled::Error),
            };
            if Instant::now() + pause >= connect_end {
                return not_called(reason);
            }
            // Nothing was sent, so another server can do it.
            if self.stop.is_stopped() {
                return not_called(NotCalled::Stopping);
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(WAKE_RETRY_MAX);
        }
    }

    /// One request to the app at `base`. `None`: no connection, so nothing was sent.
    async fn send(
        &self,
        r: &DeliveryRef,
        base: &str,
        request: &EventRequest,
        headers: HeaderMap,
    ) -> Option<DeliveryEnd> {
        let url = format!("{}{}", base.trim_end_matches('/'), request.path);
        let post = self
            .http
            .post(&url)
            .headers(headers)
            .body(request.body.0.clone());
        let answer = async {
            let got = post.send().await?;
            let status = got.status().as_u16();
            let wait = got.headers().get("retry-after");
            let retry_after = wait
                .filter(|_| matches!(status, 429 | 503))
                .and_then(|v| v.to_str().ok()?.trim().parse().ok());
            let mut body = got.bytes_stream();
            let mut read = 0usize;
            while read < MAX_ANSWER_BYTES
                && let Some(chunk) = body.next().await
            {
                read += chunk?.len();
            }
            Ok::<_, reqwest::Error>(DeliveryEnd::Answered {
                status,
                retry_after,
            })
        };
        let error = match tokio::time::timeout(self.settings.answer_limit, answer).await {
            Err(_) => return Some(DeliveryEnd::TimedOut),
            Ok(Ok(end)) => return Some(end),
            Ok(Err(e)) => e,
        };
        let connected = !error.is_connect();
        tracing::info!(
            target: "ruum::app_events", tenant = %r.tenant_id, app = %r.app_id,
            delivery = %r.delivery_id, connected, "an event got no answer"
        );
        connected.then_some(DeliveryEnd::NoAnswer)
    }
}

/// The headers of the request. `None` when the token is no header value.
fn headers(request: &EventRequest) -> Option<HeaderMap> {
    let mut user = HeaderValue::from_str(request.user_token.expose()).ok()?;
    user.set_sensitive(true);
    let mut h = HeaderMap::new();
    h.insert("ruum-user", user);
    h.insert("content-type", HeaderValue::from_static("application/json"));
    let id = HeaderValue::from_str(&uuid::Uuid::now_v7().to_string()).ok()?;
    h.insert("ruum-request-id", id);
    let mut of = HeaderMap::new();
    if let Some(trace) = &request.trace {
        of.insert("traceparent", HeaderValue::from_str(trace).ok()?);
    }
    let trace = crate::internal::next_traceparent(&of);
    h.insert("traceparent", HeaderValue::from_str(&trace).ok()?);
    Some(h)
}
