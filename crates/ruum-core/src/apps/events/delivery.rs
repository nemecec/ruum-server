//! The delivery of events to the receiving apps, the core's side (card R-6c;
//! `docs/design-proposals/2026-12-22-app-events.md`, sections 3.5 to 3.7).
//!
//! The runtime API runs the loop (`ruum_runtime_api::events`) and only calls the app. It has the
//! credential of the job scheduler ([`EventDelivery::admits`]) and four routes:
//!
//! 1. `claim`: leases due deliveries, in turns of the tenants. Nothing without the switch of events.
//! 2. `start`: may the app get this event now, and is it awake? Then the delivery counts as started, and
//!    the answer has the body and the token.
//! 3. `address`: right before **each** connection: the same question again, and the address of the instance
//!    of the deployment that `start` named. After a release the answer is no: a request that was made for one
//!    version never goes to another.
//! 4. `done`: how it ended ([`super::settle`]), and whether more is due.
//!
//! # May the app get it?
//!
//! `start` asks twice (the wake can take 90 s) and `address` once more. Each time all of this must hold, and
//! it is read now, not from the subscription, which follows the binding and can be late or wrong:
//!
//! - the app may run with its live deployment ([`crate::apps::run_gate`]: not in the trash, not suspended,
//!   within its caps);
//! - the manifest of that deployment has the entry; its path is used;
//! - an active binding row of the live app has the name, the target, the API and the scope of the event, and
//!   the relationship store agrees;
//! - the event was published after that binding row was made. A binding that ended and came back gives
//!   nothing of the time between, and nothing that waited before.
//!
//! What stays is the moment between the answer of `address` and the connection, as for a direct call.
//!
//! One of Ruum's own events (card R-6e) is made from the state of the file at this time, with the checks of
//! [`nodes`]. `address` makes it again and refuses when it is another one than the request has.
//!
//! # The token
//!
//! `Ruum-User` with `actor: event` (`contracts/apps/user-token.schema.json`), for the receiver only, 60 s. It
//! names the publisher, the event and the binding. It has no role, no `api` and no scope. `on_behalf_of` says
//! who caused the event, as the receiver knows the person; nobody may act on it.
//!
//! # Logs
//!
//! Each try writes a record into the logs of the receiving app, and each accepted event one into those of the
//! publisher, with the number of subscribers and not who they are. They are written on the side, as well as it
//! goes: a slow or full log store never holds up a publish or a delivery, and then a record is lost. No record,
//! log line or error has the content, the token or the address. The records of published events and those of
//! deliveries have places of their own, so that an app that publishes fast does not take those of the others.
//!
//! All numbers are PROVISIONAL, not measured.

mod nodes;

use super::{
    CLAIM_LEASE, ClaimRound, DeliveryState, Done, EventSource, EventStore, Held, Item,
    LONGEST_HOLD, Lease, Outcome, START_LEASE, is_trace, open_with,
};
use crate::Services;
use crate::apps::jobs::{Cursor, live_caller};
use crate::apps::run_gate::Refusal;
use crate::apps::runtime_api::RuntimeApiService;
use crate::apps::runtime_api::wire::{Caller, SignedUserToken};
use crate::apps::workload_tokens::Ed25519Key;
use crate::error::{Error, Result};
use crate::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
use crate::identity::app_sign_in::{AppEnv, pairwise};
use crate::ids::{NodeId, TenantId};
use crate::telemetry::{
    ATTR_ATTEMPT, ATTR_BINDING, ATTR_DURATION_MS, ATTR_EVENT, ATTR_OUTCOME, ATTR_REASON,
    ATTR_STATUS, ATTR_SUBSCRIBERS, ATTR_TOPIC, Severity, SourceIdentity, StoredAttribute,
    StoredValue,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::format_description::well_known::Rfc3339;
use tokio::sync::Semaphore;
use uuid::Uuid;
use wire::*;

/// The most deliveries of one claim. Its answer has only IDs.
pub const MAX_CLAIM: u32 = 32;
/// The deliveries of one tenant at a time. The sandboxes of a workspace are few (4), and visitors use them
/// too.
pub const TENANT_LEASES: u32 = 4;
/// How long the token lives. It is made after the app woke, so only connecting must fit.
pub const EVENT_TOKEN_SECONDS: i64 = 60;
/// How long the runtime API asks `start` again while the app wakes: as for a job.
pub const WAKE_LIMIT: Duration = crate::apps::jobs::WAKE_LIMIT;
/// How long the runtime API tries to connect. Under the life of the token.
pub const CONNECT_LIMIT: Duration = crate::apps::jobs::CONNECT_LIMIT;
/// How long the app may take to answer. Long enough to store an event, short enough that a slow app keeps
/// few places; an app that needs longer answers first and works after that.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(30);
/// How often a subscription may write the same kind of remark (paused, a dead letter, not ready).
const REMARK_EVERY: Duration = Duration::from_secs(3600);
/// The remarks that a process remembers; above it, it forgets the old ones.
const REMARKS: usize = 10_000;
/// The records of deliveries, and those of published events, that a process writes at a time; more are
/// lost.
const RECORDS: usize = 64;
/// The longest write of a record.
const RECORD_LIMIT: Duration = Duration::from_secs(5);

const _: () = assert!(CONNECT_LIMIT.as_secs() < EVENT_TOKEN_SECONDS as u64);
const _: () = assert!(CLAIM_LEASE.as_secs() > WAKE_LIMIT.as_secs() + 30);
const _: () =
    assert!(START_LEASE.as_secs() > CONNECT_LIMIT.as_secs() + ANSWER_LIMIT.as_secs() + 60);

/// What the core and the runtime API say to each other.
pub mod wire {
    use super::*;
    use serde::{Deserialize, Serialize};

    /// The routes, under `runtime_api::wire::PREFIX`.
    pub const CLAIM: &str = "/events/claim";
    pub const START: &str = "/events/start";
    pub const ADDRESS: &str = "/events/address";
    pub const DONE: &str = "/events/done";

    /// `POST /events/claim`: at most `limit` deliveries.
    #[derive(Clone, Copy, Debug, Serialize, Deserialize)]
    pub struct ClaimQuery {
        pub limit: u32,
    }

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    pub struct ClaimAnswer {
        pub deliveries: Vec<DeliveryRef>,
    }

    /// Names a claimed delivery.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct DeliveryRef {
        pub tenant_id: TenantId,
        /// The receiving app, for log lines and test upstreams; the core does not believe it.
        pub app_id: NodeId,
        pub subscription_id: Uuid,
        pub delivery_id: Uuid,
        pub claim_id: Uuid,
    }

    /// The body of the request to the app, never printed.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct EventBody(pub String);

    impl std::fmt::Debug for EventBody {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "EventBody([{} bytes])", self.0.len())
        }
    }

    /// The request to the app.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EventRequest {
        /// The deployment that it is for: `address` gives only its instance.
        pub deployment_id: Uuid,
        pub path: String,
        pub user_token: SignedUserToken,
        pub body: EventBody,
        /// The `traceparent` of the publisher.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trace: Option<String>,
        /// Only for Ruum's own events: what [`AddressQuery::seen`] brings back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub seen: Option<Uuid>,
    }

    /// The answer of `POST /events/start` (a [`DeliveryRef`]).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum StartAnswer {
        /// The app is awake and the delivery counts as started: ask for the address and call it.
        Ready(EventRequest),
        /// The app wakes, or the workspace has its most sandboxes: ask again.
        Wait { reason: NotCalled },
        /// Do not call the app. The runtime API still sends `done`.
        No { reason: NotCalled },
    }

    /// `POST /events/address`.
    #[derive(Clone, Copy, Debug, Serialize, Deserialize)]
    pub struct AddressQuery {
        #[serde(flatten)]
        pub delivery: DeliveryRef,
        /// [`EventRequest::deployment_id`].
        pub deployment_id: Uuid,
        /// [`EventRequest::seen`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub seen: Option<Uuid>,
    }

    /// The answer of `POST /events/address`, good for one connection made at once.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum AddressAnswer {
        Ready {
            /// `None`: the core has no sandboxes (the runtime API uses a test upstream).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            upstream_url: Option<String>,
        },
        Wait {
            reason: NotCalled,
        },
        No {
            reason: NotCalled,
        },
    }

    /// Why the app was not called.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum NotCalled {
        /// The app did not wake in time.
        Starting,
        /// The workspace has its most running sandboxes, or it is over a usage cap.
        OverLimit,
        /// The app's instance does not run (it crashed).
        NotRunning,
        /// The instance runs, and nothing listens at its port.
        NotListening,
        /// The app is in the trash or suspended, or a release replaced its deployment.
        Stopped,
        /// The live version does not have the subscription, or the app has no active binding for the event.
        SubscriptionEnded,
        /// The event is older than the binding.
        BeforeBinding,
        /// The binding is there, and the relationship store does not know it (yet).
        NotAllowed,
        /// The app may not see the file of the event (any more), or it is not in the bound folder.
        NotVisible,
        /// The file changed after the request was made.
        Changed,
        /// The stored event does not open.
        Unreadable,
        /// The delivery is not claimed any more, or it started before.
        NotClaimed,
        /// The runtime API stops.
        Stopping,
        /// The core could not answer.
        Error,
    }

    /// How a delivery ended.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "outcome", rename_all = "snake_case")]
    pub enum DeliveryEnd {
        /// The app answered; a `2xx` is a success.
        Answered {
            status: u16,
            /// The seconds of `Retry-After`, on `429` and `503`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            retry_after: Option<u64>,
        },
        /// The app did not end its answer in time.
        TimedOut,
        /// No answer, or it broke off.
        NoAnswer,
        NotCalled {
            reason: NotCalled,
        },
    }

    /// `POST /events/done`.
    #[derive(Clone, Copy, Debug, Serialize, Deserialize)]
    pub struct DeliveryDone {
        #[serde(flatten)]
        pub delivery: DeliveryRef,
        /// The deployment that was called, if `start` named one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub deployment_id: Option<Uuid>,
        pub end: DeliveryEnd,
        /// From the first try to connect to the end of the answer.
        pub duration_ms: u64,
    }

    /// The answer of `POST /events/done`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DoneAnswer {
        /// Whether the claim was the current one.
        pub recorded: bool,
        /// The subscription has another due event: claim again at once.
        pub more: bool,
    }
}

impl NotCalled {
    fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::OverLimit => "over_limit",
            Self::NotRunning => "not_running",
            Self::NotListening => "not_listening",
            Self::Stopped => "stopped",
            Self::SubscriptionEnded => "subscription_ended",
            Self::BeforeBinding => "before_binding",
            Self::NotAllowed => "not_allowed",
            Self::NotVisible => "not_visible",
            Self::Changed => "changed",
            Self::Unreadable => "unreadable",
            Self::NotClaimed => "not_claimed",
            Self::Stopping => "stopping",
            Self::Error => "error",
        }
    }

    fn outcome(self) -> Outcome {
        match self {
            // Each look may start the sandbox, so the waits double.
            Self::Starting | Self::NotRunning | Self::NotListening => {
                Outcome::NotReady { crashed: true }
            }
            Self::SubscriptionEnded => Outcome::SubscriptionEnded,
            Self::BeforeBinding => Outcome::BeforeBinding,
            Self::NotVisible => Outcome::NotVisible,
            // It must end some day: it counts.
            Self::Unreadable => Outcome::Failed {
                status: None,
                reason: "unreadable",
                retry_after: None,
            },
            // The next request has the new state.
            Self::Stopping | Self::Changed => Outcome::GivenBack,
            // Not at once, so that an answer that gets lost each time makes no fast loop.
            Self::OverLimit | Self::Stopped | Self::NotAllowed | Self::NotClaimed | Self::Error => {
                Outcome::NotReady { crashed: false }
            }
        }
    }
}

impl DeliveryEnd {
    fn outcome(self) -> Outcome {
        let failed = |status, reason, retry_after| Outcome::Failed {
            status,
            reason,
            retry_after,
        };
        match self {
            Self::Answered { status, .. } if (200..300).contains(&status) => Outcome::Delivered,
            Self::Answered {
                status,
                retry_after,
            } => {
                let wait = retry_after
                    .filter(|_| matches!(status, 429 | 503))
                    .map(|s| Duration::from_secs(s).min(LONGEST_HOLD));
                failed(Some(status), "status", wait)
            }
            Self::TimedOut => failed(None, "timeout", None),
            Self::NoAnswer => failed(None, "no_answer", None),
            Self::NotCalled { reason } => reason.outcome(),
        }
    }
}

/// The live app that may get an event now.
struct Receiver {
    deployment: Uuid,
    path: String,
    /// What it gets of one of Ruum's own events; `None` for an event of an app.
    news: Option<nodes::News>,
}

/// An event as its receiver gets it, without what the delivery itself says.
struct Told<'a> {
    id: Uuid,
    topic: &'a str,
    /// `sub` of the token.
    from: String,
    source: String,
    actor: String,
    at: time::OffsetDateTime,
    revision: Option<i64>,
    /// `on_behalf_of`.
    person: Option<String>,
    /// JSON.
    data: &'a str,
}

/// What a remark is about.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Remark {
    Paused,
    Dead,
    NotReady,
}

type RemarkKey = (Uuid, Remark);

/// When a process made each remark last: once in [`REMARK_EVERY`] for each subscription.
#[derive(Clone, Default)]
struct Remarks(Arc<Mutex<HashMap<RemarkKey, Instant>>>);

impl Remarks {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<RemarkKey, Instant>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this process may make the remark now. Then nobody else may.
    fn take(&self, key: RemarkKey) -> bool {
        let mut all = self.lock();
        let old = |at: &Instant| at.elapsed() >= REMARK_EVERY;
        if all.len() >= REMARKS {
            all.retain(|_, at| !old(at));
            if all.len() >= REMARKS {
                all.clear();
            }
        }
        if all.get(&key).is_some_and(|at| !old(at)) {
            return false;
        }
        all.insert(key, Instant::now());
        true
    }

    /// The record of the remark was lost, so the next one may be made.
    fn give_back(&self, key: Option<RemarkKey>) {
        if let Some(key) = key {
            self.lock().remove(&key);
        }
    }
}

/// What the token needs besides the event.
struct Signer<'a> {
    key: &'a Ed25519Key,
    issuer: &'a str,
    /// The slug of the tenant.
    tenant: String,
}

/// The service behind the routes.
#[derive(Clone)]
pub struct EventDelivery {
    s: Services,
    runtime: RuntimeApiService,
    /// Where the walk over the tenants goes on.
    claimed: Arc<Cursor<TenantId>>,
    remarks: Remarks,
    /// The places of the records of deliveries.
    records: Arc<Semaphore>,
}

impl EventDelivery {
    pub fn new(s: &Services) -> Self {
        Self {
            s: s.clone(),
            runtime: RuntimeApiService::new(s),
            claimed: Arc::new(Cursor::new()),
            remarks: Remarks::default(),
            records: Arc::new(Semaphore::new(RECORDS)),
        }
    }

    /// Whether `bearer` is the credential of the runtime API's loops ([`crate::apps::jobs::AppJobs`]).
    pub fn admits(&self, bearer: &str) -> bool {
        self.s.app_jobs.as_ref().is_some_and(|j| j.admits(bearer))
    }

    fn store(&self) -> &Arc<dyn EventStore> {
        &self.s.apps.deps().events
    }

    /// `POST /events/claim`.
    pub async fn claim(&self, limit: u32) -> Result<Vec<DeliveryRef>> {
        if !self.s.apps.events_enabled() || limit == 0 {
            return Ok(Vec::new());
        }
        let after = self.claimed.get();
        let round = ClaimRound {
            limit: limit.min(MAX_CLAIM),
            tenant_leases: TENANT_LEASES,
            lease: CLAIM_LEASE,
            after,
        };
        let (claimed, next) = self.store().claim(&round).await?;
        self.claimed.advance(after, next);
        let named = claimed.iter().map(|c| DeliveryRef {
            tenant_id: c.lease.tenant,
            app_id: c.app,
            subscription_id: c.lease.subscription,
            delivery_id: c.lease.delivery,
            claim_id: c.lease.claim,
        });
        Ok(named.collect())
    }

    /// Whether the app may get the event now, with `deployment` or else its live one (see the module
    /// docs).
    async fn may_get(
        &self,
        tenant: TenantId,
        h: &Held,
        deployment: Option<Uuid>,
    ) -> Result<std::result::Result<Receiver, NotCalled>> {
        let no = |reason| Ok(Err(reason));
        if !self.s.apps.events_enabled() {
            return no(NotCalled::Stopped);
        }
        let (event, target, api) = match (&h.subscription.source, &h.event, h.seq) {
            (EventSource::App { app, api, .. }, Some(event), _) => (event, app, api),
            (EventSource::Node(target), None, Some(seq)) => {
                return self.may_get_news(tenant, h, *target, seq, deployment).await;
            }
            _ => return no(NotCalled::Error),
        };
        // The fan-out of the publish makes them equal; the binding is asked only for the target.
        if event.app != *target {
            tracing::error!(
                target: "ruum::app_events", %tenant, app = %h.app, event = %event.id,
                "a delivery has an event of another app than its subscription names"
            );
            return no(NotCalled::SubscriptionEnded);
        }
        let (caller, to) = match self.receiving(tenant, h, deployment).await? {
            Ok(found) => found,
            Err(reason) => return no(reason),
        };
        let source = (*target, api.as_str(), event.scope.as_str());
        let bound = self
            .runtime
            .events_binding(&caller, &h.subscription.binding, source)
            .await?;
        let Some((row, allowed)) = bound else {
            return no(NotCalled::SubscriptionEnded);
        };
        // The time of the event, not of the delivery: a redelivery renews how long it waits, and a replay
        // makes a new one.
        if event.published_at < row.created_at {
            return no(NotCalled::BeforeBinding);
        }
        if !allowed {
            return no(NotCalled::NotAllowed);
        }
        Ok(Ok(to))
    }

    /// The app with `deployment` or else its live one, when it may run now and its manifest has the
    /// subscription.
    async fn receiving(
        &self,
        tenant: TenantId,
        h: &Held,
        deployment: Option<Uuid>,
    ) -> Result<std::result::Result<(Caller, Receiver), NotCalled>> {
        let no = |reason| Ok(Err(reason));
        let deployment = match deployment {
            Some(d) => d,
            None => {
                let app = self.s.apps.store().get_app(tenant, h.app).await?;
                match app.and_then(|a| a.live_deployment_id) {
                    Some(d) => d,
                    None => return no(NotCalled::Stopped),
                }
            }
        };
        let caller = live_caller(tenant, h.app, deployment);
        let dep = match self.runtime.serving_or_why(&caller).await? {
            Ok((_, dep)) => dep,
            Err(Refusal::OverLimit) => return no(NotCalled::OverLimit),
            Err(Refusal::Trashed | Refusal::Stopped) => return no(NotCalled::Stopped),
        };
        let binding = &h.subscription.binding;
        let path = dep
            .manifest
            .as_ref()
            .and_then(|m| path_of(m, binding, &h.subscription.topic));
        let Some(path) = path.filter(|_| h.active) else {
            return no(NotCalled::SubscriptionEnded);
        };
        let to = Receiver {
            deployment,
            path: path.to_owned(),
            news: None,
        };
        Ok(Ok((caller, to)))
    }

    /// `POST /events/start` (see the module docs).
    pub async fn start(&self, r: &DeliveryRef) -> Result<StartAnswer> {
        let no = |reason| Ok(StartAnswer::No { reason });
        let lease = lease_of(r);
        let held = self.store().held(&lease).await?;
        let Some(h) = held.filter(|h| !h.started && !h.expired) else {
            return no(NotCalled::NotClaimed);
        };
        let to = match self.may_get(r.tenant_id, &h, None).await? {
            Ok(to) => to,
            Err(reason) => return no(reason),
        };
        match self.locate(r.tenant_id, h.app, to.deployment).await? {
            // The address is not kept: `address` gives it when it is used.
            AddressAnswer::Ready { .. } => {}
            AddressAnswer::Wait { reason } => return Ok(StartAnswer::Wait { reason }),
            AddressAnswer::No { reason } => return no(reason),
        }
        // Before the start, so that an error of Ruum (the key store, a setting) leaves the delivery as it is
        // and the runtime API can ask again.
        let signer = self.signer(r.tenant_id).await?;
        let keys = self.s.tenant_keys.app_event_keys(r.tenant_id).await?;
        // The wake took its time.
        let to = match self.may_get(r.tenant_id, &h, Some(to.deployment)).await? {
            Ok(to) => to,
            Err(reason) => return no(reason),
        };
        // The last step that can say no: after it the delivery counts as started, also when the answer
        // gets lost.
        let event = match (self.store().start(&lease, START_LEASE).await?, &to.news) {
            (Some(Item::Event(event)), None) => event,
            (Some(Item::Journal(_)), Some(news)) => {
                return Ok(StartAnswer::Ready(EventRequest {
                    seen: Some(news.seen()),
                    ..signer.request(&to, &h, &news.told())?
                }));
            }
            _ => return no(NotCalled::NotClaimed),
        };
        let content = open_with(&keys, r.tenant_id, &event);
        let Some(content) = content.and_then(|c| String::from_utf8(c).ok()) else {
            tracing::error!(
                target: "ruum::app_events", tenant = %r.tenant_id, app = %h.app, event = %event.id,
                delivery = %r.delivery_id, "a stored event does not open"
            );
            return no(NotCalled::Unreadable);
        };
        let person = match event.on_behalf_of {
            None => None,
            Some(p) => {
                // An error here is no fault of the event either: the repeat gets `not_claimed`, and the
                // event comes again without a counted attempt.
                let key = self.s.tenant_keys.tenant_key(r.tenant_id).await?;
                Some(pairwise(key.as_bytes(), h.app, p.0))
            }
        };
        let publisher = format!("app:{}", event.app.0);
        let told = Told {
            id: event.id,
            topic: &event.topic,
            from: publisher.clone(),
            source: publisher.clone(),
            actor: publisher,
            at: event.published_at,
            revision: None,
            person,
            data: &content,
        };
        Ok(StartAnswer::Ready(EventRequest {
            trace: event.trace.clone().filter(|t| is_trace(t)),
            ..signer.request(&to, &h, &told)?
        }))
    }

    /// `POST /events/address`: where the request of a started delivery goes now.
    pub async fn address(&self, q: &AddressQuery) -> Result<AddressAnswer> {
        let no = |reason| Ok(AddressAnswer::No { reason });
        let r = &q.delivery;
        let held = self.store().held(&lease_of(r)).await?;
        let Some(h) = held.filter(|h| h.started && !h.expired) else {
            return no(NotCalled::NotClaimed);
        };
        let to = match self.may_get(r.tenant_id, &h, Some(q.deployment_id)).await? {
            Ok(to) => to,
            Err(reason) => return no(reason),
        };
        if let Some(news) = &to.news {
            match q.seen {
                Some(seen) if seen == news.seen() => {}
                Some(_) => return no(NotCalled::Changed),
                // A runtime API of an older release, which cannot say what it has.
                None => return no(NotCalled::Error),
            }
        }
        self.locate(r.tenant_id, h.app, q.deployment_id).await
    }

    /// The address of the deployment's running instance, whose status the directory reads and checks now; a
    /// sleeping one is woken, with the slots and the waits of a request.
    async fn locate(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
    ) -> Result<AddressAnswer> {
        let Some(dir) = &self.s.sandboxes else {
            return Ok(AddressAnswer::Ready { upstream_url: None });
        };
        let query = UpstreamQuery {
            tenant_id: tenant,
            app_id: app,
            deployment_id: deployment,
            environment: AppEnv::Live,
        };
        let wait = |reason| AddressAnswer::Wait { reason };
        Ok(match dir.upstream(&query).await? {
            UpstreamAnswer::Ready { url } => AddressAnswer::Ready {
                upstream_url: Some(url),
            },
            UpstreamAnswer::Starting => wait(NotCalled::Starting),
            UpstreamAnswer::OverLimit => wait(NotCalled::OverLimit),
            UpstreamAnswer::NotRunning | UpstreamAnswer::Crashed => AddressAnswer::No {
                reason: NotCalled::NotRunning,
            },
        })
    }

    async fn signer(&self, tenant: TenantId) -> Result<Signer<'_>> {
        let (Some(key), Some(issuer)) = (&self.s.app_user_tokens, &self.s.workload_tokens) else {
            return Err(Error::Internal("no user token key".into()));
        };
        let settings = self.s.apps.store().tenant_settings(tenant).await?;
        let settings =
            settings.ok_or_else(|| Error::Internal("a tenant without app settings".into()))?;
        Ok(Signer {
            key,
            issuer: issuer.issuer(),
            tenant: settings.slug,
        })
    }

    /// `POST /events/done`: ends the try, once.
    pub async fn done(&self, d: &DeliveryDone) -> Result<DoneAnswer> {
        let lease = lease_of(&d.delivery);
        let Some(h) = self.store().held(&lease).await? else {
            return Ok(DoneAnswer::default());
        };
        let Some(done) = self.store().done(&lease, d.end.outcome()).await? else {
            return Ok(DoneAnswer::default());
        };
        self.record_try(&lease, &h, d, &done).await;
        Ok(DoneAnswer {
            recorded: true,
            more: done.more,
        })
    }

    /// Takes all places of the records until the answer is dropped.
    #[cfg(test)]
    pub(crate) fn fill_records(&self) -> tokio::sync::OwnedSemaphorePermit {
        let all = self.records.clone().try_acquire_many_owned(RECORDS as u32);
        all.expect("no record is being written")
    }

    /// The records of a try in the logs of the receiving app.
    async fn record_try(&self, lease: &Lease, h: &Held, d: &DeliveryDone, done: &Done) {
        let (event, topic) = match &h.event {
            Some(event) => (event.id, event.topic.clone()),
            None => match self.called_news(lease.tenant, h, d.end).await {
                Some(named) => named,
                None => return,
            },
        };
        let key = |what| (lease.subscription, what);
        let mut made = None;
        let (outcome, reason) = match (done.state, d.end) {
            (DeliveryState::Dropped, _) => return,
            (_, DeliveryEnd::NotCalled { reason }) => match reason {
                NotCalled::Stopping => return,
                // It can go on for days, twice a minute.
                _ if done.state == DeliveryState::Waiting => {
                    if !self.remarks.take(key(Remark::NotReady)) {
                        return;
                    }
                    made = Some(key(Remark::NotReady));
                    ("not_ready", Some(reason.as_str()))
                }
                _ => ("dead", Some(reason.as_str())),
            },
            (DeliveryState::Delivered, _) => ("delivered", None),
            (DeliveryState::Dead, end) => ("dead", failure(end)),
            (_, end) => ("failed", failure(end)),
        };
        let mut fields = vec![
            StoredAttribute::text(ATTR_EVENT, event.to_string()),
            StoredAttribute::text(ATTR_TOPIC, &topic),
            StoredAttribute::text(ATTR_BINDING, &h.subscription.binding),
            int(ATTR_ATTEMPT, u64::from(h.attempts) + 1),
        ];
        let about = fields.clone();
        fields.push(StoredAttribute::text(ATTR_OUTCOME, outcome));
        if let Some(reason) = reason {
            fields.push(StoredAttribute::text(ATTR_REASON, reason));
        }
        if let DeliveryEnd::Answered { status, .. } = d.end {
            fields.push(int(ATTR_STATUS, u64::from(status)));
        }
        if !matches!(d.end, DeliveryEnd::NotCalled { .. }) {
            fields.push(int(ATTR_DURATION_MS, d.duration_ms));
        }
        let Some(source) = self
            .receiver_logs(lease.tenant, h.app, d.deployment_id)
            .await
        else {
            self.remarks.give_back(made);
            return;
        };
        let severity = if done.state == DeliveryState::Delivered {
            Severity::Info
        } else {
            Severity::Warn
        };
        let mut records = vec![Record {
            severity,
            text: "event {ruum.topic}: {ruum.outcome}",
            fields,
            remark: made,
        }];
        let mut remark = |what, text| {
            if self.remarks.take(key(what)) {
                records.push(Record {
                    severity: Severity::Error,
                    text,
                    fields: about.clone(),
                    remark: Some(key(what)),
                });
            }
        };
        if done.state == DeliveryState::Dead {
            let text = "event {ruum.topic}: a dead letter, Ruum does not send it again";
            remark(Remark::Dead, text);
        }
        if done.paused {
            let text = "the events of binding {ruum.binding} are paused: 5 different events failed \
                        one after the other";
            remark(Remark::Paused, text);
        }
        let place = self.records.clone().try_acquire_owned().ok();
        write(&self.s, source, records, place, self.remarks.clone());
    }

    /// Whose logs: the deployment that was called, when it is one of the app, else the live one.
    async fn receiver_logs(
        &self,
        tenant: TenantId,
        app: NodeId,
        called: Option<Uuid>,
    ) -> Option<SourceIdentity> {
        let store = self.s.apps.store();
        let live = async || store.get_app(tenant, app).await.ok()??.live_deployment_id;
        let wanted = match called {
            Some(d) => d,
            None => live().await?,
        };
        let dep = store.get_deployment(tenant, app, wanted).await.ok()??;
        Some(SourceIdentity {
            tenant,
            app,
            deployment: dep.id,
            environment: crate::runtime::Environment::Live,
        })
    }
}

impl Signer<'_> {
    /// The request of one try, without a trace.
    fn request(&self, to: &Receiver, h: &Held, event: &Told<'_>) -> Result<EventRequest> {
        Ok(EventRequest {
            deployment_id: to.deployment,
            path: to.path.clone(),
            user_token: self.token(h, event)?,
            body: body_of(h, event)?,
            trace: None,
            seen: None,
        })
    }

    /// The `Ruum-User` of a delivery (see the module docs).
    fn token(&self, h: &Held, event: &Told<'_>) -> Result<SignedUserToken> {
        let now = crate::now().unix_timestamp();
        let mut claims = json!({
            "iss": self.issuer,
            "aud": format!("app:{}", h.app.0),
            "typ": "app_user",
            "env": "live",
            "sub": event.from,
            "tenant": self.tenant,
            "roles": [],
            "node_roles": {},
            "actor": "event",
            "event": {
                "id": event.id,
                "topic": event.topic,
                "binding": h.subscription.binding,
            },
            "iat": now,
            "exp": now + EVENT_TOKEN_SECONDS,
            "jti": Uuid::now_v7().to_string(),
        });
        if let Some(person) = &event.person {
            claims["on_behalf_of"] = json!(person);
        }
        Ok(SignedUserToken(self.key.sign(&claims)?))
    }
}

fn failure(end: DeliveryEnd) -> Option<&'static str> {
    match end.outcome() {
        Outcome::Failed { reason, .. } => Some(reason),
        _ => None,
    }
}

fn int(key: &str, v: u64) -> StoredAttribute {
    StoredAttribute {
        key: key.to_owned(),
        value: StoredValue::Int(i64::try_from(v).unwrap_or(i64::MAX)),
    }
}

fn lease_of(r: &DeliveryRef) -> Lease {
    Lease {
        tenant: r.tenant_id,
        subscription: r.subscription_id,
        delivery: r.delivery_id,
        claim: r.claim_id,
    }
}

/// The path of the entry of `events.subscribes` in a manifest.
fn path_of<'a>(manifest: &'a Value, binding: &str, topic: &str) -> Option<&'a str> {
    let list = manifest.pointer("/events/subscribes")?.as_array()?;
    let entry = list
        .iter()
        .find(|e| e["binding"] == binding && e["topic"] == topic)?;
    entry["path"].as_str().filter(|p| p.starts_with('/'))
}

/// `contracts/apps/event.schema.json`. The content goes in as the publisher sent it: numbers and the order
/// of its fields stay.
fn body_of(h: &Held, event: &Told<'_>) -> Result<EventBody> {
    let at = event.at.to_offset(time::UtcOffset::UTC);
    let at = at
        .format(&Rfc3339)
        .map_err(|e| Error::Internal(e.to_string()))?;
    let mut head = json!({
        "id": event.id,
        "topic": event.topic,
        "binding": h.subscription.binding,
        "source": event.source,
        "at": at,
        "actor": event.actor,
        "on_behalf_of": event.person,
        "attempt": h.attempts + 1,
        "replay": h.replay,
    });
    if let Some(revision) = event.revision {
        head["revision"] = json!(revision);
    }
    let mut body = head.to_string();
    body.pop();
    body.push_str(",\"data\":");
    body.push_str(event.data);
    body.push('}');
    Ok(EventBody(body))
}

struct Record {
    severity: Severity,
    text: &'static str,
    fields: Vec<StoredAttribute>,
    /// The remark that is given back when the record is lost.
    remark: Option<RemarkKey>,
}

/// Writes records on the side (see "Logs" in the module docs), in `place`; without one they are lost.
fn write<P: Send + 'static>(
    s: &Services,
    source: SourceIdentity,
    records: Vec<Record>,
    place: Option<P>,
    remarks: Remarks,
) {
    let lost = move |remark, why: String| {
        remarks.give_back(remark);
        tracing::warn!(
            target: "ruum::app_events", tenant = %source.tenant, app = %source.app, error = why,
            "the record of an event was not written"
        );
    };
    let Some(place) = place else {
        for r in records {
            lost(r.remark, "too many at a time".into());
        }
        return;
    };
    let telemetry = s.telemetry.clone();
    tokio::spawn(async move {
        let _place = place;
        for r in records {
            let write = telemetry.record_event(source, r.severity, r.text, r.fields);
            match tokio::time::timeout(RECORD_LIMIT, write).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => lost(r.remark, e.to_string()),
                Err(_) => lost(r.remark, "it took too long".into()),
            }
        }
    });
}

/// The record of an accepted event in the logs of its publisher.
pub(crate) fn record_accepted(s: &Services, c: &Caller, topic: &str, event: Uuid, to: u32) {
    static PLACES: Semaphore = Semaphore::const_new(RECORDS);
    let source = SourceIdentity {
        tenant: c.tenant_id,
        app: c.app_id,
        deployment: c.deployment_id,
        environment: crate::runtime::Environment::Live,
    };
    let fields = vec![
        StoredAttribute::text(ATTR_EVENT, event.to_string()),
        StoredAttribute::text(ATTR_TOPIC, topic),
        int(ATTR_SUBSCRIBERS, u64::from(to)),
    ];
    let record = Record {
        severity: Severity::Info,
        text: "event {ruum.topic} published to {ruum.subscribers} subscriptions",
        fields,
        remark: None,
    };
    let place = PLACES.try_acquire().ok();
    write(s, source, vec![record], place, Remarks::default());
}
