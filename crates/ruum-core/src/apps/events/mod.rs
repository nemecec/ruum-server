//! Events between apps: the store (card R-6b1;
//! `docs/design-proposals/2026-12-22-app-events.md`, sections 3.3, 3.6, 4 and 5; migration 0102).
//!
//! [`EventStore`] is the module border, with an in-memory store and the Postgres store; one
//! conformance suite tests both. [`AppEvents`] seals the content before a store sees it, so no
//! store, table, log or error can show it. The rules of a delivery's states ([`settle`]) are
//! plain functions that both stores use.
//!
//! [`subscriptions`] makes the subscriptions of an app follow its live manifest and its bindings
//! (card R-6b2).
//!
//! `publishAppEvent` ([`crate::apps::runtime_api::RuntimeApiService::publish_event`], card R-6b3)
//! publishes through [`AppEvents::publish`], only with the switch of events (`RUUM_APP_EVENTS`, off by
//! default). [`delivery`] (card R-6c) is the core's side of the delivery to the receiving apps: it
//! claims nothing without the switch. Without it the server calls only the upkeep ([`upkeep`]: the
//! clean-up and the erasure of people), the purge of an app, and the sync of subscriptions, which
//! finds none.
//!
//! An event that is published for a person writes one entry in the audit log, in the transaction of
//! the event: the app, the person and the topic, never the content. Other events write none.
//!
//! [`resend`] (card R-6d1) is what a person sees and does: the lists of subscriptions and deliveries,
//! the count of dead letters, and redelivery, replay and discard. None of them goes around a check: they
//! only make deliveries wait, and [`delivery`] asks everything again before each request. What they send
//! counts in a window of the receiving app, never in the one of new events.
//!
//! [`watch`] (card R-6d2) raises the alarms of the platform; the meters of an app are in
//! [`crate::usage`].
//!
//! # Order of locks (Postgres)
//!
//! Every transaction takes its locks in this order and leaves out what it does not need:
//!
//! 1. the claim lock of the tenant (an advisory lock; only `claim`);
//! 2. rows of `apps`: `for key share`, and `for no key update` only in `set_subscriptions` and
//!    `keep_subscriptions`. Postgres lets these two stand together (`for key share` waits only for
//!    `for update`), so two apps that listen to each other never wait for each other;
//! 3. the tenant's row of `app_event_usage` (by an upsert that changes nothing), then the app's row of
//!    `app_event_rates`;
//! 4. subscriptions by ID, `for no key update`: the insert of a delivery takes `for key share` on
//!    its subscription through the foreign key, which `for update` would block;
//! 5. deliveries;
//! 6. events.
//!
//! Who changes `stored_bytes`, adds deliveries or removes rows (publish, clean-up, purge, erasure,
//! redelivery, replay, discard) holds the usage row first, so of these only one runs in a tenant at a
//! time, and only they lock more than one delivery or event. A redelivery, replay or discard searches before
//! it takes the row, so one that changes nothing never holds up a publish. Claim, start, done and the release of a lease lock one
//! subscription, then one of its deliveries, then its event; they never take the usage row. (A claim
//! that ends deliveries of a scope that the binding lost does so in one transaction for each.) The
//! claim skips locked subscriptions. Every wait for a lock ends after 900 ms, before Postgres looks
//! for a deadlock (1 s), so it is never the purge of an app that fails.
//!
//! The clean-up removes ended subscriptions as its last step, out of the order: it skips those that
//! are locked, so it waits for none.

pub mod delivery;
pub mod memory;
pub mod postgres;
pub mod resend;
pub mod subscriptions;
pub mod upkeep;
pub mod watch;

#[cfg(test)]
mod conformance;

use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::audit::{AuditLog, NewAuditEntry};
use crate::error::{Error, ErrorCode, Result};
use crate::ids::{NodeId, PrincipalId, TenantId, UserId};
use crate::paging::{Page, PageRequest};
use crate::privacy::keys::{AppEventKeys, TenantKeys};
use crate::tenants::Plan;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use uuid::Uuid;

// ------------------------------------------------------------------------- numbers, provisional

/// The most content of one event (the contract).
pub const MAX_CONTENT: usize = 256 * 1024;
/// The most properties of an event (the contract).
pub const MAX_PROPERTIES: usize = 200;
/// The longest idempotency key (the contract).
pub const MAX_KEY: usize = 128;
/// How often one publish looks for room, at most. Each look removes about [`BATCH`] rows of settled
/// events, so 4 make room for the largest event also where each old event frees only 100 bytes.
const ROOM_TRIES: u32 = 4;
/// No further look for room starts after this time: the runtime API waits 5 s for the answer.
const ROOM_TIME: Duration = Duration::from_secs(2);
/// What each event and each delivery counts besides the content.
pub const ROW_BYTES: i64 = 512;
/// The window of the publish rates.
pub const RATE_WINDOW: Duration = Duration::from_secs(60);
/// How long an idempotency key is kept.
pub const KEY_KEPT: Duration = Duration::from_secs(24 * 3600);
/// How long a delivery may wait, and how long a delivered event is kept for replay.
pub const EVENT_KEPT: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long a dead letter is kept.
pub const DEAD_KEPT: Duration = Duration::from_secs(14 * 24 * 3600);
/// The failures of one delivery before it is a dead letter.
pub const MAX_ATTEMPTS: u32 = 10;
/// Failures in a row, each of another event, before the subscription is paused.
pub const PAUSE_AFTER: usize = 5;
/// The first wait of a paused subscription and of an app that is not ready; it doubles.
pub const FIRST_HOLD: Duration = Duration::from_secs(30);
/// The longest such wait, and the longest `Retry-After` that is respected.
pub const LONGEST_HOLD: Duration = Duration::from_secs(3600);
/// The longest wait for an app that may not get events now (in the trash, suspended, over its cap, or
/// without its relationship). Such a look costs little, and when the app may run again its events come
/// within this time.
pub const LONGEST_LOOK: Duration = Duration::from_secs(600);
/// What one redelivery, replay or dry run counts in [`EventLimits::resend_rate`] before it reads
/// anything. So there are at most 20 in a window, also of those that find or send nothing.
pub const RESEND_LOOK: u32 = 60;
/// How often the people who run a space are told that events which its apps did not take use over 80 % of its
/// storage.
pub const WARN_EVERY: Duration = Duration::from_secs(7 * 24 * 3600);
/// The lease of a claim that was not started.
pub const CLAIM_LEASE: Duration = Duration::from_secs(150);
/// The lease of a started delivery.
pub const START_LEASE: Duration = Duration::from_secs(240);
/// How long no event may store the ID of an erased person. A delegated token lives 60 s, so an
/// event of the person can come only shortly after the pass.
pub const ERASED_KEPT: Duration = Duration::from_secs(3600);
/// The rows that one step of the clean-up, the purge or the erasure changes.
pub const BATCH: u32 = 1000;
/// The deliveries of a scope that the binding lost which one claim ends before it takes one.
const LOST_PER_CLAIM: usize = 20;

/// The looks that are counted; more change no wait.
const LOOKS: u32 = 1000;

/// The waits after the first to the ninth failure, in seconds.
const RETRY_SECS: [u64; MAX_ATTEMPTS as usize - 1] =
    [10, 30, 120, 600, 1800, 3600, 10_800, 21_600, 43_200];

/// The caps of a publish. All numbers are provisional.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventLimits {
    /// Events of one app in [`RATE_WINDOW`].
    pub app_rate: u32,
    /// Events of the tenant in [`RATE_WINDOW`].
    pub tenant_rate: u32,
    /// Events that the people of one receiving app send again in [`RATE_WINDOW`], and [`RESEND_LOOK`]
    /// for each call. Nothing of it counts in the two rates above.
    pub resend_rate: u32,
    /// Deliveries that wait for one subscription. The next one starts as a dead letter.
    pub waiting: u32,
    /// The most subscriptions that one event goes to. With more the whole publish is refused, so that
    /// no receiver misses an event without a word.
    pub fanout: u32,
    /// What the tenant may store.
    pub tenant_bytes: i64,
    /// When all tenants together store this much, a tenant may store only 1/16 of it.
    pub platform_bytes: i64,
}

impl EventLimits {
    pub fn of(plan: Plan) -> Self {
        const MIB: i64 = 1024 * 1024;
        Self {
            app_rate: 600,
            tenant_rate: 1200,
            resend_rate: 1200,
            waiting: 10_000,
            // A deploy allows 20 for a topic; deploys at the same time can pass that by a few. So 50
            // is out of reach in normal use, and bounds the rows and locks of one transaction.
            fanout: 50,
            tenant_bytes: match plan {
                Plan::Free => 16 * MIB,
                Plan::Personal => 64 * MIB,
                Plan::Team => 256 * MIB,
            },
            platform_bytes: 2048 * MIB,
        }
    }

    /// The storage cap of a tenant while all tenants together store `total`.
    fn bytes(&self, total: i64) -> i64 {
        if total >= self.platform_bytes {
            self.tenant_bytes.min(total / 16)
        } else {
            self.tenant_bytes
        }
    }
}

// -------------------------------------------------------------------------------------- types

/// Where the events of a subscription come from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EventSource {
    /// Another app's `events` API, with the scopes that the binding has.
    App {
        app: NodeId,
        api: String,
        scopes: Vec<String>,
    },
    /// Ruum's own events of a file or folder and all below it.
    Node(NodeId),
}

impl EventSource {
    fn target(&self) -> NodeId {
        match self {
            EventSource::App { app, .. } => *app,
            EventSource::Node(node) => *node,
        }
    }

    fn api(&self) -> Option<&str> {
        match self {
            EventSource::App { api, .. } => Some(api),
            EventSource::Node(_) => None,
        }
    }

    /// The scopes that the binding has; Ruum's own events have none.
    fn scopes(&self) -> &[String] {
        match self {
            EventSource::App { scopes, .. } => scopes,
            EventSource::Node(_) => &[],
        }
    }
}

/// An active binding of a live app, as the subscriptions need it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldBinding {
    pub name: String,
    pub source: EventSource,
}

/// Whose subscriptions [`EventStore::subscriptions`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionsOf {
    /// What this app receives.
    Receiver(NodeId),
    /// Who receives events of this app.
    Publisher(NodeId),
}

/// A subscription that a live app should have ([`EventStore::set_subscriptions`]). Its key is all
/// but the scopes: a binding name with another target is another subscription.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WantedSubscription {
    pub binding: String,
    /// A topic, or a pattern that ends in `.*`.
    pub topic: String,
    pub source: EventSource,
}

impl WantedSubscription {
    fn key(&self) -> (&str, &str, NodeId, Option<&str>) {
        let source = &self.source;
        (&self.binding, &self.topic, source.target(), source.api())
    }

    /// The scopes of this subscription that one of `held` still has, or `None` when no binding holds
    /// it any more.
    fn still_held(&self, held: &[HeldBinding]) -> Option<Vec<String>> {
        let (binding, _, target, api) = self.key();
        let same: Vec<&HeldBinding> = held
            .iter()
            .filter(|h| h.name == binding && h.source.target() == target && h.source.api() == api)
            .collect();
        (!same.is_empty()).then(|| {
            let has = |s: &&String| same.iter().any(|h| h.source.scopes().contains(s));
            self.source.scopes().iter().filter(has).cloned().collect()
        })
    }
}

/// An event with sealed content, as a store takes it.
#[derive(Clone)]
pub struct NewEvent {
    pub tenant: TenantId,
    /// The publishing app.
    pub app: NodeId,
    pub id: Uuid,
    pub topic: String,
    /// The scope of the topic in the live manifest of the publisher.
    pub scope: String,
    pub on_behalf_of: Option<UserId>,
    /// The publisher's `traceparent`.
    pub trace: Option<String>,
    /// Sealed by [`AppEvents`].
    pub content: Vec<u8>,
    /// Keyed hashes of the idempotency key, and of the topic with the content.
    pub key_hash: Option<[u8; 32]>,
    pub content_hash: [u8; 32],
}

/// The answer of [`EventStore::publish`]. Every answer but `Accepted` and `MakingRoom` wrote nothing,
/// and only `Accepted` counts in the rates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Published {
    /// Stored, with one delivery for each subscriber. Without a subscriber nothing is stored but
    /// the count of the rate. `repeated`: the first answer to the same key, given again.
    Accepted {
        event: Uuid,
        subscribers: u32,
        repeated: bool,
    },
    /// The publishing app does not exist (any more).
    NoApp,
    /// Too many events of the app or the tenant: try again after this time.
    RateLimited(Duration),
    /// The key was used in the last 24 hours with another topic or content.
    KeyReused,
    /// The tenant's storage is full of events that wait or failed for good, and of idempotency keys:
    /// all settled events together do not free enough for this event.
    StorageFull,
    /// More than [`EventLimits::fanout`] subscriptions match.
    TooManySubscribers,
    /// The event is not stored. This call removed old settled events, up to its limit, but there are
    /// more, and the event needs more room: try again at once.
    MakingRoom,
}

/// A stored event.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredEvent {
    pub id: Uuid,
    pub app: NodeId,
    pub topic: String,
    pub scope: String,
    pub on_behalf_of: Option<UserId>,
    pub trace: Option<String>,
    pub published_at: OffsetDateTime,
    /// Sealed: [`AppEvents::open`].
    pub content: Vec<u8>,
}

/// What a delivery brings.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Item {
    Event(StoredEvent),
    /// The place in the journal of one of Ruum's own events.
    Journal(i64),
}

/// A leased delivery: who holds `claim` may start and end it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lease {
    pub tenant: TenantId,
    pub subscription: Uuid,
    pub delivery: Uuid,
    pub claim: Uuid,
}

/// A claimed delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub lease: Lease,
    /// The receiving app.
    pub app: NodeId,
    pub binding: String,
    pub topic: String,
    pub target: NodeId,
    /// Failures so far that counted.
    pub attempts: u32,
    /// A trial of a paused subscription.
    pub trial: bool,
    pub replay: bool,
}

/// What a round of claims may take.
#[derive(Clone, Copy, Debug)]
pub struct ClaimRound {
    /// The most deliveries of the round.
    pub limit: u32,
    /// The most leased deliveries of one tenant.
    pub tenant_leases: u32,
    pub lease: Duration,
    /// Where the last round stopped.
    pub after: Option<TenantId>,
}

/// The event of a held delivery, without its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldEvent {
    pub id: Uuid,
    /// The publishing app.
    pub app: NodeId,
    pub topic: String,
    pub scope: String,
    /// When it was published, by the clock of the store: read after the locks of its subscriptions, so it is
    /// later than the start of their bindings. Redelivery and replay never change it.
    pub published_at: OffsetDateTime,
}

/// A leased delivery as it stands ([`EventStore::held`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    /// The receiving app.
    pub app: NodeId,
    /// The subscription, with its pattern and the scopes in its row.
    pub subscription: WantedSubscription,
    pub active: bool,
    /// Failures so far that counted.
    pub attempts: u32,
    pub replay: bool,
    pub started: bool,
    /// The lease ran out, and no round of claims has ended it yet.
    pub expired: bool,
    /// `None` for a place in the journal.
    pub event: Option<HeldEvent>,
}

/// How a try ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The receiver answered with a `2xx`.
    Delivered,
    Failed {
        status: Option<u16>,
        /// One lower-case word (`status`, `timeout`, `no_answer`).
        reason: &'static str,
        retry_after: Option<Duration>,
    },
    /// The app was not called: no attempt counts. `crashed`: it does not start, so the waits
    /// double; else (a fault of Ruum) they stay short.
    NotReady { crashed: bool },
    /// The app may not get it now (in the trash, suspended, over its cap, no relationship): no attempt
    /// counts, and the waits double up to [`LONGEST_LOOK`].
    OnHold,
    /// The live manifest has no such subscription any more.
    SubscriptionEnded,
    /// The app may not see the node (any more).
    NotVisible,
    /// The event was published before the present binding was made: the app had no right to it all the
    /// time since then. A delivery that a person sent again is no exception.
    BeforeBinding,
    /// The server stops, or lost the answer of the start: nobody called the app, and the delivery goes
    /// back into the queue as it was.
    GivenBack,
}

/// The states of a delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DeliveryState {
    Waiting,
    Leased,
    Delivered,
    Dead,
    Dropped,
}

impl DeliveryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Leased => "leased",
            Self::Delivered => "delivered",
            Self::Dead => "dead",
            Self::Dropped => "dropped",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        [
            Self::Waiting,
            Self::Leased,
            Self::Delivered,
            Self::Dead,
            Self::Dropped,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
        .ok_or_else(|| Error::Internal("app events: an unknown delivery state".into()))
    }

    /// Whether the event must stay for this delivery.
    fn holds_event(self) -> bool {
        matches!(self, Self::Waiting | Self::Leased | Self::Dead)
    }
}

/// The answer of [`EventStore::done`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Done {
    pub state: DeliveryState,
    /// The subscription has another delivery that is due.
    pub more: bool,
    /// This outcome paused the subscription.
    pub paused: bool,
}

/// A started delivery whose lease ran out: a try of this app that nobody reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LostTry {
    pub tenant: TenantId,
    /// The receiving app.
    pub app: NodeId,
}

/// The store of app events. Every method but those marked "all tenants" names its tenant.
#[async_trait]
pub trait EventStore: Send + Sync {
    /// Where the audit entries of [`Self::publish`] go. The Postgres store writes them in its own
    /// transaction and ignores this.
    fn set_audit(&self, _log: Arc<dyn AuditLog>) {}

    /// Makes the active subscriptions of the app exactly `wanted`. One that stays keeps its waiting
    /// deliveries and its position; one that is gone ends; an ended one that comes back starts from
    /// now. One whose publishing app does not exist is left out. No two of `wanted` may have the same
    /// key. How many are active.
    async fn set_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        wanted: &[WantedSubscription],
    ) -> Result<u32>;

    /// Ends the active subscriptions of the app that none of `held`, its bindings, holds any more,
    /// and takes the scopes away that their binding lost. It never starts or widens one. How many it
    /// changed.
    async fn keep_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        held: &[HeldBinding],
    ) -> Result<u32>;

    /// The active subscriptions of an app or to an app, each with the receiving app, in the order of
    /// their IDs.
    async fn subscriptions(
        &self,
        tenant: TenantId,
        of: SubscriptionsOf,
    ) -> Result<Vec<(NodeId, WantedSubscription)>>;

    /// The apps after `after` that have an active subscription, in ID order.
    async fn subscribed_apps(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>>;

    /// Accepts an event: counts it, makes room if need be, and stores it with one delivery for each
    /// active subscription that matches its topic and scope, in one transaction. One call removes
    /// about [`BATCH`] rows for room. When the cap fell far below what is stored (a smaller plan),
    /// that is not enough: then the event is accepted when it takes no more than the call freed, so
    /// the storage comes down, or at least does not grow. An event for a person that is stored writes
    /// one audit entry; a repeated one, or one without a subscriber, writes none.
    async fn publish(&self, event: &NewEvent, limits: &EventLimits) -> Result<Published>;

    /// Leases due deliveries, at most one of each subscription (all tenants, in turns). Leases that
    /// ran out end first. Also where the next round goes on (`None`: at the start). A delivery whose
    /// scope the binding lost is not leased: it ends as a dead letter (`subscription_ended`).
    async fn claim(&self, round: &ClaimRound) -> Result<(Vec<Claimed>, Option<TenantId>)>;

    /// The leased delivery as it stands, or `None` when the lease is not the current one. It changes
    /// nothing.
    async fn held(&self, lease: &Lease) -> Result<Option<Held>>;

    /// Starts a claimed delivery and extends its lease: once for each claim, and only while the
    /// subscription is active and its binding has the scope of the event.
    async fn start(&self, lease: &Lease, extend: Duration) -> Result<Option<Item>>;

    /// Ends a try. `None`: the lease is not the current one any more, and nothing changed. A lease
    /// that ran out is the current one until a round of claims ends it: nobody else has the
    /// delivery until then, and to take the late answer saves the receiver a repeat.
    async fn done(&self, lease: &Lease, outcome: Outcome) -> Result<Option<Done>>;

    /// One step of the clean-up of a tenant: about `limit` rows. How many rows it changed; less
    /// than `limit` means that nothing is left to do.
    async fn clean(&self, tenant: TenantId, limit: u32) -> Result<u32>;

    /// The tenants after `after` that store something, in ID order (all tenants).
    async fn stored_tenants(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<TenantId>>;

    /// One step of the purge of an app: what it published, and what it receives. How many rows it
    /// deleted; 0 means that nothing is left.
    async fn purge_app(&self, tenant: TenantId, app: NodeId, limit: u32) -> Result<u32>;

    /// Removes the person from the stored events of the tenant, at most `limit` at a time, and
    /// keeps the ID out of later ones for [`ERASED_KEPT`]. How many events it changed.
    async fn erase_person(&self, tenant: TenantId, user: UserId, limit: u32) -> Result<u32>;

    /// Goes on with the erasures that removed members and deleted accounts left (all tenants), over
    /// at most `budget` tenants, and forgets old marks. Whether some are not finished.
    async fn erase_pending(&self, budget: u32) -> Result<bool>;

    /// The subscriptions that the app receives with, the active ones first (card R-6d1).
    async fn list_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<resend::SubscriptionRow>>;

    /// The deliveries of a subscription of the app, the newest first, without those that Ruum dropped and
    /// those of Ruum's own events. `None`: the app has no such subscription.
    async fn list_deliveries(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
        state: Option<resend::ListedState>,
        page: PageRequest,
    ) -> Result<Option<Page<resend::DeliveryRow>>>;

    /// Redelivers, replays or discards in one transaction, with one journal entry by the person of `ctx`
    /// when it changed something ([`resend`] has the rules). `starts`: the active bindings of the app, which
    /// bound what is sent again. The checks of the person are the caller's.
    async fn act(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        action: &resend::Action,
        starts: &[resend::BindingStart],
        limits: &EventLimits,
    ) -> Result<resend::Acted>;

    /// What this process counted for the alarms ([`watch`]).
    fn counters(&self) -> &watch::Counters;

    /// The started deliveries whose lease the rounds of this process ended since the last call, for the
    /// meter of tries.
    fn take_lost_tries(&self) -> Vec<LostTry>;

    /// The state of the delivery over all tenants, for the alarms: sums only, no name of anybody.
    async fn gauges(&self) -> Result<watch::Gauges>;

    /// What the tenant stores: the bytes that its cap counts.
    async fn stored(&self, tenant: TenantId) -> Result<i64>;

    /// The same for each app: the content of its events and [`ROW_BYTES`] for each of them and of their
    /// deliveries. A delivery of Ruum's own event is its receiver's.
    async fn stored_by_app(&self, tenant: TenantId) -> Result<Vec<(NodeId, i64)>>;

    /// Queues a mail to the people who run a space when what no publish can free is over 80 % of its cap
    /// (events that wait or are dead letters), at most once in [`WARN_EVERY`] for each space (all tenants).
    /// Delivered events do not count: a space that publishes much is always full of them, and nobody has to do
    /// anything. How many spaces. A store without a mail outbox
    /// tells nobody.
    async fn warn_filling(&self) -> Result<u32> {
        Ok(0)
    }
}

// -------------------------------------------------------------------------------------- rules

/// Whether `content` and `key` are what the contract allows: a JSON object of at most
/// [`MAX_PROPERTIES`] properties, and 1 to [`MAX_KEY`] visible ASCII characters. The reason has nothing
/// of the content.
pub fn check_event(content: &[u8], key: Option<&str>) -> std::result::Result<(), &'static str> {
    let content: serde_json::Value =
        serde_json::from_slice(content).map_err(|_| "the event is not JSON")?;
    let object = content.as_object().ok_or("the event is a JSON object")?;
    if object.len() > MAX_PROPERTIES {
        return Err("the event has more than 200 properties");
    }
    let good =
        |k: &str| (1..=MAX_KEY).contains(&k.len()) && k.bytes().all(|b| (b'!'..=b'~').contains(&b));
    if !key.is_none_or(good) {
        return Err("the Idempotency-Key has 1 to 128 visible ASCII characters");
    }
    Ok(())
}

/// Whether `trace` is a `traceparent` of version 00 that names a trace.
pub fn is_trace(trace: &str) -> bool {
    let parts: Vec<&str> = trace.split('-').collect();
    let hex = |s: &str, n: usize| {
        s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let named = |s: &str| s.bytes().any(|b| b != b'0');
    matches!(parts[..], ["00", trace, span, flags]
        if hex(trace, 32) && hex(span, 16) && hex(flags, 2) && named(trace) && named(span))
}

/// The audit entry of an event for a person: the publishing app is the actor. `person` is `None` when
/// the person was erased meanwhile.
fn audit_entry(e: &NewEvent, person: Option<UserId>, subscribers: u32) -> (Context, NewAuditEntry) {
    let ctx = Context {
        tenant: e.tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: PrincipalId(e.app.0),
            },
            on_behalf_of: person,
        },
        scope: None,
        idempotency_key: None,
    };
    let entry = NewAuditEntry::new(crate::audit::events::actions::APP_EVENT_PUBLISHED)
        .target("app", e.app)
        .data(serde_json::json!({
            "event": e.id,
            "topic": e.topic,
            "subscribers": subscribers,
        }));
    (ctx, entry)
}

/// 80 % of a cap of storage.
fn nearly(cap: i64) -> i64 {
    cap / 5 * 4
}

/// Whether a publish took the storage of a tenant over 80 % of its cap.
fn fills_up(before: i64, after: i64, cap: i64) -> bool {
    let limit = nearly(cap);
    before < limit && after >= limit
}

/// Says once that the storage of a tenant passed 80 % of its cap, and again when it does so again. The
/// people of the space get a mail when it is not delivered events ([`EventStore::warn_filling`]).
fn warn_when_filling(tenant: TenantId, before: i64, after: i64, cap: i64) {
    if fills_up(before, after, cap) {
        tracing::warn!(
            target: "ruum::app_events",
            tenant = %tenant,
            stored_bytes = after,
            cap_bytes = cap,
            "the stored app events of a space passed 80 % of its room; when it is full, its apps \
             cannot publish"
        );
    }
}

/// What a publish does after it looked for room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Room {
    /// Removes what it chose, and stores the event.
    Store,
    /// Removes what it chose, and does not store the event.
    MakeMore,
    /// Changes nothing.
    Full,
}

/// The settled events that a publish chose free `freed` bytes. It must free `need` bytes to end below
/// the cap, and adds `cost`: when `need` is more than that, the storage is above the cap already, and
/// it is enough that it does not grow. `more`: the search stopped at its limit, and other settled
/// events are left.
fn room(need: i64, cost: i64, freed: i64, more: bool) -> Room {
    if freed >= need.min(cost) {
        Room::Store
    } else if more {
        Room::MakeMore
    } else {
        Room::Full
    }
}

/// Whether a subscription to `pattern` gets `topic`. `orders.*` means one or more further parts.
pub fn matches(pattern: &str, topic: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => topic.len() > prefix.len() && topic.starts_with(prefix),
        None => pattern == topic,
    }
}

/// `FIRST_HOLD`, doubled `times` times, at most [`LONGEST_HOLD`].
fn hold(times: u32) -> Duration {
    (FIRST_HOLD * (1 << times.min(10))).min(LONGEST_HOLD)
}

/// The wait after the `attempts`th failure. `jitter` in 0..1 adds up to 20 %.
fn retry_wait(attempts: u32, retry_after: Option<Duration>, jitter: f64) -> Duration {
    let i = (attempts.max(1) as usize - 1).min(RETRY_SECS.len() - 1);
    let wait = Duration::from_secs(RETRY_SECS[i]).mul_f64(1.0 + 0.2 * jitter.clamp(0.0, 1.0));
    wait.max(retry_after.unwrap_or_default().min(LONGEST_HOLD))
}

/// A started delivery whose server never came back: it counts as a failure, so an event that
/// always stops its server becomes a dead letter too.
const LEASE_RAN_OUT: Outcome = Outcome::Failed {
    status: None,
    reason: "lease_ran_out",
    retry_after: None,
};

/// The part of a subscription that a try changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Health {
    /// The events of the last failures without a success between, at most [`PAUSE_AFTER`].
    failed: Vec<Uuid>,
    /// Above 0: paused.
    pauses: u32,
    looks: u32,
    until: Option<OffsetDateTime>,
}

/// The part of a leased delivery that a try changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Try {
    /// The event, or the delivery itself for a place in the journal.
    event: Uuid,
    state: DeliveryState,
    attempts: u32,
    trial: bool,
    next_try: OffsetDateTime,
    last_try: Option<OffsetDateTime>,
    status: Option<u16>,
    reason: Option<String>,
    finished_at: Option<OffsetDateTime>,
}

impl Try {
    /// A delivery that waits for its first try.
    fn new(event: Uuid, now: OffsetDateTime) -> Self {
        Self {
            event,
            state: DeliveryState::Waiting,
            attempts: 0,
            trial: false,
            next_try: now,
            last_try: None,
            status: None,
            reason: None,
            finished_at: None,
        }
    }

    fn finish(&mut self, state: DeliveryState, reason: Option<&str>, now: OffsetDateTime) {
        self.state = state;
        self.finished_at = Some(now);
        self.reason = reason.map(str::to_owned);
    }
}

/// Ends the try of a leased delivery (section 3.6 of the design). Whether it paused the
/// subscription.
fn settle(h: &mut Health, d: &mut Try, outcome: Outcome, now: OffsetDateTime, jitter: f64) -> bool {
    let trial = std::mem::take(&mut d.trial);
    d.state = DeliveryState::Waiting;
    match outcome {
        Outcome::Delivered => {
            (d.last_try, d.status) = (Some(now), None);
            d.finish(DeliveryState::Delivered, None, now);
            *h = Health::default();
        }
        Outcome::SubscriptionEnded => {
            d.finish(DeliveryState::Dead, Some("subscription_ended"), now);
        }
        Outcome::NotVisible => d.finish(DeliveryState::Dropped, Some("not_visible"), now),
        Outcome::BeforeBinding => d.finish(DeliveryState::Dropped, Some("before_binding"), now),
        Outcome::GivenBack => {}
        Outcome::NotReady { crashed } => {
            d.reason = Some("not_ready".into());
            let wait = hold(if crashed { h.looks } else { 0 });
            h.looks = if crashed { h.looks + 1 } else { 0 };
            h.until = Some(now + wait);
        }
        Outcome::OnHold => {
            d.reason = Some("not_ready".into());
            h.until = Some(now + hold(h.looks).min(LONGEST_LOOK));
            h.looks = h.looks.saturating_add(1).min(LOOKS);
        }
        Outcome::Failed {
            status,
            reason,
            retry_after,
        } => {
            (d.last_try, d.status) = (Some(now), status);
            d.reason = Some(reason.to_owned());
            h.looks = 0;
            if trial {
                h.until = Some(now + hold(h.pauses));
                h.pauses += 1;
                return false;
            }
            d.attempts += 1;
            if d.attempts >= MAX_ATTEMPTS {
                d.finish(DeliveryState::Dead, Some(reason), now);
            } else {
                d.next_try = now + retry_wait(d.attempts, retry_after, jitter);
            }
            h.failed.push(d.event);
            if h.failed.len() > PAUSE_AFTER {
                h.failed.remove(0);
            }
            let mut different = h.failed.clone();
            different.sort_unstable();
            different.dedup();
            if different.len() >= PAUSE_AFTER {
                h.until = Some(now + hold(0));
                h.pauses = 1;
                return true;
            }
        }
    }
    false
}

/// Counts one more event in a publish window: the new window, or how long to wait.
fn count(
    window: (OffsetDateTime, u32),
    cap: u32,
    now: OffsetDateTime,
) -> std::result::Result<(OffsetDateTime, u32), Duration> {
    count_many(window, cap, now, 1)
}

/// Counts `more` events that one call sends again: it needs a window with room, and may then pass the cap,
/// so that nothing else comes until the window ends.
fn count_many(
    window: (OffsetDateTime, u32),
    cap: u32,
    now: OffsetDateTime,
    more: u32,
) -> std::result::Result<(OffsetDateTime, u32), Duration> {
    let (at, n) = window;
    let end = at + RATE_WINDOW;
    if now >= end || now < at {
        return if cap == 0 {
            Err(RATE_WINDOW)
        } else {
            Ok((now, more))
        };
    }
    if n >= cap {
        return Err(Duration::try_from(end - now)
            .unwrap_or_default()
            .max(Duration::from_secs(1)));
    }
    Ok((at, n.saturating_add(more)))
}

/// The cap for the events of a redelivery or replay, whose own look ([`RESEND_LOOK`]) is in the window
/// already.
fn resend_cap(limits: &EventLimits) -> u32 {
    limits.resend_rate.saturating_add(RESEND_LOOK)
}

/// Orders the due subscriptions of the tenants that a round visited: the first of every tenant
/// before a second one of any, at most `limit`. Also where the next round goes on: after
/// `visited`, or after the last tenant that got one when the cut left tenants without any.
fn in_turns(
    due: Vec<(TenantId, Uuid)>,
    limit: usize,
    visited: Option<TenantId>,
) -> (Vec<(TenantId, Uuid)>, Option<TenantId>) {
    let (mut last, mut rank) = (None, 0usize);
    let mut ranked: Vec<(usize, TenantId, Uuid)> = due
        .into_iter()
        .map(|(t, s)| {
            rank = if last == Some(t) { rank + 1 } else { 0 };
            last = Some(t);
            (rank, t, s)
        })
        .collect();
    ranked.sort_by_key(|(rank, t, _)| (*rank, *t));
    let cut_first = ranked.get(limit).is_some_and(|(rank, ..)| *rank == 0);
    ranked.truncate(limit);
    let next = match ranked.last() {
        Some((_, t, _)) if cut_first => Some(*t),
        _ => visited,
    };
    (ranked.into_iter().map(|(_, t, s)| (t, s)).collect(), next)
}

/// Where the next round goes on when this one has no time for `due[i]` and what follows: after the last
/// tenant that had its turn while not every tenant had one, else at `next`.
fn cut_at(due: &[(TenantId, Uuid)], i: usize, next: Option<TenantId>) -> Option<TenantId> {
    let first_turn = due[..=i].windows(2).all(|w| w[0].0 < w[1].0);
    if first_turn && i > 0 {
        Some(due[i - 1].0)
    } else {
        next
    }
}

// ------------------------------------------------------------------------------------- content

impl std::fmt::Debug for NewEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewEvent")
            .field("id", &self.id)
            .field("topic", &self.topic)
            .field("len", &self.content.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for StoredEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredEvent")
            .field("id", &self.id)
            .field("topic", &self.topic)
            .field("len", &self.content.len())
            .finish_non_exhaustive()
    }
}

/// An event before it is sealed.
#[derive(Clone, Copy)]
pub struct PlainEvent<'a> {
    pub tenant: TenantId,
    pub app: NodeId,
    pub topic: &'a str,
    pub scope: &'a str,
    pub content: &'a [u8],
    pub idempotency_key: Option<&'a str>,
    pub on_behalf_of: Option<UserId>,
    pub trace: Option<&'a str>,
}

/// The store together with the keys that seal the content.
#[derive(Clone)]
pub struct AppEvents {
    pub store: Arc<dyn EventStore>,
    keys: Arc<TenantKeys>,
}

impl AppEvents {
    pub fn new(store: Arc<dyn EventStore>, keys: Arc<TenantKeys>) -> Self {
        Self { store, keys }
    }

    /// Seals the event and publishes it. While the store makes room it is tried again, at most
    /// `ROOM_TRIES` times. The checks of the topic, the token and the live app are the caller's
    /// ([`crate::apps::runtime_api::RuntimeApiService::publish_event`]).
    pub async fn publish(&self, e: PlainEvent<'_>, limits: &EventLimits) -> Result<Published> {
        if e.content.len() > MAX_CONTENT {
            return Err(Error::api(
                ErrorCode::PayloadTooLarge,
                "the event is larger than 256 KiB",
            ));
        }
        let keys = self.keys.app_event_keys(e.tenant).await?;
        let id = Uuid::now_v7();
        let app = e.app.0;
        let sealed = NewEvent {
            tenant: e.tenant,
            app: e.app,
            id,
            topic: e.topic.to_owned(),
            scope: e.scope.to_owned(),
            on_behalf_of: e.on_behalf_of,
            trace: e.trace.map(str::to_owned),
            content: seal(&keys, e.tenant, e.app, id, e.content)?,
            key_hash: e
                .idempotency_key
                .map(|k| keys.hash("key", &[app.as_bytes(), k.as_bytes()])),
            content_hash: keys.hash("content", &[app.as_bytes(), e.topic.as_bytes(), e.content]),
        };
        let began = Instant::now();
        let mut tries = 1;
        loop {
            let answer = self.store.publish(&sealed, limits).await?;
            let again = answer == Published::MakingRoom
                && tries < ROOM_TRIES
                && began.elapsed() < ROOM_TIME;
            if !again {
                return Ok(answer);
            }
            tries += 1;
        }
    }

    /// The content of a stored event.
    pub async fn open(&self, tenant: TenantId, event: &StoredEvent) -> Result<Vec<u8>> {
        let keys = self.keys.app_event_keys(tenant).await?;
        open_with(&keys, tenant, event).ok_or_else(not_opened)
    }
}

/// The content of a stored event, or `None` when it does not open with the keys of its tenant.
fn open_with(keys: &AppEventKeys, tenant: TenantId, event: &StoredEvent) -> Option<Vec<u8>> {
    let (nonce, sealed) = event.content.split_first_chunk::<NONCE>()?;
    let aad = aad(tenant, event.app, event.id);
    let payload = Payload {
        msg: sealed,
        aad: aad.as_bytes(),
    };
    Aes256Gcm::new(keys.sealing().into())
        .decrypt(&Nonce::from(*nonce), payload)
        .ok()
}

const NONCE: usize = 12;

fn not_opened() -> Error {
    Error::Internal("app events: the content of an event does not open".into())
}

/// Binds sealed content to its event, so that it does not open in the row of another one.
fn aad(tenant: TenantId, app: NodeId, event: Uuid) -> String {
    format!("ruum-app-event:v1:{tenant}:{app}:{event}")
}

fn seal(
    keys: &AppEventKeys,
    tenant: TenantId,
    app: NodeId,
    event: Uuid,
    content: &[u8],
) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE];
    rand::fill(&mut nonce[..]);
    let sealed = Aes256Gcm::new(keys.sealing().into())
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: content,
                aad: aad(tenant, app, event).as_bytes(),
            },
        )
        .map_err(|_| Error::Internal("app events: the content could not be sealed".into()))?;
    let mut out = Vec::with_capacity(NONCE + sealed.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

// --------------------------------------------------------------------------------------- purge

/// Deletes the events, subscriptions and deliveries of a purged app before its row goes.
pub(crate) struct EventPurge(pub Arc<dyn EventStore>);

#[async_trait]
impl super::provider::PurgeHook for EventPurge {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        while self.0.purge_app(tenant, app, BATCH).await? > 0 {}
        Ok(())
    }
}

/// Takes a removed member out of the stored events of the tenant, in a server without Postgres.
pub(crate) struct EventPeople(pub Arc<dyn EventStore>);

#[async_trait]
impl crate::tenants::MemberCleanup for EventPeople {
    async fn member_removed(&self, ctx: &Context, user: UserId) -> Result<()> {
        while self.0.erase_person(ctx.tenant, user, BATCH).await? >= BATCH {}
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_a_small_object_with_a_visible_key() {
        assert_eq!(check_event(b"{\"a\": 1}", None), Ok(()));
        assert_eq!(check_event(b"{}", Some("order-1!~")), Ok(()));
        assert_eq!(check_event(b"{}", Some(&"k".repeat(MAX_KEY))), Ok(()));
        let long = "k".repeat(MAX_KEY + 1);
        for key in ["", "a b", "\u{e4}", "a\n", long.as_str()] {
            assert!(check_event(b"{}", Some(key)).is_err(), "{key:?}");
        }
        let many = |n: usize| {
            let all: serde_json::Map<_, _> = (0..n).map(|i| (format!("k{i}"), i.into())).collect();
            serde_json::Value::Object(all).to_string()
        };
        assert_eq!(check_event(many(MAX_PROPERTIES).as_bytes(), None), Ok(()));
        assert!(check_event(many(MAX_PROPERTIES + 1).as_bytes(), None).is_err());
        for bad in [
            &b"marker"[..],
            b"[1]",
            b"{\"marker\": }",
            b"{\"a\": \"\xff\"}",
            b"",
        ] {
            let why = check_event(bad, None).unwrap_err();
            assert!(!why.contains("marker"));
        }
    }

    #[test]
    fn only_a_whole_trace_is_kept() {
        let good = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        assert!(is_trace(good));
        for bad in [
            "",
            "marker",
            &good.to_uppercase(),
            &good[..54],
            &good.replace("00-0", "01-0"),
            &format!("{good}-00"),
            "00-00000000000000000000000000000000-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01",
        ] {
            assert!(!is_trace(bad), "{bad}");
        }
    }

    #[test]
    fn the_warning_comes_once_at_80_percent() {
        assert!(!fills_up(0, 79, 100));
        assert!(fills_up(79, 80, 100));
        assert!(fills_up(0, 100, 100));
        assert!(!fills_up(80, 90, 100));
        assert!(!fills_up(90, 70, 100));
    }

    const NOW: OffsetDateTime = time::macros::datetime!(2026-12-29 10:00 UTC);
    const FAILED: Outcome = Outcome::Failed {
        status: Some(500),
        reason: "status",
        retry_after: None,
    };

    fn leased(event: Uuid) -> Try {
        Try {
            event,
            state: DeliveryState::Leased,
            attempts: 0,
            trial: false,
            next_try: NOW,
            last_try: None,
            status: None,
            reason: None,
            finished_at: None,
        }
    }

    #[test]
    fn patterns_match_further_parts_only() {
        for (pattern, topic, yes) in [
            ("orders.created", "orders.created", true),
            ("orders.created", "orders.created.eu", false),
            ("orders.*", "orders.created", true),
            ("orders.*", "orders.created.eu", true),
            ("orders.*", "orders", false),
            ("orders.*", "orders.", false),
            ("orders.*", "orders_eu.created", false),
        ] {
            assert_eq!(matches(pattern, topic), yes, "{pattern} {topic}");
        }
    }

    #[test]
    fn a_bad_event_alone_is_dead_after_ten_tries_in_about_23_hours() {
        for (jitter, hours) in [(0.0, 23.0), (1.0, 27.6)] {
            let (mut h, mut d) = (Health::default(), leased(Uuid::now_v7()));
            let mut now = NOW;
            for n in 1..=MAX_ATTEMPTS {
                d.state = DeliveryState::Leased;
                assert!(!settle(&mut h, &mut d, FAILED, now, jitter), "no pause");
                assert_eq!(d.attempts, n);
                assert_eq!(d.state == DeliveryState::Dead, n == MAX_ATTEMPTS);
                now = d.next_try;
            }
            let took = (d.finished_at.unwrap() - NOW).as_seconds_f64() / 3600.0;
            assert!((took - hours).abs() < 0.5, "{took} hours");
        }
    }

    #[test]
    fn five_different_events_pause_and_trials_count_no_attempt() {
        let mut h = Health::default();
        for n in 1..=5 {
            let mut d = leased(Uuid::now_v7());
            assert_eq!(settle(&mut h, &mut d, FAILED, NOW, 0.0), n == 5);
        }
        assert_eq!((h.pauses, h.until), (1, Some(NOW + FIRST_HOLD)));
        for wait in [60, 120, 240, 480, 960, 1920, 3600, 3600] {
            let mut d = leased(Uuid::now_v7());
            d.trial = true;
            settle(&mut h, &mut d, FAILED, NOW, 0.0);
            assert_eq!((d.attempts, d.state), (0, DeliveryState::Waiting));
            assert_eq!(h.until, Some(NOW + Duration::from_secs(wait)));
        }
        let mut d = leased(Uuid::now_v7());
        d.trial = true;
        settle(&mut h, &mut d, Outcome::Delivered, NOW, 0.0);
        assert_eq!(h, Health::default());
        assert_eq!(d.state, DeliveryState::Delivered);
    }

    #[test]
    fn an_app_that_is_not_ready_waits_without_an_attempt() {
        let (mut h, mut d) = (Health::default(), leased(Uuid::now_v7()));
        for wait in [30, 60, 120, 240, 480, 960, 1920, 3600, 3600] {
            settle(
                &mut h,
                &mut d,
                Outcome::NotReady { crashed: true },
                NOW,
                0.0,
            );
            assert_eq!(h.until, Some(NOW + Duration::from_secs(wait)));
        }
        settle(
            &mut h,
            &mut d,
            Outcome::NotReady { crashed: false },
            NOW,
            0.0,
        );
        assert_eq!(h.until, Some(NOW + FIRST_HOLD));
        assert_eq!((d.attempts, d.state), (0, DeliveryState::Waiting));
    }

    /// Point 10 of section 18 of the design: an app in the trash is not looked at twice a minute for days.
    #[test]
    fn an_app_that_may_not_run_is_looked_at_less_and_less_often() {
        let (mut h, mut d) = (Health::default(), leased(Uuid::now_v7()));
        for wait in [30, 60, 120, 240, 480, 600, 600] {
            settle(&mut h, &mut d, Outcome::OnHold, NOW, 0.0);
            assert_eq!(h.until, Some(NOW + Duration::from_secs(wait)));
        }
        assert_eq!((d.attempts, d.state), (0, DeliveryState::Waiting));
        h.looks = LOOKS;
        settle(&mut h, &mut d, Outcome::OnHold, NOW, 0.0);
        assert_eq!(h.looks, LOOKS);
        settle(&mut h, &mut d, Outcome::Delivered, NOW, 0.0);
        assert_eq!(h, Health::default());
    }

    #[test]
    fn retry_after_is_respected_up_to_an_hour() {
        let wait = |s| retry_wait(1, Some(Duration::from_secs(s)), 0.0).as_secs();
        assert_eq!((wait(0), wait(5), wait(90), wait(9999)), (10, 10, 90, 3600));
    }

    #[test]
    fn the_platform_cap_holds_back_only_large_tenants() {
        let l = EventLimits::of(Plan::Team);
        assert_eq!(l.bytes(l.platform_bytes - 1), l.tenant_bytes);
        assert_eq!(l.bytes(l.platform_bytes), l.platform_bytes / 16);
        let free = EventLimits::of(Plan::Free);
        assert_eq!(free.bytes(l.platform_bytes), free.tenant_bytes);
    }

    #[test]
    fn debug_shows_no_content() {
        let e = StoredEvent {
            // Fixed: a random ID can hold the digits that must not be there.
            id: Uuid::nil(),
            app: NodeId(Uuid::nil()),
            topic: "orders.created".into(),
            scope: "orders.read".into(),
            on_behalf_of: None,
            trace: None,
            published_at: NOW,
            content: b"marker".to_vec(),
        };
        let text = format!("{:?}", Item::Event(e));
        assert!(text.contains("len: 6") && !text.contains("109"), "{text}");
    }
}
