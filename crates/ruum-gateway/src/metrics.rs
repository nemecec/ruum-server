//! Per-deployment server-side HTTP counters for automatic rollback (card W-3c; `docs/STEP3.md`
//! "Deploy, publish, roll back", decision 0006-17).
//!
//! Only **live** deployments are counted, and only after a request passed host resolution and
//! access checks (`check::check`). Browser telemetry (`/.ruum/v1/telemetry`), gateway auth
//! endpoints (`/.ruum/*`), client `4xx` responses (including `4xx` from the app's own handler),
//! body-size refusals (`413`), and platform capacity/hold/availability `503` pages
//! (`Route::OverLimit`, `Route::Starting`, `Route::Busy`, `Route::Unavailable`, WebSocket limits)
//! and the `502` pages of an instance that the platform stopped or could not start
//! (`Route::PlatformFault`, card PUBLISH-2) never count as server-side deployment errors.
//!
//! **Visitors, not requests.** The rollback rule counts visitors, so one visitor can neither
//! force a rollback (a burst of failing or slow requests) nor block one (a flood of good
//! requests). A visitor is a person the workspace itself admitted (an app session that the core
//! marks `admitted`: `use` on the app other than through the `user:*` grant of a `signed_in`
//! publication; the pairwise subject) or a partner key the app issued. All other visitors
//! together are one visitor: anonymous visitors have no credential the gateway can trust (the
//! same rule as the telemetry rate limits), and a signed-in outsider (of a public app, or of a
//! `signed_in` publication) holds just any account, which anyone can make. The gateway keeps a
//! keyed hash of each visitor (a random key per process) in memory only, for one counting slot;
//! it never sends or stores it (privacy, design 8.5, decision 0006-18). Only the number of
//! distinct visitors leaves the process.
//!
//! **People and errors of the app itself.** Each sample also holds how many of the visitors are
//! people (not agents, partner keys or other apps), and how many of these people got a `5xx`
//! answer of the app itself (never the gateway's own `502`/`504`). Only these two numbers can
//! start an automatic rollback (card W-3e). The core takes the largest count of one gateway's slot
//! as the number of visitors, so a person who reaches several gateway replicas still counts once.
//!
//! **Slots and cumulative counts.** A deployment's counting slot starts at its first counted
//! request at this gateway and lasts [`SLOT`] (the watch window after a publish falls in the
//! first slot of the new deployment). The gateway sends each slot's counts so far; the core
//! keeps the largest value it got. So a report that is sent again after a lost answer or a
//! partial failure never counts twice, and the gateway keeps a slot until the core took it.

use crate::Site;
use crate::check::Visitor;
use http::StatusCode;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::GatewayMetricSample;
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;
use time::OffsetDateTime;
use uuid::Uuid;

/// Maximum distinct live deployments kept in memory. When the map is full, the deployment idle
/// for the longest time leaves it (one with nothing left to send first), so a new publish is
/// always counted.
pub const MAX_TRACKED_DEPLOYMENTS: usize = 10_000;
/// Maximum live deployments of one workspace kept in memory, so one workspace's many apps
/// never push out another workspace's counts. More are not counted (with a warning).
pub const MAX_TRACKED_DEPLOYMENTS_PER_TENANT: usize = 1_000;
/// The shortest time between two warnings about deployments that were not counted.
const DROP_WARNING_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// Maximum samples sent in one `POST /internal/gateway/v1/metrics` report (the core's limit).
pub const MAX_FLUSH_BATCH: usize =
    ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_SAMPLES;
/// The most bytes of JSON in one report: the core's limit
/// ([`ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_BYTES`]) less a margin for
/// the report's own fields. A full batch of [`MAX_FLUSH_BATCH`] samples is larger than the
/// core's limit, so the reports are cut by size too (Kimi round 7, finding 1).
pub const MAX_FLUSH_BYTES: usize =
    ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_BYTES - 1024;
/// The length of a counting slot (the same as the core's `rollback::GATEWAY_SLOT`).
pub const SLOT: time::Duration = ruum_core::apps::rollback::GATEWAY_SLOT;
/// Distinct visitors kept per slot; more are not counted (the share stays as it was), except up to
/// [`RESERVED_ERROR_VISITORS_PER_SLOT`] people with an error of the app itself.
pub const MAX_VISITORS_PER_SLOT: usize = 1_000;
/// Distinct visitors kept across all deployments.
pub const MAX_VISITOR_KEYS: usize = 200_000;
/// Distinct visitors kept for the deployments of one workspace, so one workspace (with many
/// partner keys, say) never fills the budget of all (Kimi round 3, finding 1).
pub const MAX_VISITOR_KEYS_PER_TENANT: usize = 20_000;
/// Distinct visitors that every deployment's current slot may keep even when
/// [`MAX_VISITOR_KEYS`] is reached, so other workspaces filling the budget never hide the
/// visitors of a new deployment. Per slot, not per workspace: a workspace's visitors of its
/// older deployments or other apps never use up a new deployment's share (Kimi round 4,
/// finding 1). The workspace's own budget ([`MAX_VISITOR_KEYS_PER_TENANT`]) still applies. The
/// extra memory is bounded by this times [`MAX_TRACKED_DEPLOYMENTS`]: about a million keys of
/// 17 bytes.
pub const RESERVED_VISITOR_KEYS_PER_SLOT: usize = 100;
/// Visitors with a counted server error that every deployment's current slot may keep beyond
/// all budgets but the slot's own ([`MAX_VISITORS_PER_SLOT`]), so neither other workspaces nor
/// the workspace's own good visitors (of this deployment, its older ones or its other apps) hide
/// a real outage: the rule needs only [`ruum_core::apps::rollback::DEFAULT_MIN_ERROR_VISITORS`]
/// (Kimi round 4, finding 1). Only admitted people and partner keys of the deployment's own
/// workspace can get there, and only with a server error of the deployment itself. When the
/// budgets are full this counts error visitors that good visitors past the reserve are not:
/// the share can then come out larger than it is (accepted: it takes at least the floor of
/// real error visitors, and the share of the hour before still has to be beaten).
///
/// People with a `5xx` of the app itself have a second reserve of this size (card W-3e), so a slot
/// keeps at most **twice** this number past the budgets. Visitors of other kinds never use it up, and
/// it holds also when the slot is full ([`MAX_VISITORS_PER_SLOT`]). The extra memory is bounded by
/// twice this times [`MAX_TRACKED_DEPLOYMENTS`].
pub const RESERVED_ERROR_VISITORS_PER_SLOT: u64 = 20;
/// Ended slots that wait to be sent, per deployment; older ones are dropped.
pub const MAX_ENDED_SLOTS: usize = 8;
/// A slot that the core did not take for this long is dropped (the core ignores it anyway).
pub const MAX_SLOT_AGE: time::Duration = ruum_core::apps::rollback::METRICS_RETENTION;

/// The wall clock went back when it is this far before the start of a slot. Less than that is two
/// requests that read the clock at the same time. The core takes slots up to 2 minutes ahead.
const CLOCK_STEP: time::Duration = time::Duration::seconds(5);

/// Who sent a request, for the visitor counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// Every anonymous visitor (one visitor together).
    Anonymous,
    /// A keyed hash of a person whom the workspace admitted.
    Person(u128),
    /// A keyed hash of an agent, a partner key or another app.
    Named(u128),
}

/// What the slot knows of one named visitor.
#[derive(Clone, Copy, Debug)]
struct Seen {
    person: bool,
    /// Got a counted server error.
    error: bool,
    /// Got a `5xx` answer of the app itself.
    app_error: bool,
}

type Key = (TenantId, NodeId, Uuid);

/// The counts of one deployment in one slot.
#[derive(Clone, Debug)]
struct Slot {
    start: OffsetDateTime,
    /// When it started on the clock that only goes forward.
    started: Instant,
    requests: u64,
    upstream_5xx: u64,
    gateway_5xx: u64,
    /// Named visitors of the slot. An ended slot has none; the counts below stay.
    named: HashMap<u128, Seen>,
    visitors: u64,
    error_named: u64,
    /// How many of `visitors` are people.
    people: u64,
    /// People with a `5xx` answer of the app itself.
    error_people: u64,
    anonymous: bool,
    anonymous_error: bool,
    /// Changes so far, and the change count that the core took.
    version: u64,
    sent: u64,
}

impl Slot {
    /// Whether the slot ended: its time is over on either clock, or the wall clock went back.
    fn ended(&self, now: OffsetDateTime, mono: Instant) -> bool {
        self.older(SLOT, now, mono) || now < self.start - CLOCK_STEP
    }

    /// Whether the slot started at least `age` ago on either clock.
    fn older(&self, age: time::Duration, now: OffsetDateTime, mono: Instant) -> bool {
        now >= self.start + age || mono.saturating_duration_since(self.started) >= age
    }

    fn new(start: OffsetDateTime, started: Instant) -> Self {
        Self {
            start,
            started,
            requests: 0,
            upstream_5xx: 0,
            gateway_5xx: 0,
            named: HashMap::new(),
            visitors: 0,
            error_named: 0,
            people: 0,
            error_people: 0,
            anonymous: false,
            anonymous_error: false,
            version: 0,
            sent: 0,
        }
    }

    fn sample(&self, key: &Key) -> GatewayMetricSample {
        GatewayMetricSample {
            tenant_id: key.0,
            app_id: key.1,
            deployment_id: key.2,
            slot_at: self.start,
            requests: self.requests,
            upstream_5xx: self.upstream_5xx,
            gateway_5xx: self.gateway_5xx,
            sources: self.visitors,
            error_sources: self.error_named,
            anonymous: self.anonymous,
            anonymous_error: self.anonymous_error,
            people: self.people,
            error_people: self.error_people,
        }
    }

    /// Notes that the named visitor `id` got an answer. `room` says whether a visitor that the
    /// slot does not know yet may be added. True when it was added.
    fn note(&mut self, id: u128, now: Seen, room: bool) -> bool {
        use std::collections::hash_map::Entry as At;
        let (added, before) = match self.named.entry(id) {
            At::Occupied(mut known) => {
                let before = *known.get();
                let seen = known.get_mut();
                seen.error |= now.error;
                seen.app_error |= now.app_error;
                (false, before)
            }
            At::Vacant(free) if room => {
                free.insert(now);
                self.visitors += 1;
                self.people += u64::from(now.person);
                let before = Seen {
                    error: false,
                    app_error: false,
                    ..now
                };
                (true, before)
            }
            // Full: this visitor is not counted (its requests still are).
            At::Vacant(_) => return false,
        };
        self.error_named += u64::from(now.error && !before.error);
        self.error_people += u64::from(now.person && now.app_error && !before.app_error);
        added
    }
}

/// The slots of one deployment: the current one and ended ones not yet taken by the core.
#[derive(Debug)]
struct Entry {
    current: Slot,
    ended: Vec<Slot>,
    /// The last counted request.
    last_at: OffsetDateTime,
}

impl Entry {
    /// Nothing waits for the core.
    fn settled(&self) -> bool {
        self.ended.is_empty() && self.current.version == self.current.sent
    }
}

#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    /// Named visitors kept in all current slots.
    keys: usize,
    /// Named visitors kept in the current slots of each workspace.
    tenant_keys: HashMap<TenantId, usize>,
    /// Deployments kept per workspace.
    per_tenant: HashMap<TenantId, usize>,
    /// When the last warning about a deployment that was not counted was logged.
    warned_at: Option<std::time::Instant>,
}

impl State {
    /// Removes `key` and its visitors from the counts.
    fn remove(&mut self, key: &Key) {
        if let Some(e) = self.entries.remove(key) {
            self.keys = self.keys.saturating_sub(e.current.named.len());
            release_keys(&mut self.tenant_keys, key.0, e.current.named.len());
            self.forget_tenant(key.0);
        }
    }

    fn forget_tenant(&mut self, tenant: TenantId) {
        if let Some(n) = self.per_tenant.get_mut(&tenant) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.per_tenant.remove(&tenant);
            }
        }
    }

    /// Makes room for a new deployment of `tenant`: false when its workspace has too many.
    fn room_for(&mut self, tenant: TenantId) -> bool {
        if self.per_tenant.get(&tenant).copied().unwrap_or(0) >= MAX_TRACKED_DEPLOYMENTS_PER_TENANT
        {
            self.warn("a workspace has too many live deployments with traffic");
            return false;
        }
        if self.entries.len() >= MAX_TRACKED_DEPLOYMENTS {
            // The deployment idle for the longest time leaves: one with nothing to send first.
            let oldest = |settled: bool| {
                self.entries
                    .iter()
                    .filter(|(_, e)| !settled || e.settled())
                    .min_by_key(|(_, e)| e.last_at)
                    .map(|(k, _)| *k)
            };
            let Some(victim) = oldest(true).or_else(|| oldest(false)) else {
                return false;
            };
            self.remove(&victim);
            self.warn("too many live deployments with traffic; the longest idle one is dropped");
        }
        true
    }

    /// A warning, at most once per [`DROP_WARNING_EVERY`].
    fn warn(&mut self, what: &str) {
        let now = Instant::now();
        if self
            .warned_at
            .is_some_and(|at| now.duration_since(at) < DROP_WARNING_EVERY)
        {
            return;
        }
        self.warned_at = Some(now);
        tracing::warn!(
            target: "ruum::gateway",
            deployments = self.entries.len(),
            "deployment counts for the automatic rollback: {what}"
        );
    }
}

/// One sample waiting for the core, with what [`DeploymentMetrics::acknowledge`] needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub sample: GatewayMetricSample,
    version: u64,
}

/// Bounded in-process counters per live deployment, sent periodically to the core.
pub struct DeploymentMetrics {
    gateway_id: Uuid,
    hash_key: [u8; 32],
    state: Mutex<State>,
}

impl Default for DeploymentMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl DeploymentMetrics {
    pub fn new() -> Self {
        let mut hash_key = [0u8; 32];
        rand::fill(&mut hash_key[..]);
        Self {
            gateway_id: Uuid::now_v7(),
            hash_key,
            state: Mutex::new(State::default()),
        }
    }

    /// This gateway process's ID in the reports.
    pub fn gateway_id(&self) -> Uuid {
        self.gateway_id
    }

    /// The visitor of a request for the counts: a keyed hash of a credential the gateway
    /// verified, or [`Source::Anonymous`].
    pub fn source_of(&self, visitor: &Visitor) -> Source {
        let hash = |kind: &str, id: &str| {
            let mut h = blake3::Hasher::new_keyed(&self.hash_key);
            h.update(kind.as_bytes());
            h.update(b"\0");
            h.update(id.as_bytes());
            let mut b = [0u8; 16];
            b.copy_from_slice(&h.finalize().as_bytes()[..16]);
            u128::from_le_bytes(b)
        };
        match visitor {
            Visitor::Anonymous { .. } => Source::Anonymous,
            // A person the workspace itself admitted. A signed-in outsider of a public app or
            // of a `signed_in` publication (`allowed` through `user:*` only) holds just any
            // account: as untrusted as an anonymous visitor.
            Visitor::User { info, .. } if info.allowed && info.admitted => {
                Source::Person(hash("user", &info.sub))
            }
            Visitor::User { .. } => Source::Anonymous,
            Visitor::Agent { sub, .. } => Source::Named(hash("agent", sub)),
            Visitor::Partner { key_id, .. } => Source::Named(hash("partner", &key_id.to_string())),
            Visitor::App {
                caller_principal, ..
            } => Source::Named(hash("app", &caller_principal.to_string())),
        }
    }

    fn key(site: &Site) -> Option<Key> {
        (site.info.environment == AppEnv::Live).then_some((
            site.resolved.tenant_id,
            site.resolved.app_id,
            site.resolved.deployment_id,
        ))
    }

    fn add(&self, key: Key, source: Source, upstream_5xx: bool, gateway_5xx: bool) {
        self.add_at(key, source, upstream_5xx, gateway_5xx, ruum_core::now());
    }

    fn add_at(
        &self,
        key: Key,
        source: Source,
        upstream_5xx: bool,
        gateway_5xx: bool,
        now: OffsetDateTime,
    ) {
        self.add_at_clock(key, source, upstream_5xx, gateway_5xx, now, Instant::now());
    }

    fn add_at_clock(
        &self,
        key: Key,
        source: Source,
        upstream_5xx: bool,
        gateway_5xx: bool,
        now: OffsetDateTime,
        mono: Instant,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.entries.contains_key(&key) {
            if !st.room_for(key.0) {
                return;
            }
            *st.per_tenant.entry(key.0).or_default() += 1;
        }
        let State {
            entries,
            keys,
            tenant_keys,
            ..
        } = &mut *st;
        let entry = entries.entry(key).or_insert_with(|| Entry {
            current: Slot::new(now, mono),
            ended: Vec::new(),
            last_at: now,
        });
        entry.last_at = entry.last_at.max(now);
        if entry.current.ended(now, mono) {
            entry.last_at = now;
            // The slot ended: keep its counts (not its visitors) until the core takes them.
            let mut done = std::mem::replace(&mut entry.current, Slot::new(now, mono));
            *keys = keys.saturating_sub(done.named.len());
            release_keys(tenant_keys, key.0, done.named.len());
            if done.version != done.sent {
                // The sample needs the numbers of visitors only.
                done.named = HashMap::new();
                entry.ended.push(done);
                if entry.ended.len() > MAX_ENDED_SLOTS {
                    entry.ended.remove(0);
                }
            }
        }
        let slot = &mut entry.current;
        let error = upstream_5xx || gateway_5xx;
        slot.requests = slot.requests.saturating_add(1);
        slot.upstream_5xx = slot.upstream_5xx.saturating_add(u64::from(upstream_5xx));
        slot.gateway_5xx = slot.gateway_5xx.saturating_add(u64::from(gateway_5xx));
        match source {
            Source::Anonymous => {
                slot.anonymous = true;
                slot.anonymous_error |= error;
            }
            Source::Person(id) | Source::Named(id) => {
                let person = matches!(source, Source::Person(_));
                let mine = tenant_keys.get(&key.0).copied().unwrap_or(0);
                let in_slot = slot.named.len() < MAX_VISITORS_PER_SLOT;
                let budget = mine < MAX_VISITOR_KEYS_PER_TENANT
                    && (*keys < MAX_VISITOR_KEYS
                        || slot.named.len() < RESERVED_VISITOR_KEYS_PER_SLOT);
                let error_reserve = error && slot.error_named < RESERVED_ERROR_VISITORS_PER_SLOT;
                // Partner keys never use up the reserve of the people, and never fill their slot.
                let people_reserve =
                    person && upstream_5xx && slot.error_people < RESERVED_ERROR_VISITORS_PER_SLOT;
                let room = in_slot && (budget || error_reserve) || people_reserve;
                let seen = Seen {
                    person,
                    error,
                    app_error: upstream_5xx,
                };
                if slot.note(id, seen, room) {
                    *keys += 1;
                    *tenant_keys.entry(key.0).or_default() += 1;
                }
            }
        }
        slot.version += 1;
    }

    /// Records a response returned by the deployment's upstream app handler.
    /// `500..=599` counts as a server error; `1xx`..`4xx` count as requests only.
    pub fn record_upstream(&self, site: &Site, visitor: &Visitor, status: StatusCode) {
        let Some(key) = Self::key(site) else {
            return;
        };
        self.add(
            key,
            self.source_of(visitor),
            status.is_server_error(),
            false,
        );
    }

    /// Records a gateway `502`/`504` caused by the live deployment's upstream crashing,
    /// failing to connect/respond, or timing out.
    pub fn record_gateway_5xx(&self, site: &Site, visitor: &Visitor) {
        let Some(key) = Self::key(site) else {
            return;
        };
        self.add(key, self.source_of(visitor), false, true);
    }

    /// Records a non-503 response served for a static live deployment (`2xx`/`3xx`/`4xx`).
    /// Platform/object-store `503` answers are not deployment errors and are skipped.
    pub fn record_static(&self, site: &Site, visitor: &Visitor, status: StatusCode) {
        if status.is_server_error() {
            return;
        }
        let Some(key) = Self::key(site) else {
            return;
        };
        self.add(key, self.source_of(visitor), false, false);
    }

    /// The samples the core has not taken yet: ended slots and current slots with changes.
    /// Nothing is removed; [`Self::acknowledge`] does that once the core took them.
    pub fn pending(&self) -> Vec<Pending> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (key, e) in &st.entries {
            for s in &e.ended {
                out.push(Pending {
                    sample: s.sample(key),
                    version: s.version,
                });
            }
            if e.current.version != e.current.sent {
                out.push(Pending {
                    sample: e.current.sample(key),
                    version: e.current.version,
                });
            }
        }
        out
    }

    /// The core took (or refused for good) `done`: ended slots are dropped, and a current slot
    /// counts as sent up to the change count of its sample.
    pub fn acknowledge(&self, done: &[Pending]) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for p in done {
            let key = (p.sample.tenant_id, p.sample.app_id, p.sample.deployment_id);
            let Some(e) = st.entries.get_mut(&key) else {
                continue;
            };
            e.ended
                .retain(|s| !(s.start == p.sample.slot_at && s.version <= p.version));
            if e.current.start == p.sample.slot_at {
                e.current.sent = e.current.sent.max(p.version);
            }
        }
    }

    /// Drops deployments whose slot ended with nothing left to send, and slots too old for the
    /// core. Keeps memory bounded when traffic or the core stops.
    pub fn evict(&self, now: OffsetDateTime) {
        self.evict_at(now, Instant::now());
    }

    fn evict_at(&self, now: OffsetDateTime, mono: Instant) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut gone = Vec::new();
        for (key, e) in st.entries.iter_mut() {
            e.ended.retain(|s| !s.older(MAX_SLOT_AGE, now, mono));
            let idle = e.current.ended(now, mono)
                && (e.current.version == e.current.sent
                    || e.current.older(MAX_SLOT_AGE, now, mono));
            if idle && e.ended.is_empty() {
                gone.push(*key);
            }
        }
        for key in gone {
            st.remove(&key);
        }
    }

    /// The number of deployments kept in memory (for tests).
    pub fn tracked(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    /// A point-in-time view of the current slots (for tests).
    pub fn snapshot(&self) -> Vec<GatewayMetricSample> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.entries
            .iter()
            .map(|(key, e)| e.current.sample(key))
            .collect()
    }
}

/// Cuts `samples` into the reports the gateway sends, in order: each holds at most
/// [`MAX_FLUSH_BATCH`] samples and at most [`MAX_FLUSH_BYTES`] bytes of samples as JSON (the
/// same encoding as the report), so the core never refuses a report for its size (Kimi round
/// 7, finding 1). A sample larger than that alone is a report of its own.
pub fn report_batches(samples: &[GatewayMetricSample]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut bytes = 0usize;
    for (i, sample) in samples.iter().enumerate() {
        // The sample and the comma before it.
        let len = serde_json::to_vec(sample).map_or(MAX_FLUSH_BYTES, |v| v.len()) + 1;
        if i > start && (i - start >= MAX_FLUSH_BATCH || bytes + len > MAX_FLUSH_BYTES) {
            out.push(start..i);
            start = i;
            bytes = 0;
        }
        bytes += len;
    }
    if start < samples.len() {
        out.push(start..samples.len());
    }
    out
}

/// Takes `n` visitors of `tenant` off its count.
fn release_keys(tenant_keys: &mut HashMap<TenantId, usize>, tenant: TenantId, n: usize) {
    if let Some(k) = tenant_keys.get_mut(&tenant) {
        *k = k.saturating_sub(n);
        if *k == 0 {
            tenant_keys.remove(&tenant);
        }
    }
}

#[cfg(test)]
mod tests;
