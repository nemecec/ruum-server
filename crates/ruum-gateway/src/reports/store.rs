//! Where the report state lives (card GW-SHARED, backlog T-235): the handoff codes, the report
//! sessions and the limit windows of [`super`].
//!
//! The state must be the same on every gateway replica: a handoff code that one replica makes is
//! redeemed on whichever replica the next request reaches, and the limits count the requests of
//! all replicas together. [`PgReportStore`] keeps it in the platform's Postgres through the
//! narrow functions of migration 0045, which the gateway's role (`ruum_gateway`) may execute (and
//! no table). [`MemoryReportStore`] keeps it in this process: for tests and for a gateway without
//! a database.
//!
//! Both stores have the same rules (the conformance suite [`conformance`] runs on both):
//!
//! - Codes and sessions are bounded in all (`max`) and per tenant (`tenant_max`). A tenant that
//!   holds its share is refused. A full map lets go only the requesting tenant's own oldest
//!   entry, or refuses that tenant when it holds none: a request never ends another tenant's
//!   entry (backlog T-234).
//! - A code is spent by any try ([`ReportStore::take_code`]); an expired code or session is gone.
//! - The windows count one request in each bucket only when every bucket has room. The window
//!   maps are bounded in all (`cap`) and per tenant (`tenant_cap`) too: a new window of a tenant
//!   that holds its share, or of a full map, lets go only that tenant's own oldest window, or
//!   refuses that tenant when it holds none (Kimi review of GW-SHARED, round 3).
//! - [`PgReportStore`] has a small pool of its own ([`PgReportStore::pool`]) whose waits are
//!   bounded, so a flood of reports never takes the connections of the host lookup (review of
//!   GW-SHARED, finding 1).
//!
//! The store gets the payload of a code or session as text (the visit, the hash of the state or of
//! the CSRF token). [`PgReportStore`] seals it (AES-256-GCM with a key derived from the gateway's
//! user-token key, bound to the kind, the key and the tenant) before it leaves the process, so
//! the table and its backups hold no app session secret, visit or subject. Keys are hashes of
//! the code or the session cookie, never the values. No error of a store carries a value.

use crate::token::UserTokenSigner;
use async_trait::async_trait;
use ruum_core::TenantId;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A failure of the store (the database). The text names the operation and the kind of error,
/// never a key or a payload.
#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type StoreResult<T> = Result<T, StoreError>;

/// A handoff code or a report session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Code,
    Session,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Code => "code",
            Kind::Session => "session",
        }
    }
}

/// A bucket to count in: its kind, its key and its most per window.
pub type Bucket = (u8, [u8; 32], u32);

/// A bucket that was full when an admission was refused, with the time left until its window ends
/// (backlog T-344).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullBucket {
    pub kind: u8,
    pub bucket: [u8; 32],
    pub until: Duration,
}

/// The answer of [`ReportStore::admit_checked`] (backlog T-344).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmitOutcome {
    /// Counted in every bucket.
    Admitted,
    /// Refused and counted nowhere; carries the full bucket when a live bucket was at its limit.
    Refused(Option<FullBucket>),
}

/// The answer of [`ReportStore::count_preview`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preview {
    /// Counted: the session may preview.
    Counted,
    /// The session has had its previews.
    Limited,
    /// No live session.
    Missing,
}

/// The sizes of the maps of a [`MemoryReportStore`] (tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingSizes {
    pub codes: usize,
    pub sessions: usize,
    pub visitor_windows: usize,
    pub scope_windows: usize,
}

/// The codes, sessions and limit windows of reports.
#[async_trait]
pub trait ReportStore: Send + Sync {
    /// Adds a code or a session that lives `ttl`. `false` (nothing added) when `tenant` holds
    /// `tenant_max` entries of the kind, or when `max` entries of the kind exist and `tenant`
    /// holds none to let go.
    #[allow(clippy::too_many_arguments)]
    async fn put(
        &self,
        kind: Kind,
        key: [u8; 32],
        tenant: TenantId,
        payload: String,
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> StoreResult<bool>;

    /// Removes the code `key` (spent by any try): its tenant and payload when it was live.
    async fn take_code(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>>;

    /// The tenant and payload of the live session `key` (not while it is claimed).
    async fn session(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>>;

    /// Counts one preview of the live session `key`, when it had fewer than `max`.
    async fn count_preview(&self, key: [u8; 32], max: u32) -> StoreResult<Preview>;

    /// Claims the live session `key` for the filing of its report: `false` when it is not live
    /// or already claimed. A claimed session gives no payload ([`ReportStore::session`]) and no
    /// preview until it is released, so a report is filed once even when the session's end
    /// after the filing fails (Kimi review of GW-SHARED, finding 1).
    async fn claim_session(&self, key: [u8; 32]) -> StoreResult<bool>;

    /// Releases the claim of the session `key` (the core refused the report).
    async fn release_session(&self, key: [u8; 32]) -> StoreResult<()>;

    /// Ends the session `key`.
    async fn end_session(&self, key: [u8; 32]) -> StoreResult<()>;

    /// Counts one request of `tenant` in each of `scopes` (apps, tenants) and in `visitor`, only
    /// when every one has room in its `window`: `false` and nothing counted otherwise. Each of
    /// the two maps holds at most `cap` windows, and at most `tenant_cap` of one tenant. A new
    /// window of a tenant that holds its share, or of a full map, lets go that tenant's own
    /// oldest window (never one of this request's); when the tenant holds none, the request is
    /// refused (Kimi review of GW-SHARED, round 3).
    async fn admit(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitor: Option<Bucket>,
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<bool> {
        self.admit_all(tenant, scopes, visitor.as_slice(), window, cap, tenant_cap)
            .await
    }

    /// [`ReportStore::admit`] with several buckets in the visitors' map: the visitor's own and
    /// the buckets of an anonymous visitor's address (card REPORT-LIM, backlog T-233). At most 8
    /// buckets in all; each bucket once.
    async fn admit_all(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<bool>;

    /// Like [`ReportStore::admit_all`], and on refusal due to a full live bucket reports which
    /// bucket and how long until its window ends so the replica can answer `429` before taking a
    /// tenant turn (backlog T-344).
    async fn admit_checked(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<AdmitOutcome> {
        Ok(
            if self
                .admit_all(tenant, scopes, visitors, window, cap, tenant_cap)
                .await?
            {
                AdmitOutcome::Admitted
            } else {
                AdmitOutcome::Refused(None)
            },
        )
    }

    /// Deletes expired codes and sessions and windows older than `window`.
    async fn sweep(&self, window: Duration) -> StoreResult<u64>;

    /// The sizes of the maps, when the store is in this process (tests).
    fn sizes(&self) -> Option<PendingSizes> {
        None
    }
}

// ---------------------------------------------------------------------------- in memory

/// One entry of [`Pending`].
struct Entry<V> {
    tenant: TenantId,
    expires: Instant,
    value: V,
}

/// Codes or sessions in this process, bounded in all and per tenant. Entries come in time order
/// and one map has one life, so the oldest entry is at the front of `order`.
struct Pending<V> {
    entries: HashMap<[u8; 32], Entry<V>>,
    /// Keys in the order they came; a key that is gone from `entries` is skipped.
    order: VecDeque<[u8; 32]>,
    per_tenant: HashMap<TenantId, Holder>,
}

/// The entries of one tenant in [`Pending`]: how many, and their keys in the order they came
/// (a key that is gone is skipped).
#[derive(Default)]
struct Holder {
    count: usize,
    order: VecDeque<[u8; 32]>,
}

impl<V> Default for Pending<V> {
    fn default() -> Self {
        Pending {
            entries: HashMap::new(),
            order: VecDeque::new(),
            per_tenant: HashMap::new(),
        }
    }
}

impl<V> Pending<V> {
    /// Adds `value` under `key`; `false` (and nothing added) when `tenant` holds `tenant_max`
    /// entries already, or when the map is full and `tenant` holds no entry.
    fn insert(
        &mut self,
        key: [u8; 32],
        tenant: TenantId,
        value: V,
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> bool {
        let now = Instant::now();
        self.drop_expired(now);
        if self.per_tenant.get(&tenant).map_or(0, |h| h.count) >= tenant_max.max(1) {
            return false;
        }
        // A full map lets go the requesting tenant's own oldest entry, never another
        // tenant's live entry.
        while self.entries.len() >= max.max(1) {
            if !self.evict_oldest_of(tenant) {
                return false;
            }
        }
        if self.entries.contains_key(&key) {
            return false;
        }
        self.entries.insert(
            key,
            Entry {
                tenant,
                expires: now + ttl,
                value,
            },
        );
        self.order.push_back(key);
        let holder = self.per_tenant.entry(tenant).or_default();
        holder.count += 1;
        holder.order.push_back(key);
        // Keys of removed entries wait in the queues until they reach the front; keep them
        // bounded.
        let entries = &self.entries;
        if holder.order.len() > 2 * holder.count + 64 {
            holder.order.retain(|k| entries.contains_key(k));
        }
        if self.order.len() > 2 * max.max(1) + 64 {
            self.order.retain(|k| entries.contains_key(k));
        }
        true
    }

    /// The expired entries, and the keys that are gone, at the front go first.
    fn drop_expired(&mut self, now: Instant) -> u64 {
        let mut n = 0;
        while let Some(front) = self.order.front() {
            match self.entries.get(front) {
                Some(e) if now < e.expires => break,
                Some(_) => {
                    let k = *front;
                    self.remove(&k);
                    self.order.pop_front();
                    n += 1;
                }
                None => {
                    self.order.pop_front();
                }
            }
        }
        n
    }

    /// Removes the oldest entry of `tenant`; `false` when it holds none.
    fn evict_oldest_of(&mut self, tenant: TenantId) -> bool {
        loop {
            let Some(k) = self
                .per_tenant
                .get_mut(&tenant)
                .and_then(|h| h.order.pop_front())
            else {
                self.per_tenant.remove(&tenant);
                return false;
            };
            if self.remove(&k).is_some() {
                return true;
            }
        }
    }

    fn remove(&mut self, key: &[u8; 32]) -> Option<Entry<V>> {
        let e = self.entries.remove(key)?;
        if let Some(h) = self.per_tenant.get_mut(&e.tenant) {
            h.count -= 1;
            if h.count == 0 {
                self.per_tenant.remove(&e.tenant);
            }
        }
        Some(e)
    }

    /// The live entry `key`; an expired one is removed.
    fn live_mut(&mut self, key: &[u8; 32]) -> Option<&mut Entry<V>> {
        if self
            .entries
            .get(key)
            .is_some_and(|e| Instant::now() >= e.expires)
        {
            self.remove(key);
        }
        self.entries.get_mut(key)
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// The key of a window: the tenant, the kind and the bucket.
type WindowKey = (TenantId, u8, [u8; 32]);

/// Fixed-window counters, bounded in all (`cap`) and per tenant (`tenant_cap`). A new window of
/// a tenant that holds its share, or of a full map, lets go only that tenant's own oldest
/// window, or is refused when the tenant holds none: a request never ends another tenant's
/// window (Kimi review of GW-SHARED, round 3).
#[derive(Default)]
struct Counts {
    counts: HashMap<WindowKey, (Instant, u32)>,
    /// Keys in the order their windows started (every key of `counts` once).
    order: VecDeque<WindowKey>,
    /// How many windows each tenant holds.
    per_tenant: HashMap<TenantId, usize>,
}

impl Counts {
    /// The count of the live window `key`.
    fn live(&self, key: &WindowKey, now: Instant, window: Duration) -> Option<u32> {
        self.counts
            .get(key)
            .filter(|(start, _)| now.duration_since(*start) < window)
            .map(|(_, n)| *n)
    }

    /// Whether one more under `key` is within `max` in `window`.
    fn room(&self, key: &WindowKey, max: u32, now: Instant, window: Duration) -> bool {
        match self.live(key, now, window) {
            Some(n) => n < max,
            None => max > 0,
        }
    }

    /// Time left in `key`'s live window when it has already reached `max`.
    fn full_until(
        &self,
        key: &WindowKey,
        max: u32,
        now: Instant,
        window: Duration,
    ) -> Option<Duration> {
        if max == 0 {
            return None;
        }
        let (start, count) = self.counts.get(key)?;
        let elapsed = now.duration_since(*start);
        if elapsed < window && *count >= max {
            Some(window.saturating_sub(elapsed))
        } else {
            None
        }
    }

    fn mine(&self, tenant: TenantId) -> usize {
        self.per_tenant.get(&tenant).copied().unwrap_or(0)
    }

    /// How many of `tenant`'s own windows must go so that `keys` (all of `tenant`) may be
    /// counted; `None` when the tenant holds too few. Expired windows go first.
    fn plan(
        &mut self,
        tenant: TenantId,
        keys: &[WindowKey],
        now: Instant,
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> Option<usize> {
        let new = keys
            .iter()
            .filter(|k| self.live(k, now, window).is_none())
            .count();
        if new == 0 {
            return Some(0);
        }
        let cap = cap.max(1);
        let tenant_cap = tenant_cap.clamp(1, cap);
        if self.counts.len() + new > cap || self.mine(tenant) + new > tenant_cap {
            self.sweep(now, window);
        }
        let mine = self.mine(tenant);
        let need = (self.counts.len() + new)
            .saturating_sub(cap)
            .max((mine + new).saturating_sub(tenant_cap));
        (need <= mine.saturating_sub(keys.len() - new)).then_some(need)
    }

    /// Removes the `n` oldest windows of `tenant`, never one of `keep`.
    fn evict_own(&mut self, tenant: TenantId, n: usize, keep: &[WindowKey]) {
        if n == 0 {
            return;
        }
        let counts = &mut self.counts;
        let mut gone = 0;
        self.order.retain(|k| {
            if gone < n && k.0 == tenant && !keep.contains(k) {
                counts.remove(k);
                gone += 1;
                false
            } else {
                true
            }
        });
        self.forget(tenant, gone);
    }

    fn forget(&mut self, tenant: TenantId, n: usize) {
        if let Some(c) = self.per_tenant.get_mut(&tenant) {
            *c = c.saturating_sub(n);
            if *c == 0 {
                self.per_tenant.remove(&tenant);
            }
        }
    }

    /// Counts one under `key` (room was made by [`Counts::plan`] and [`Counts::evict_own`]).
    fn count(&mut self, key: WindowKey, now: Instant, window: Duration) {
        match self.counts.get_mut(&key) {
            Some(e) if now.duration_since(e.0) < window => e.1 += 1,
            Some(e) => {
                // A new window: the key goes to the back of the order.
                *e = (now, 1);
                if let Some(i) = self.order.iter().position(|k| *k == key) {
                    self.order.remove(i);
                }
                self.order.push_back(key);
            }
            None => {
                self.counts.insert(key, (now, 1));
                self.order.push_back(key);
                *self.per_tenant.entry(key.0).or_default() += 1;
            }
        }
    }

    fn sweep(&mut self, now: Instant, window: Duration) -> u64 {
        let before = self.counts.len();
        let counts = &mut self.counts;
        let mut gone: Vec<TenantId> = Vec::new();
        self.order.retain(|k| match counts.get(k) {
            Some((start, _)) if now.duration_since(*start) < window => true,
            _ => {
                if counts.remove(k).is_some() {
                    gone.push(k.0);
                }
                false
            }
        });
        for t in gone {
            self.forget(t, 1);
        }
        (before - self.counts.len()) as u64
    }
}

/// The limits' windows: the buckets of apps and tenants, and the buckets of visitors, in two
/// maps (so visitors never push out the bucket of an app).
#[derive(Default)]
struct Windows {
    scopes: Counts,
    visitors: Counts,
}

impl Windows {
    fn admit(
        &mut self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> bool {
        self.admit_checked(tenant, scopes, visitors, window, cap, tenant_cap)
            == AdmitOutcome::Admitted
    }

    fn admit_checked(
        &mut self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> AdmitOutcome {
        let now = Instant::now();
        // At most 8 buckets, each once (as `ruum_gateway_report_admit`).
        let all: Vec<(u8, [u8; 32])> = scopes
            .iter()
            .chain(visitors)
            .map(|(k, key, _)| (*k, *key))
            .collect();
        if all.len() > 8 || (1..all.len()).any(|i| all[..i].contains(&all[i])) {
            return AdmitOutcome::Refused(None);
        }
        let mut full_bucket = None;
        for (k, key, max) in scopes {
            if let Some(until) = self
                .scopes
                .full_until(&(tenant, *k, *key), *max, now, window)
            {
                full_bucket = Some(FullBucket {
                    kind: *k,
                    bucket: *key,
                    until,
                });
                break;
            }
        }
        if full_bucket.is_none() {
            for (k, key, max) in visitors {
                if let Some(until) =
                    self.visitors
                        .full_until(&(tenant, *k, *key), *max, now, window)
                {
                    full_bucket = Some(FullBucket {
                        kind: *k,
                        bucket: *key,
                        until,
                    });
                    break;
                }
            }
        }
        let all_room = scopes
            .iter()
            .all(|(k, key, max)| self.scopes.room(&(tenant, *k, *key), *max, now, window))
            && visitors
                .iter()
                .all(|(k, key, max)| self.visitors.room(&(tenant, *k, *key), *max, now, window));
        if !all_room {
            return AdmitOutcome::Refused(full_bucket);
        }
        let scope_keys: Vec<WindowKey> = scopes
            .iter()
            .map(|(k, key, _)| (tenant, *k, *key))
            .collect();
        let visitor_keys: Vec<WindowKey> = visitors
            .iter()
            .map(|(k, key, _)| (tenant, *k, *key))
            .collect();
        // Room in each map from the tenant's own windows only; a refused request counts nowhere.
        let Some(scope_evict) = self
            .scopes
            .plan(tenant, &scope_keys, now, window, cap, tenant_cap)
        else {
            return AdmitOutcome::Refused(None);
        };
        let Some(visitor_evict) =
            self.visitors
                .plan(tenant, &visitor_keys, now, window, cap, tenant_cap)
        else {
            return AdmitOutcome::Refused(None);
        };
        self.scopes.evict_own(tenant, scope_evict, &scope_keys);
        self.visitors
            .evict_own(tenant, visitor_evict, &visitor_keys);
        for k in scope_keys {
            self.scopes.count(k, now, window);
        }
        for k in visitor_keys {
            self.visitors.count(k, now, window);
        }
        AdmitOutcome::Admitted
    }
}

/// The report state in this process (tests, and a gateway without a database). Several
/// gateways in one process may share one (the tests of two replicas).
#[derive(Default)]
pub struct MemoryReportStore {
    codes: Mutex<Pending<String>>,
    /// The payload, the previews and whether the session is claimed for a filing.
    sessions: Mutex<Pending<(String, u32, bool)>>,
    windows: Mutex<Windows>,
}

impl MemoryReportStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ReportStore for MemoryReportStore {
    async fn put(
        &self,
        kind: Kind,
        key: [u8; 32],
        tenant: TenantId,
        payload: String,
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> StoreResult<bool> {
        Ok(match kind {
            Kind::Code => self
                .codes
                .lock()
                .expect("report codes")
                .insert(key, tenant, payload, ttl, max, tenant_max),
            Kind::Session => self.sessions.lock().expect("report sessions").insert(
                key,
                tenant,
                (payload, 0, false),
                ttl,
                max,
                tenant_max,
            ),
        })
    }

    async fn take_code(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
        let e = self.codes.lock().expect("report codes").remove(&key);
        Ok(e.filter(|e| Instant::now() < e.expires)
            .map(|e| (e.tenant, e.value)))
    }

    async fn session(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
        let mut sessions = self.sessions.lock().expect("report sessions");
        Ok(sessions
            .live_mut(&key)
            .filter(|e| !e.value.2)
            .map(|e| (e.tenant, e.value.0.clone())))
    }

    async fn count_preview(&self, key: [u8; 32], max: u32) -> StoreResult<Preview> {
        let mut sessions = self.sessions.lock().expect("report sessions");
        Ok(match sessions.live_mut(&key) {
            None => Preview::Missing,
            Some(e) if e.value.2 => Preview::Missing,
            Some(e) if e.value.1 >= max => Preview::Limited,
            Some(e) => {
                e.value.1 += 1;
                Preview::Counted
            }
        })
    }

    async fn claim_session(&self, key: [u8; 32]) -> StoreResult<bool> {
        let mut sessions = self.sessions.lock().expect("report sessions");
        Ok(match sessions.live_mut(&key) {
            Some(e) if !e.value.2 => {
                e.value.2 = true;
                true
            }
            _ => false,
        })
    }

    async fn release_session(&self, key: [u8; 32]) -> StoreResult<()> {
        if let Some(e) = self
            .sessions
            .lock()
            .expect("report sessions")
            .live_mut(&key)
        {
            e.value.2 = false;
        }
        Ok(())
    }

    async fn end_session(&self, key: [u8; 32]) -> StoreResult<()> {
        self.sessions.lock().expect("report sessions").remove(&key);
        Ok(())
    }

    async fn admit_all(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<bool> {
        Ok(self
            .windows
            .lock()
            .expect("report windows")
            .admit(tenant, scopes, visitors, window, cap, tenant_cap))
    }

    async fn admit_checked(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<AdmitOutcome> {
        Ok(self
            .windows
            .lock()
            .expect("report windows")
            .admit_checked(tenant, scopes, visitors, window, cap, tenant_cap))
    }

    async fn sweep(&self, window: Duration) -> StoreResult<u64> {
        let now = Instant::now();
        let mut n = self.codes.lock().expect("report codes").drop_expired(now);
        n += self
            .sessions
            .lock()
            .expect("report sessions")
            .drop_expired(now);
        let mut w = self.windows.lock().expect("report windows");
        n += w.scopes.sweep(now, window);
        n += w.visitors.sweep(now, window);
        Ok(n)
    }

    fn sizes(&self) -> Option<PendingSizes> {
        let windows = self.windows.lock().expect("report windows");
        Some(PendingSizes {
            codes: self.codes.lock().expect("report codes").len(),
            sessions: self.sessions.lock().expect("report sessions").len(),
            visitor_windows: windows.visitors.counts.len(),
            scope_windows: windows.scopes.counts.len(),
        })
    }
}

// ---------------------------------------------------------------------------- Postgres

/// The report state in Postgres, shared by every gateway replica (migration 0045). The pool
/// connects as the gateway's role, which may execute only the narrow functions.
pub struct PgReportStore {
    pool: sqlx::PgPool,
    /// The sealing key of payloads (derived from the user-token key, which every replica holds).
    key: [u8; 32],
}

/// The most milliseconds that the functions of migration 0045 accept as a life or a window.
const MAX_TTL_MS: u128 = 3_600_000;

fn millis(d: Duration, max: u128) -> i32 {
    d.as_millis().clamp(1, max) as i32
}

fn int(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// A database error without values: the operation and the SQLSTATE or the kind of failure.
fn db_error(op: &str, e: sqlx::Error) -> StoreError {
    let what = match &e {
        sqlx::Error::Database(d) => format!("database error {}", d.code().unwrap_or_default()),
        sqlx::Error::PoolTimedOut => "no database connection in time".into(),
        sqlx::Error::PoolClosed => "the database pool is closed".into(),
        sqlx::Error::Io(io) => format!("i/o error {}", io.kind()),
        sqlx::Error::Tls(_) => "tls error".into(),
        sqlx::Error::Protocol(_) => "protocol error".into(),
        _ => "database failure".into(),
    };
    StoreError(format!("report store {op}: {what}"))
}

/// The most connections of the report store's own pool (review of GW-SHARED, finding 1).
pub const REPORT_POOL_SIZE: u32 = 4;
/// The longest wait of a report for a connection of that pool.
pub const REPORT_POOL_WAIT: Duration = Duration::from_secs(2);
/// The time between two tries to open the report store's connections at the start.
const REPORT_POOL_RETRY: Duration = Duration::from_secs(5);
/// The longest statement of the report store (`statement_timeout`).
pub const REPORT_STATEMENT_TIMEOUT: &str = "5s";
/// The longest wait of the report store for a lock (`lock_timeout`; the functions of migration
/// 0045 that take the advisory locks set it too).
pub const REPORT_LOCK_TIMEOUT: &str = "2s";

impl PgReportStore {
    /// The settings of the report store's own pool: at most [`REPORT_POOL_SIZE`] connections,
    /// and a report that gets none within [`REPORT_POOL_WAIT`] fails (the visitor gets `503`).
    /// The gateway gives the store this pool, never the pool of its host lookups: a flood of
    /// handoffs (which wait for one advisory lock of all tenants) then cannot hold the
    /// connections that every app request needs (review of GW-SHARED, finding 1).
    ///
    /// The connections stay open. To open one, sqlx computes the key of the password in about 800
    /// steps and lets other tasks run after each. While a flood keeps the gateway busy, a new
    /// connection can so take longer than [`REPORT_POOL_WAIT`] (card GATEWAY-LOAD, measured on one
    /// thread). A lazy pool does not open them by itself: [`Self::pool`] does.
    pub fn pool_options() -> sqlx::postgres::PgPoolOptions {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(REPORT_POOL_SIZE)
            .min_connections(REPORT_POOL_SIZE)
            .acquire_timeout(REPORT_POOL_WAIT)
    }

    /// `base` with the store's bounded waits: a statement ends after
    /// [`REPORT_STATEMENT_TIMEOUT`], a wait for a lock after [`REPORT_LOCK_TIMEOUT`] (both with
    /// an error, so the visitor gets `503`).
    pub fn connect_options(
        base: sqlx::postgres::PgConnectOptions,
    ) -> sqlx::postgres::PgConnectOptions {
        base.options([
            ("statement_timeout", REPORT_STATEMENT_TIMEOUT),
            ("lock_timeout", REPORT_LOCK_TIMEOUT),
        ])
    }

    /// Opens all connections of a pool with [`Self::pool_options`], and tries again until it has
    /// them. A try holds the connections for [`REPORT_POOL_WAIT`] at most.
    async fn open_connections(pool: sqlx::PgPool) {
        loop {
            let all = (0..REPORT_POOL_SIZE).map(|_| pool.acquire());
            let opened = futures::future::try_join_all(all);
            match tokio::time::timeout(REPORT_POOL_WAIT, opened).await {
                Ok(Ok(_)) | Ok(Err(sqlx::Error::PoolClosed)) => return,
                Ok(Err(_)) | Err(_) => {
                    tracing::warn!(target: "ruum::gateway", "the report store's connections are not all open yet");
                }
            }
            tokio::time::sleep(REPORT_POOL_RETRY).await;
        }
    }

    /// The store's own pool of the database `url`, for the start of the gateway: it opens all its
    /// connections before the first visitor comes. Without a database the gateway starts all the
    /// same: this waits for [`REPORT_POOL_WAIT`] at most, and the rest goes on in the background.
    pub async fn pool(url: &str) -> Result<sqlx::PgPool, sqlx::Error> {
        let base: sqlx::postgres::PgConnectOptions = url.parse()?;
        let pool = Self::pool_options().connect_lazy_with(Self::connect_options(base));
        let mut opening = tokio::spawn(Self::open_connections(pool.clone()));
        let _ = tokio::time::timeout(REPORT_POOL_WAIT, &mut opening).await;
        Ok(pool)
    }

    /// A store over `pool` (the gateway's role; [`PgReportStore::pool`] in production) that
    /// seals payloads with a key derived from `tokens` (the same on every replica).
    pub fn new(pool: sqlx::PgPool, tokens: &UserTokenSigner) -> Self {
        PgReportStore {
            pool,
            key: tokens.report_state_key(),
        }
    }

    /// The associated data of a sealed payload: the kind, the key and the tenant, so a payload
    /// opens only in its own row.
    fn aad(kind: Kind, key: &[u8; 32], tenant: TenantId) -> String {
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        format!("ruum-gateway-report\0{}\0{hex}\0{}", kind.name(), tenant.0)
    }

    fn seal(&self, kind: Kind, key: &[u8; 32], tenant: TenantId, payload: &str) -> Vec<u8> {
        ruum_core::paging::seal_cursor(&self.key, &Self::aad(kind, key, tenant), payload)
            .into_bytes()
    }

    /// The payload of a row; `None` when it does not open (another key, another row).
    fn open(&self, kind: Kind, key: &[u8; 32], tenant: TenantId, sealed: &[u8]) -> Option<String> {
        let text = std::str::from_utf8(sealed).ok()?;
        ruum_core::paging::open_cursor(&self.key, &Self::aad(kind, key, tenant), text)
    }

    fn opened(
        &self,
        kind: Kind,
        key: &[u8; 32],
        row: Option<(TenantId, Vec<u8>)>,
    ) -> Option<(TenantId, String)> {
        let (tenant, sealed) = row?;
        let payload = self.open(kind, key, tenant, &sealed);
        if payload.is_none() {
            tracing::warn!(target: "ruum::gateway", kind = kind.name(), "a report state entry did not open");
        }
        payload.map(|p| (tenant, p))
    }
}

#[async_trait]
impl ReportStore for PgReportStore {
    async fn put(
        &self,
        kind: Kind,
        key: [u8; 32],
        tenant: TenantId,
        payload: String,
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> StoreResult<bool> {
        let sealed = self.seal(kind, &key, tenant, &payload);
        sqlx::query_scalar::<_, bool>("select ruum_gateway_report_put($1, $2, $3, $4, $5, $6, $7)")
            .bind(kind.name())
            .bind(&key[..])
            .bind(tenant.0)
            .bind(sealed)
            .bind(millis(ttl, MAX_TTL_MS))
            .bind(int(max))
            .bind(int(tenant_max))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("put", e))
    }

    async fn take_code(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
        let row = sqlx::query_as::<_, (TenantId, Vec<u8>)>(
            "select tenant_id, payload from ruum_gateway_report_take($1)",
        )
        .bind(&key[..])
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| db_error("take", e))?;
        Ok(self.opened(Kind::Code, &key, row))
    }

    async fn session(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
        let row = sqlx::query_as::<_, (TenantId, Vec<u8>)>(
            "select tenant_id, payload from ruum_gateway_report_session($1)",
        )
        .bind(&key[..])
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| db_error("session", e))?;
        Ok(self.opened(Kind::Session, &key, row))
    }

    async fn count_preview(&self, key: [u8; 32], max: u32) -> StoreResult<Preview> {
        let answer = sqlx::query_scalar::<_, String>("select ruum_gateway_report_preview($1, $2)")
            .bind(&key[..])
            .bind(i32::try_from(max).unwrap_or(i32::MAX))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("preview", e))?;
        Ok(match answer.as_str() {
            "counted" => Preview::Counted,
            "limited" => Preview::Limited,
            _ => Preview::Missing,
        })
    }

    async fn claim_session(&self, key: [u8; 32]) -> StoreResult<bool> {
        sqlx::query_scalar::<_, bool>("select ruum_gateway_report_claim($1)")
            .bind(&key[..])
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("claim", e))
    }

    async fn release_session(&self, key: [u8; 32]) -> StoreResult<()> {
        sqlx::query("select ruum_gateway_report_release($1)")
            .bind(&key[..])
            .execute(&self.pool)
            .await
            .map_err(|e| db_error("release", e))?;
        Ok(())
    }

    async fn end_session(&self, key: [u8; 32]) -> StoreResult<()> {
        sqlx::query("select ruum_gateway_report_end($1)")
            .bind(&key[..])
            .execute(&self.pool)
            .await
            .map_err(|e| db_error("end", e))?;
        Ok(())
    }

    async fn admit_all(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<bool> {
        Ok(self
            .admit_checked(tenant, scopes, visitors, window, cap, tenant_cap)
            .await?
            == AdmitOutcome::Admitted)
    }

    async fn admit_checked(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
        window: Duration,
        cap: usize,
        tenant_cap: usize,
    ) -> StoreResult<AdmitOutcome> {
        let all: Vec<(Bucket, i16)> = scopes
            .iter()
            .map(|b| (*b, 0i16))
            .chain(visitors.iter().map(|b| (*b, 1i16)))
            .collect();
        let kinds: Vec<i16> = all.iter().map(|((k, _, _), _)| i16::from(*k)).collect();
        let buckets: Vec<Vec<u8>> = all.iter().map(|((_, b, _), _)| b.to_vec()).collect();
        let maxes: Vec<i32> = all
            .iter()
            .map(|((_, _, m), _)| i32::try_from(*m).unwrap_or(i32::MAX))
            .collect();
        let maps: Vec<i16> = all.iter().map(|(_, m)| *m).collect();
        let (admitted, full_kind, full_bucket, full_until_ms) =
            sqlx::query_as::<_, (bool, Option<i16>, Option<Vec<u8>>, Option<i32>)>(
                "select admitted, full_kind, full_bucket, full_until_ms \
                 from ruum_gateway_report_admit_v2($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(tenant.0)
            .bind(kinds)
            .bind(buckets)
            .bind(maxes)
            .bind(maps)
            .bind(millis(window, MAX_TTL_MS))
            .bind(int(cap))
            .bind(int(tenant_cap))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("admit", e))?;
        if admitted {
            return Ok(AdmitOutcome::Admitted);
        }
        let full = match (full_kind, full_bucket, full_until_ms) {
            (Some(k), Some(b), Some(ms)) => match (
                u8::try_from(k),
                <[u8; 32]>::try_from(b.as_slice()),
                u64::try_from(ms),
            ) {
                (Ok(kind), Ok(bucket), Ok(ms)) if ms > 0 => Some(FullBucket {
                    kind,
                    bucket,
                    until: Duration::from_millis(ms),
                }),
                _ => None,
            },
            _ => None,
        };
        Ok(AdmitOutcome::Refused(full))
    }

    async fn sweep(&self, window: Duration) -> StoreResult<u64> {
        let n = sqlx::query_scalar::<_, i64>("select ruum_gateway_report_sweep($1)")
            .bind(millis(window, MAX_TTL_MS))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("sweep", e))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

// ---------------------------------------------------------------------------- conformance

/// The conformance suite of [`ReportStore`]: every case runs on two stores that stand for two
/// gateway replicas (the same store twice for [`MemoryReportStore`], two pools of one database
/// for [`PgReportStore`]). A case panics on a failure.
#[doc(hidden)]
pub mod conformance {
    use super::*;

    fn key(i: u32) -> [u8; 32] {
        crate::core_api::credential_key(&format!("conformance-key-{i}"))
    }

    const MINUTE: Duration = Duration::from_secs(60);

    /// Runs every case.
    pub async fn all(a: &dyn ReportStore, b: &dyn ReportStore) {
        a_code_made_on_one_replica_is_redeemed_on_another(a, b).await;
        codes_and_sessions_expire(a, b).await;
        a_session_is_shared_with_its_previews(a, b).await;
        a_claimed_session_is_used_once(a, b).await;
        entries_are_bounded_per_tenant_and_in_all(a, b).await;
        limits_are_shared_across_replicas(a, b).await;
        every_visitor_bucket_must_have_room(a, b).await;
        a_full_window_map_never_refuses_everybody(a, b).await;
        a_full_window_map_never_ends_another_tenants_window(a, b).await;
        the_sweep_deletes_what_expired(a, b).await;
    }

    /// T-235: a code made on one replica is redeemed once on another.
    pub async fn a_code_made_on_one_replica_is_redeemed_on_another(
        a: &dyn ReportStore,
        b: &dyn ReportStore,
    ) {
        let t = TenantId::new();
        let k = key(1);
        assert!(
            a.put(Kind::Code, k, t, "grant one".into(), MINUTE, 100, 10)
                .await
                .unwrap()
        );
        assert_eq!(
            b.take_code(k).await.unwrap(),
            Some((t, "grant one".to_string()))
        );
        // Spent: on neither replica again.
        assert_eq!(a.take_code(k).await.unwrap(), None);
        assert_eq!(b.take_code(k).await.unwrap(), None);
        // A code is never a session, and a session never a code.
        assert!(
            a.put(Kind::Code, key(2), t, "grant two".into(), MINUTE, 100, 10)
                .await
                .unwrap()
        );
        assert_eq!(b.session(key(2)).await.unwrap(), None);
        assert!(
            a.put(Kind::Session, key(3), t, "session".into(), MINUTE, 100, 10)
                .await
                .unwrap()
        );
        assert_eq!(b.take_code(key(3)).await.unwrap(), None);
        assert!(b.session(key(3)).await.unwrap().is_some());
        b.take_code(key(2)).await.unwrap();
        b.end_session(key(3)).await.unwrap();
    }

    /// Codes and sessions live their `ttl` only, on every replica.
    pub async fn codes_and_sessions_expire(a: &dyn ReportStore, b: &dyn ReportStore) {
        let t = TenantId::new();
        let short = Duration::from_millis(300);
        assert!(
            a.put(Kind::Code, key(10), t, "c".into(), short, 100, 10)
                .await
                .unwrap()
        );
        assert!(
            a.put(Kind::Session, key(11), t, "s".into(), short, 100, 10)
                .await
                .unwrap()
        );
        assert!(b.session(key(11)).await.unwrap().is_some());
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(b.take_code(key(10)).await.unwrap(), None, "an expired code");
        assert_eq!(
            b.session(key(11)).await.unwrap(),
            None,
            "an expired session"
        );
        assert_eq!(
            a.count_preview(key(11), 10).await.unwrap(),
            Preview::Missing
        );
    }

    /// A session made on one replica is read, previewed and ended on the other; the previews
    /// of all replicas count together.
    pub async fn a_session_is_shared_with_its_previews(a: &dyn ReportStore, b: &dyn ReportStore) {
        let t = TenantId::new();
        let k = key(20);
        assert!(
            a.put(Kind::Session, k, t, "the visit".into(), MINUTE, 100, 10)
                .await
                .unwrap()
        );
        assert_eq!(
            b.session(k).await.unwrap(),
            Some((t, "the visit".to_string()))
        );
        assert_eq!(b.count_preview(k, 3).await.unwrap(), Preview::Counted);
        assert_eq!(a.count_preview(k, 3).await.unwrap(), Preview::Counted);
        assert_eq!(b.count_preview(k, 3).await.unwrap(), Preview::Counted);
        assert_eq!(a.count_preview(k, 3).await.unwrap(), Preview::Limited);
        assert_eq!(b.count_preview(k, 3).await.unwrap(), Preview::Limited);
        b.end_session(k).await.unwrap();
        assert_eq!(a.session(k).await.unwrap(), None);
        assert_eq!(a.count_preview(k, 3).await.unwrap(), Preview::Missing);
        assert_eq!(a.count_preview(key(21), 3).await.unwrap(), Preview::Missing);
    }

    /// Kimi review of GW-SHARED, finding 1: a session claimed for a filing on one replica gives
    /// no payload, no preview and no second claim on any replica until it is released; a
    /// released session works again; an ended one is gone.
    pub async fn a_claimed_session_is_used_once(a: &dyn ReportStore, b: &dyn ReportStore) {
        let t = TenantId::new();
        let k = key(25);
        assert!(
            a.put(Kind::Session, k, t, "filing".into(), MINUTE, 100, 10)
                .await
                .unwrap()
        );
        assert!(a.claim_session(k).await.unwrap());
        assert!(!b.claim_session(k).await.unwrap(), "a second claim");
        assert_eq!(b.session(k).await.unwrap(), None, "a claimed session read");
        assert_eq!(b.count_preview(k, 10).await.unwrap(), Preview::Missing);
        b.release_session(k).await.unwrap();
        assert_eq!(a.session(k).await.unwrap(), Some((t, "filing".to_string())));
        assert_eq!(a.count_preview(k, 10).await.unwrap(), Preview::Counted);
        assert!(b.claim_session(k).await.unwrap());
        a.end_session(k).await.unwrap();
        assert!(!b.claim_session(k).await.unwrap(), "an ended session");
        b.release_session(k).await.unwrap();
        assert_eq!(b.session(k).await.unwrap(), None);
        // A code or an unknown key is never claimed.
        assert!(!a.claim_session(key(26)).await.unwrap());
        assert!(
            a.put(Kind::Code, key(27), t, "code".into(), MINUTE, 100, 10)
                .await
                .unwrap()
        );
        assert!(!b.claim_session(key(27)).await.unwrap());
        b.take_code(key(27)).await.unwrap();
    }

    /// Review of G-4, finding 2, and backlog T-234: the per-tenant share and the full map hold
    /// across replicas; a full map never ends another tenant's entry, whether that tenant holds
    /// fewer, as many or more entries than the requester.
    pub async fn entries_are_bounded_per_tenant_and_in_all(
        a: &dyn ReportStore,
        b: &dyn ReportStore,
    ) {
        for kind in [Kind::Code, Kind::Session] {
            let stores = [a, b];
            let put = |i: u32, t: TenantId| {
                let s = stores[(i % 2) as usize];
                async move {
                    s.put(kind, key(1000 + i), t, format!("p{i}"), MINUTE, 10, 4)
                        .await
                        .unwrap()
                }
            };
            let (equal, big, small, attacker) = (
                TenantId::new(),
                TenantId::new(),
                TenantId::new(),
                TenantId::new(),
            );
            for i in 100..103 {
                assert!(put(i, equal).await);
            }
            for i in 200..204 {
                assert!(put(i, big).await);
            }
            // The tenant's share (4) holds on both replicas together.
            assert!(!put(204, big).await, "{kind:?}: the share did not hold");
            assert!(put(300, small).await);
            for i in 400..402 {
                assert!(put(i, attacker).await);
            }
            // Full (10): a tenant without an entry is refused, and nobody's entry goes.
            let newcomer = TenantId::new();
            assert!(
                !put(500, newcomer).await,
                "{kind:?}: a full map took a newcomer"
            );
            // The attacker's new entries take the place of its own oldest entries.
            for i in 402..420 {
                assert!(put(i, attacker).await, "{kind:?}: entry {i}");
            }
            let victims = (100..103).chain(200..204).chain([300]);
            for i in victims {
                let k = key(1000 + i);
                let alive = match kind {
                    Kind::Code => {
                        // Taking spends it: put it back at once.
                        a.take_code(k).await.unwrap().is_some()
                    }
                    Kind::Session => b.session(k).await.unwrap().is_some(),
                };
                assert!(alive, "{kind:?}: the victim's entry {i} went");
            }
            match kind {
                Kind::Code => {
                    assert_eq!(b.take_code(key(1400)).await.unwrap(), None);
                    assert!(b.take_code(key(1419)).await.unwrap().is_some());
                }
                Kind::Session => {
                    assert_eq!(a.session(key(1400)).await.unwrap(), None);
                    assert!(a.session(key(1419)).await.unwrap().is_some());
                    for i in (100..103).chain(200..204).chain([300]).chain(400..420) {
                        a.end_session(key(1000 + i)).await.unwrap();
                    }
                }
            }
            // Removed entries free their tenant's share and the map.
            let fresh = TenantId::new();
            assert!(put(600, fresh).await, "{kind:?}: a freed map refused");
            match kind {
                Kind::Code => {
                    b.take_code(key(1600)).await.unwrap();
                    for i in 400..420 {
                        a.take_code(key(1000 + i)).await.unwrap();
                    }
                }
                Kind::Session => b.end_session(key(1600)).await.unwrap(),
            }
        }
    }

    /// T-235: the limit windows count the requests of all replicas together, a refused request
    /// counts nowhere, and a window starts again after its time.
    pub async fn limits_are_shared_across_replicas(a: &dyn ReportStore, b: &dyn ReportStore) {
        let t = TenantId::new();
        let window = Duration::from_millis(600);
        let app = (2u8, key(30), 3u32);
        let visitor = |i: u32| Some((1u8, key(40 + i), 2u32));
        assert!(
            a.admit(t, &[app], visitor(0), window, 100, 100)
                .await
                .unwrap()
        );
        assert!(
            b.admit(t, &[app], visitor(0), window, 100, 100)
                .await
                .unwrap()
        );
        // The visitor's bucket (2) is full across both replicas; the app's did not count it.
        assert!(
            !a.admit(t, &[app], visitor(0), window, 100, 100)
                .await
                .unwrap()
        );
        assert!(
            b.admit(t, &[app], visitor(1), window, 100, 100)
                .await
                .unwrap()
        );
        // The app's bucket (3) is full: other visitors are refused on both replicas.
        assert!(
            !a.admit(t, &[app], visitor(2), window, 100, 100)
                .await
                .unwrap()
        );
        assert!(
            !b.admit(t, &[app], visitor(3), window, 100, 100)
                .await
                .unwrap()
        );
        // The refused visitors were not counted: alone, each still has its 2.
        for i in [2, 3] {
            assert!(a.admit(t, &[], visitor(i), window, 100, 100).await.unwrap());
            assert!(b.admit(t, &[], visitor(i), window, 100, 100).await.unwrap());
            assert!(!a.admit(t, &[], visitor(i), window, 100, 100).await.unwrap());
        }
        // Another tenant has its own buckets under the same keys.
        let other = TenantId::new();
        assert!(
            b.admit(other, &[app], visitor(0), window, 100, 100)
                .await
                .unwrap()
        );
        // A bucket of 0 refuses.
        assert!(
            !a.admit(t, &[(5u8, key(50), 0)], None, window, 100, 100)
                .await
                .unwrap()
        );
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(
            b.admit(t, &[app], visitor(0), window, 100, 100)
                .await
                .unwrap()
        );
    }

    /// T-233 (card REPORT-LIM): a request counts in several buckets of the visitors' map (a
    /// fresh visit cookie and the bucket of its address) only when each has room, on every
    /// replica, and a refused request counts in none of them.
    pub async fn every_visitor_bucket_must_have_room(a: &dyn ReportStore, b: &dyn ReportStore) {
        let t = TenantId::new();
        let window = Duration::from_secs(60);
        let app = (2u8, key(70), 4u32);
        let address = |i: u32| (7u8, key(71 + i), 3u32);
        let cookie = |i: u32| (1u8, key(80 + i), 10u32);
        // A fresh cookie each time: the address's bucket (3) holds across both replicas.
        for i in 0..3u32 {
            let s = if i % 2 == 0 { a } else { b };
            assert!(
                s.admit_all(t, &[app], &[cookie(i), address(0)], window, 100, 100)
                    .await
                    .unwrap(),
                "request {i}"
            );
        }
        for (i, s) in [(3u32, a), (4, b)] {
            assert!(
                !s.admit_all(t, &[app], &[cookie(i), address(0)], window, 100, 100)
                    .await
                    .unwrap(),
                "a fresh cookie {i} got past the address's bucket"
            );
        }
        // The refused requests counted nowhere: the app's bucket has room for one more (4),
        // and a refused cookie still has all of its own.
        assert!(
            b.admit_all(t, &[app], &[cookie(3), address(1)], window, 100, 100)
                .await
                .unwrap()
        );
        assert!(
            !a.admit_all(t, &[app], &[cookie(4), address(2)], window, 100, 100)
                .await
                .unwrap(),
            "the app's bucket did not hold"
        );
        // The address of the refused request did not count (Kimi round 1 of REPORT-LIM,
        // finding 2): alone, with room for one, it is admitted once.
        let (kind, k, _) = address(2);
        assert!(
            b.admit_all(t, &[], &[(kind, k, 1)], window, 100, 100)
                .await
                .unwrap(),
            "a refused request counted in its address's bucket"
        );
        assert!(
            !a.admit_all(t, &[], &[(kind, k, 1)], window, 100, 100)
                .await
                .unwrap()
        );
        for _ in 0..10 {
            assert!(
                a.admit_all(t, &[], &[cookie(4)], window, 100, 100)
                    .await
                    .unwrap()
            );
        }
        assert!(
            !b.admit_all(t, &[], &[cookie(4)], window, 100, 100)
                .await
                .unwrap()
        );
    }

    /// Deletes every window of the stores (the windows of the cases before).
    async fn no_windows(s: &dyn ReportStore) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        s.sweep(Duration::from_millis(1)).await.unwrap();
    }

    /// Review of G-4, finding 2: a full window map lets the tenant's own oldest window go; it
    /// never refuses a new visitor of a tenant that holds windows.
    pub async fn a_full_window_map_never_refuses_everybody(
        a: &dyn ReportStore,
        b: &dyn ReportStore,
    ) {
        no_windows(a).await;
        let t = TenantId::new();
        let window = Duration::from_secs(60);
        let app = (2u8, key(60), 1000u32);
        for i in 0..40u32 {
            let s = if i % 2 == 0 { a } else { b };
            assert!(
                s.admit(t, &[app], Some((1u8, key(100 + i), 1)), window, 8, 8)
                    .await
                    .unwrap(),
                "visitor {i} was refused"
            );
        }
        // The newest visitors still hold their window; the app's bucket counted every one.
        assert!(
            !a.admit(t, &[], Some((1u8, key(139), 1)), window, 8, 8)
                .await
                .unwrap()
        );
        assert!(
            !b.admit(t, &[(2u8, key(60), 40)], None, window, 8, 8)
                .await
                .unwrap()
        );
        if let Some(s) = a.sizes() {
            assert!(s.visitor_windows <= 8, "{s:?}");
        }
    }

    /// Kimi review of GW-SHARED, round 3: a full window map, or a tenant at its share, never
    /// ends another tenant's window, on any replica. The victim's windows keep their counts
    /// while another tenant's new visitors come and go; a tenant that holds no window in a
    /// full map is refused, and its request counts nowhere.
    pub async fn a_full_window_map_never_ends_another_tenants_window(
        a: &dyn ReportStore,
        b: &dyn ReportStore,
    ) {
        no_windows(a).await;
        let window = Duration::from_secs(60);
        // At most 10 windows in each map, at most 4 of one tenant.
        let (cap, share) = (10usize, 4usize);
        let visitor = |i: u32, max: u32| Some((1u8, key(200 + i), max));
        let victim = TenantId::new();
        for i in 0..3 {
            assert!(
                a.admit(victim, &[], visitor(i, 2), window, cap, share)
                    .await
                    .unwrap()
            );
        }
        // The attacker's new visitors take the place of its own oldest windows (its share).
        let attacker = TenantId::new();
        for i in 10..60u32 {
            let s = if i % 2 == 0 { a } else { b };
            assert!(
                s.admit(attacker, &[], visitor(i, 1), window, cap, share)
                    .await
                    .unwrap(),
                "the attacker's visitor {i}"
            );
        }
        assert!(
            !a.admit(attacker, &[], visitor(59, 1), window, cap, share)
                .await
                .unwrap(),
            "the attacker's newest window went"
        );
        if let Some(s) = a.sizes() {
            assert_eq!(s.visitor_windows, 3 + share, "{s:?}");
        }
        // The victim's windows kept their counts (1 of 2): one more each, then refused.
        for i in 0..3 {
            assert!(
                b.admit(victim, &[], visitor(i, 2), window, cap, share)
                    .await
                    .unwrap(),
                "the victim's visitor {i}"
            );
            assert!(
                !a.admit(victim, &[], visitor(i, 2), window, cap, share)
                    .await
                    .unwrap(),
                "the victim's window {i} went"
            );
        }
        // A third tenant fills the map (3 + 4 + 3 = 10).
        let third = TenantId::new();
        for i in 100..103 {
            assert!(
                b.admit(third, &[], visitor(i, 5), window, cap, share)
                    .await
                    .unwrap()
            );
        }
        // Full: a tenant that holds no visitor window is refused, and its request counts in
        // none of its buckets.
        let newcomer = TenantId::new();
        let app = (2u8, key(150), 1u32);
        assert!(
            !a.admit(newcomer, &[app], visitor(120, 5), window, cap, share)
                .await
                .unwrap(),
            "a full map took a newcomer"
        );
        assert!(
            b.admit(newcomer, &[app], None, window, cap, share)
                .await
                .unwrap(),
            "the refused request counted in the app's bucket"
        );
        assert!(
            !a.admit(newcomer, &[app], None, window, cap, share)
                .await
                .unwrap()
        );
        // The attacker and the victim still get new windows, from their own.
        for i in 60..80u32 {
            assert!(
                a.admit(attacker, &[], visitor(i, 1), window, cap, share)
                    .await
                    .unwrap(),
                "the attacker's visitor {i}"
            );
        }
        for i in 0..3 {
            assert!(
                !b.admit(victim, &[], visitor(i, 2), window, cap, share)
                    .await
                    .unwrap(),
                "the victim's window {i} went in a full map"
            );
        }
        for i in 100..103 {
            assert!(
                a.admit(third, &[], visitor(i, 5), window, cap, share)
                    .await
                    .unwrap(),
                "the third tenant's window {i} went"
            );
        }
        assert!(
            b.admit(victim, &[], visitor(3, 2), window, cap, share)
                .await
                .unwrap(),
            "the victim's new visitor"
        );
        if let Some(s) = a.sizes() {
            assert!(s.visitor_windows <= cap, "{s:?}");
        }
    }

    /// The sweep deletes expired codes, sessions and windows.
    pub async fn the_sweep_deletes_what_expired(a: &dyn ReportStore, b: &dyn ReportStore) {
        let t = TenantId::new();
        let short = Duration::from_millis(200);
        assert!(
            a.put(Kind::Code, key(70), t, "c".into(), short, 100, 10)
                .await
                .unwrap()
        );
        assert!(
            a.put(Kind::Session, key(71), t, "s".into(), short, 100, 10)
                .await
                .unwrap()
        );
        assert!(
            a.admit(t, &[], Some((3u8, key(72), 5)), short, 100, 100)
                .await
                .unwrap()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(b.sweep(short).await.unwrap() >= 3);
        if let Some(s) = a.sizes() {
            assert_eq!(s.codes + s.sessions, 0, "{s:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_memory_store_conforms() {
        let s = MemoryReportStore::new();
        conformance::all(&s, &s).await;
    }

    #[test]
    fn windows_count_per_key_and_reset() {
        let mut w = Windows::default();
        let t = TenantId::new();
        let k = [1u8; 32];
        let window = Duration::from_millis(50);
        let v = |kind, key| [(kind, key, 2)];
        assert!(w.admit(t, &[], &v(1, k), window, 100, 100));
        assert!(w.admit(t, &[], &v(1, k), window, 100, 100));
        assert!(!w.admit(t, &[], &v(1, k), window, 100, 100));
        // Another kind or key has its own count.
        assert!(w.admit(t, &[], &v(2, k), window, 100, 100));
        assert!(w.admit(t, &[], &v(1, [2u8; 32]), window, 100, 100));
        std::thread::sleep(Duration::from_millis(60));
        assert!(w.admit(t, &[], &v(1, k), window, 100, 100));
    }

    /// Review of G-4, finding 2: the app's bucket is checked first, and a request that a
    /// bucket refuses counts in no other bucket.
    #[test]
    fn a_refused_request_counts_nowhere() {
        let mut w = Windows::default();
        let t = TenantId::new();
        let window = Duration::from_secs(60);
        let app = (2u8, [7u8; 32], 1);
        assert!(w.admit(t, &[app], &[(1u8, [1u8; 32], 5)], window, 100, 100));
        assert_eq!(w.visitors.counts.len(), 1);
        // The app is full: other visitors are refused and get no entry.
        for i in 2..50u8 {
            assert!(!w.admit(t, &[app], &[(1u8, [i; 32], 5)], window, 100, 100));
        }
        assert_eq!(w.visitors.counts.len(), 1, "a refused request made entries");
        // The visitor's own bucket refuses: the app's bucket did not count it.
        let mut w = Windows::default();
        let t = TenantId::new();
        let visitor = [(1u8, [1u8; 32], 1)];
        let app = (2u8, [7u8; 32], 2);
        assert!(w.admit(t, &[app], &visitor, window, 100, 100));
        assert!(!w.admit(t, &[app], &visitor, window, 100, 100));
        assert!(w.admit(t, &[app], &[(1u8, [2u8; 32], 1)], window, 100, 100));
    }

    /// Review of G-4, finding 2: a full window map lets the tenant's own oldest entry go; it
    /// never refuses a new visitor of a tenant that holds windows.
    #[test]
    fn a_full_window_map_never_refuses_everybody() {
        let mut w = Windows::default();
        let t = TenantId::new();
        let window = Duration::from_secs(60);
        for i in 0..=255u8 {
            assert!(
                w.admit(t, &[], &[(1u8, [i; 32], 1)], window, 16, 16),
                "visitor {i} was refused"
            );
        }
        assert!(w.visitors.counts.len() <= 16);
        assert_eq!(w.visitors.counts.len(), w.visitors.order.len());
    }

    /// Review of G-4, finding 2: codes and sessions are bounded per tenant. Kimi review of
    /// G-4, round 4, finding 1: a full map never ends another tenant's live entry, whether
    /// that tenant holds fewer, as many or more entries than the requester.
    #[test]
    fn pending_entries_are_bounded_per_tenant_and_in_all() {
        let ttl = Duration::from_secs(60);
        let mut p: Pending<u32> = Pending::default();
        let (a, b) = (TenantId::new(), TenantId::new());
        let key = |i: u32| crate::core_api::credential_key(&format!("k{i}"));
        // Tenant a holds its share (2 of 4): only tenant a is refused.
        assert!(p.insert(key(1), a, 1, ttl, 4, 2));
        assert!(p.insert(key(2), a, 2, ttl, 4, 2));
        assert!(!p.insert(key(3), a, 3, ttl, 4, 2));
        assert!(p.insert(key(4), b, 4, ttl, 4, 2));
        assert!(p.insert(key(5), b, 5, ttl, 4, 2));
        // Full: a new tenant that holds nothing is refused; nobody's entry goes.
        let c = TenantId::new();
        assert!(!p.insert(key(6), c, 6, ttl, 4, 2));
        assert_eq!(p.len(), 4);
        for i in [1, 2, 4, 5] {
            assert!(p.live_mut(&key(i)).is_some(), "entry {i} went");
        }
        assert!(p.live_mut(&key(6)).is_none());
        // The victims hold codes or sessions first (an equal, a larger and a smaller holder);
        // the attacker fills the rest of the map and keeps asking.
        let mut q: Pending<u32> = Pending::default();
        let (equal, big, small, attacker) = (
            TenantId::new(),
            TenantId::new(),
            TenantId::new(),
            TenantId::new(),
        );
        for i in 100..103 {
            assert!(q.insert(key(i), equal, i, ttl, 10, 4));
        }
        for i in 200..204 {
            assert!(q.insert(key(i), big, i, ttl, 10, 4));
        }
        assert!(q.insert(key(300), small, 300, ttl, 10, 4));
        for i in 400..402 {
            assert!(q.insert(key(i), attacker, i, ttl, 10, 4));
        }
        assert_eq!(q.len(), 10);
        for i in 402..500 {
            // Full: the attacker's new entry takes the place of its own oldest entry.
            assert!(q.insert(key(i), attacker, i, ttl, 10, 4));
            assert_eq!(q.len(), 10);
        }
        let victims = (100..103).chain(200..204).chain([300]);
        for i in victims {
            assert!(q.live_mut(&key(i)).is_some(), "the victim's entry {i} went");
        }
        assert!(
            q.live_mut(&key(400)).is_none(),
            "the attacker's oldest goes"
        );
        assert!(q.live_mut(&key(499)).is_some());
        // A tenant without an entry in the full map is refused, and only it.
        assert!(!q.insert(key(600), TenantId::new(), 600, ttl, 10, 4));
        assert_eq!(q.remove(&key(300)).map(|e| e.value), Some(300));
        assert!(q.insert(key(601), TenantId::new(), 601, ttl, 10, 4));
        // A removed entry frees its tenant's share (and a place in the full map).
        assert_eq!(p.remove(&key(5)).map(|e| e.value), Some(5));
        let e = TenantId::new();
        assert!(p.insert(key(7), e, 7, ttl, 4, 1));
        assert!(!p.insert(key(8), e, 8, ttl, 4, 1));
        assert_eq!(p.remove(&key(7)).map(|e| e.value), Some(7));
        assert!(p.insert(key(8), e, 8, ttl, 4, 1));
        // Expired entries go first.
        let mut p: Pending<u32> = Pending::default();
        assert!(p.insert(key(1), a, 1, Duration::ZERO, 4, 1));
        assert!(p.insert(key(2), a, 2, Duration::ZERO, 4, 1));
        assert_eq!(p.len(), 1);
    }

    /// Expired entries go first (the life of each entry, not the map's).
    #[test]
    fn expired_entries_go_first() {
        let mut p: Pending<u32> = Pending::default();
        let a = TenantId::new();
        let k = |i: u32| crate::core_api::credential_key(&format!("k{i}"));
        assert!(p.insert(k(1), a, 1, Duration::ZERO, 4, 1));
        assert!(p.insert(k(2), a, 2, Duration::ZERO, 4, 1));
        assert_eq!(p.len(), 1);
    }

    #[tokio::test]
    async fn sealed_payloads_open_only_in_their_own_row() {
        let tokens = UserTokenSigner::from_seed("https://x", [7u8; 32]).unwrap();
        let other = UserTokenSigner::from_seed("https://x", [8u8; 32]).unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/none")
            .unwrap();
        let s = PgReportStore::new(pool.clone(), &tokens);
        let t = TenantId::new();
        let k = [1u8; 32];
        let sealed = s.seal(Kind::Session, &k, t, "{\"session\":\"secret-value\"}");
        assert!(
            !String::from_utf8_lossy(&sealed).contains("secret-value"),
            "the payload is not sealed"
        );
        assert_eq!(
            s.open(Kind::Session, &k, t, &sealed).as_deref(),
            Some("{\"session\":\"secret-value\"}")
        );
        // Another row (kind, key or tenant) or another gateway key: it does not open.
        assert!(s.open(Kind::Code, &k, t, &sealed).is_none());
        assert!(s.open(Kind::Session, &[2u8; 32], t, &sealed).is_none());
        assert!(
            s.open(Kind::Session, &k, TenantId::new(), &sealed)
                .is_none()
        );
        let s2 = PgReportStore::new(pool, &other);
        assert!(s2.open(Kind::Session, &k, t, &sealed).is_none());
    }
}

#[cfg(test)]
mod account_inventory;
