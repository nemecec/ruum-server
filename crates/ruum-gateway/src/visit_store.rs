//! The visit map shared by every gateway replica (card REPORT-5, backlog T-325).
//!
//! Each gateway process keeps its own [`Visits`]: the traces that a page proved and the
//! raw-copy locators the core gave back for the visit's browser telemetry. A report attaches only
//! records of that map (review R1). With two replicas, the replica that serves the preview or the
//! filing knew only its own part, so a report missed the records whose requests or batches
//! reached the other replica (fewer records, never another visit's).
//!
//! Now each replica also writes its new entries to a [`VisitStore`] that every replica reads:
//!
//! - [`Visits`] keeps an outbox of new entries (only when the shared map is on), bounded in all
//!   and per tenant (`session::OUTBOX_PER_TENANT`: one busy tenant cannot fill it), and
//!   [`spawn_visit_flusher`] writes it in batches about once a second ([`SharedVisits::flush`]).
//!   No request of an app waits for the store (the press of the report button waits for a round of
//!   the flusher, at most two seconds: [`SharedVisits::written`]); a full outbox or a failed write drops entries (counted and
//!   logged without values), so a stuck store never slows an app or grows the memory.
//! - A report reads the shared entries of its visit ([`SharedVisits::fetch`]) and merges them with
//!   the replica's own map (`reports::visit_wire`), with the same filters: the same tenant, app,
//!   deployment and session, at most 64 traces and 256 locators. When the store fails, the report
//!   uses the replica's own map, as before this card.
//!
//! [`PgVisitStore`] keeps the entries in the platform's Postgres through the three narrow
//! functions of migration 0046 (the role `ruum_gateway` still reads and writes no table).
//! [`MemoryVisitStore`] keeps them in this process: for tests and for a gateway without a
//! database. Both have the same rules (the conformance suite [`conformance`] runs on both):
//!
//! - Entries are scoped by tenant and visit: the row key is a keyed BLAKE3 hash of the hash of
//!   the page's code (the key is derived from the user-token key that every replica holds), so a
//!   reader of the table or of a backup cannot link a known code to its rows.
//! - Per visit and tenant at most [`TRACES_PER_VISIT`] traces and [`RECORDS_PER_VISIT`] locators
//!   (the oldest go first). In all at most `max` entries, per tenant at most `tenant_max`: a
//!   tenant at its share, or in a full store, lets go its own oldest entry; a tenant that holds
//!   none in a full store gets nothing stored. A write never ends another tenant's entry
//!   (backlog T-234).
//! - Entries live [`VISIT_TTL`] (an hour); a sweep every minute deletes expired ones.
//!
//! [`PgVisitStore`] seals each payload (the trace ID or the locator, the hash of the app session
//! secret, the app and the deployment) with AES-256-GCM under a key derived from the user-token
//! key, bound to the kind, the row key and the tenant, so a payload opens only in its own visit.
//! No error of a store carries a value.

use crate::Gateway;
use crate::reports::store::{StoreError, StoreResult};
use crate::session::{
    Outgoing, RECORDS_PER_VISIT, TRACES_PER_VISIT, VisitEntry, VisitRecord, VisitSite, VisitTrace,
    Visits,
};
use crate::token::UserTokenSigner;
use async_trait::async_trait;
use ruum_core::telemetry::raw_copy::RecordId;
use ruum_core::{NodeId, TenantId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a shared entry lives.
pub const VISIT_TTL: Duration = Duration::from_secs(3600);
/// The most shared entries in all (migration 0046 caps it at 200,000).
pub const VISIT_ENTRIES_MAX: usize = 100_000;
/// The most shared entries of one tenant (an eighth of [`VISIT_ENTRIES_MAX`]).
pub const VISIT_ENTRIES_PER_TENANT: usize = 12_500;
/// The most entries of one write (migration 0046 refuses more).
pub const PUT_BATCH: usize = 512;
/// The longest sealed payload (migration 0046 refuses longer ones).
pub const PAYLOAD_MAX: usize = 4096;
/// How often the flusher writes the outbox.
pub const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// How long the press of the report button waits for its traces to be written.
const WRITTEN_WAIT: Duration = Duration::from_secs(2);
/// The pause after a round that a press of the report button asked for.
const SOONEST: Duration = Duration::from_millis(100);
/// The sweep runs every this many flushes (about a minute).
const SWEEP_EVERY_FLUSHES: u32 = 60;
/// The most connections of the visit store's own pool (Kimi's final re-check of run 39). The
/// visit store never uses the report store's pool: that pool's four connections are counted
/// for the report state (at most three admissions, so codes, sessions and the report sweep
/// always have one), and the flusher, the sweep and the reads of previews and filings would
/// take connections outside that count. One connection keeps the gateway at 8 + 4 + 1 = 13
/// per pod, so two replicas and a surge pod fit the role limit of 40
/// (`deploy/staging/README.md` "Connection budget").
pub const VISIT_POOL_SIZE: u32 = 1;
/// The longest wait of the visit store for its connection. A read that gets none in time
/// fails, and the report uses the replica's own map (fewer records, never another visit's);
/// a flush that gets none drops that round (the replica's own map still has the entries).
pub const VISIT_POOL_WAIT: Duration = Duration::from_secs(1);

/// A trace or a raw-copy locator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntryKind {
    Trace,
    Record,
}

impl EntryKind {
    fn code(self) -> i16 {
        match self {
            EntryKind::Trace => 1,
            EntryKind::Record => 2,
        }
    }

    fn of(code: i16) -> Option<Self> {
        match code {
            1 => Some(EntryKind::Trace),
            2 => Some(EntryKind::Record),
            _ => None,
        }
    }

    /// The most entries of the kind per visit (as the replica's own map).
    pub fn cap(self) -> usize {
        match self {
            EntryKind::Trace => TRACES_PER_VISIT,
            EntryKind::Record => RECORDS_PER_VISIT,
        }
    }

    fn name(self) -> &'static str {
        match self {
            EntryKind::Trace => "trace",
            EntryKind::Record => "record",
        }
    }
}

/// One entry as a store gets it: the tenant, the row key of the visit, the kind and the payload
/// (text; [`PgVisitStore`] seals it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredEntry {
    pub tenant: TenantId,
    pub visit: [u8; 32],
    pub kind: EntryKind,
    pub payload: String,
}

/// The shared entries of visits.
#[async_trait]
pub trait VisitStore: Send + Sync {
    /// Stores `entries` in their order, each living `ttl`, with the bounds of the module docs
    /// (`max` in all, `tenant_max` per tenant). The number stored.
    async fn put(
        &self,
        entries: &[StoredEntry],
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> StoreResult<u64>;

    /// The live entries of the visit `visit` of `tenant`, oldest first.
    async fn get(&self, tenant: TenantId, visit: [u8; 32])
    -> StoreResult<Vec<(EntryKind, String)>>;

    /// Deletes expired entries: how many.
    async fn sweep(&self) -> StoreResult<u64>;
}

// ---------------------------------------------------------------------------- in memory

struct MemRow {
    tenant: TenantId,
    visit: [u8; 32],
    kind: EntryKind,
    expires: Instant,
    payload: String,
}

#[derive(Default)]
struct MemRows {
    next: u64,
    rows: BTreeMap<u64, MemRow>,
}

impl MemRows {
    fn drop_expired(&mut self, now: Instant) -> u64 {
        let before = self.rows.len();
        self.rows.retain(|_, r| now < r.expires);
        (before - self.rows.len()) as u64
    }

    /// Removes the oldest row of `tenant` that `keep` accepts; `false` when there is none.
    fn evict_oldest(&mut self, keep: impl Fn(&MemRow) -> bool) -> bool {
        let seq = self.rows.iter().find(|(_, r)| keep(r)).map(|(s, _)| *s);
        match seq {
            Some(s) => {
                self.rows.remove(&s);
                true
            }
            None => false,
        }
    }
}

/// The shared visit map in this process (tests; a gateway without a database). Several
/// gateways of one process may share one (the replica tests).
#[derive(Default)]
pub struct MemoryVisitStore {
    inner: Mutex<MemRows>,
}

impl MemoryVisitStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many entries it holds (tests).
    pub fn len(&self) -> usize {
        self.inner.lock().expect("visit store lock").rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl VisitStore for MemoryVisitStore {
    async fn put(
        &self,
        entries: &[StoredEntry],
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> StoreResult<u64> {
        let max = max.clamp(1, 200_000);
        let tenant_max = tenant_max.clamp(1, max);
        let ttl = ttl.clamp(Duration::from_millis(1), VISIT_TTL);
        let mut m = self.inner.lock().expect("visit store lock");
        let now = Instant::now();
        m.drop_expired(now);
        let mut done = 0;
        for e in entries {
            let same_visit =
                |r: &MemRow| r.tenant == e.tenant && r.visit == e.visit && r.kind == e.kind;
            while m.rows.values().filter(|r| same_visit(r)).count() >= e.kind.cap() {
                if !m.evict_oldest(same_visit) {
                    break;
                }
            }
            let mut room = true;
            while m.rows.values().filter(|r| r.tenant == e.tenant).count() >= tenant_max
                || m.rows.len() >= max
            {
                if !m.evict_oldest(|r| r.tenant == e.tenant) {
                    room = false;
                    break;
                }
            }
            if !room {
                continue;
            }
            let seq = m.next;
            m.next += 1;
            m.rows.insert(
                seq,
                MemRow {
                    tenant: e.tenant,
                    visit: e.visit,
                    kind: e.kind,
                    expires: now + ttl,
                    payload: e.payload.clone(),
                },
            );
            done += 1;
        }
        Ok(done)
    }

    async fn get(
        &self,
        tenant: TenantId,
        visit: [u8; 32],
    ) -> StoreResult<Vec<(EntryKind, String)>> {
        let m = self.inner.lock().expect("visit store lock");
        let now = Instant::now();
        Ok(m.rows
            .values()
            .filter(|r| r.tenant == tenant && r.visit == visit && now < r.expires)
            .map(|r| (r.kind, r.payload.clone()))
            .collect())
    }

    async fn sweep(&self) -> StoreResult<u64> {
        Ok(self
            .inner
            .lock()
            .expect("visit store lock")
            .drop_expired(Instant::now()))
    }
}

// ---------------------------------------------------------------------------- Postgres

/// The shared visit map in Postgres (migration 0046), through the narrow functions that the
/// gateway's role may execute. The gateway gives it a pool of its own ([`PgVisitStore::pool`]:
/// one connection, bounded waits), so it never takes the connections of the host lookups or of
/// the report state.
pub struct PgVisitStore {
    pool: sqlx::PgPool,
    /// The sealing key of payloads (derived from the user-token key).
    key: [u8; 32],
}

/// A database error without values (as the report store's).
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
    StoreError(format!("visit store {op}: {what}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl PgVisitStore {
    /// The settings of the visit store's own pool: at most [`VISIT_POOL_SIZE`] connections, and
    /// an operation that gets none within [`VISIT_POOL_WAIT`] fails.
    pub fn pool_options() -> sqlx::postgres::PgPoolOptions {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(VISIT_POOL_SIZE)
            .acquire_timeout(VISIT_POOL_WAIT)
    }

    /// The store's own pool of the database `url` (connected when first used), with the
    /// statement and lock timeouts of the report store
    /// ([`crate::reports::PgReportStore::connect_options`]).
    pub fn pool(url: &str) -> Result<sqlx::PgPool, sqlx::Error> {
        let base: sqlx::postgres::PgConnectOptions = url.parse()?;
        Ok(Self::pool_options()
            .connect_lazy_with(crate::reports::PgReportStore::connect_options(base)))
    }

    /// A store over `pool` (the gateway's role) that seals payloads with a key derived from
    /// `tokens` (the same on every replica).
    pub fn new(pool: sqlx::PgPool, tokens: &UserTokenSigner) -> Self {
        PgVisitStore {
            pool,
            key: tokens.visit_map_keys().0,
        }
    }

    /// The associated data of a sealed payload: the kind, the row key and the tenant, so a
    /// payload opens only in its own visit.
    fn aad(kind: EntryKind, visit: &[u8; 32], tenant: TenantId) -> String {
        format!(
            "ruum-gateway-visit\0{}\0{}\0{}",
            kind.name(),
            hex(visit),
            tenant.0
        )
    }

    fn seal(&self, e: &StoredEntry) -> Vec<u8> {
        ruum_core::paging::seal_cursor(
            &self.key,
            &Self::aad(e.kind, &e.visit, e.tenant),
            &e.payload,
        )
        .into_bytes()
    }

    fn open(
        &self,
        kind: EntryKind,
        visit: &[u8; 32],
        tenant: TenantId,
        sealed: &[u8],
    ) -> Option<String> {
        let text = std::str::from_utf8(sealed).ok()?;
        ruum_core::paging::open_cursor(&self.key, &Self::aad(kind, visit, tenant), text)
    }
}

fn int(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

#[async_trait]
impl VisitStore for PgVisitStore {
    async fn put(
        &self,
        entries: &[StoredEntry],
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> StoreResult<u64> {
        let mut done = 0u64;
        for chunk in entries.chunks(PUT_BATCH) {
            let mut tenants = Vec::with_capacity(chunk.len());
            let mut visits = Vec::with_capacity(chunk.len());
            let mut kinds = Vec::with_capacity(chunk.len());
            let mut payloads = Vec::with_capacity(chunk.len());
            for e in chunk {
                let sealed = self.seal(e);
                if sealed.len() > PAYLOAD_MAX {
                    // Too long for the shared map (a locator with very many field paths): it
                    // stays in the replica's own map only.
                    continue;
                }
                tenants.push(e.tenant.0);
                visits.push(e.visit.to_vec());
                kinds.push(e.kind.code());
                payloads.push(sealed);
            }
            if tenants.is_empty() {
                continue;
            }
            let n = sqlx::query_scalar::<_, i32>(
                "select ruum_gateway_visit_put($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(tenants)
            .bind(visits)
            .bind(kinds)
            .bind(payloads)
            .bind(ttl.as_millis().clamp(1, VISIT_TTL.as_millis()) as i32)
            .bind(int(max))
            .bind(int(tenant_max))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("put", e))?;
            done += u64::try_from(n).unwrap_or(0);
        }
        Ok(done)
    }

    async fn get(
        &self,
        tenant: TenantId,
        visit: [u8; 32],
    ) -> StoreResult<Vec<(EntryKind, String)>> {
        let rows = sqlx::query_as::<_, (i16, Vec<u8>)>(
            "select kind, payload from ruum_gateway_visit_get($1, $2)",
        )
        .bind(tenant.0)
        .bind(&visit[..])
        .fetch_all(&self.pool)
        .await
        .map_err(|e| db_error("get", e))?;
        let mut out = Vec::with_capacity(rows.len());
        let mut unopened = 0usize;
        for (code, sealed) in rows {
            let opened = EntryKind::of(code)
                .and_then(|k| self.open(k, &visit, tenant, &sealed).map(|p| (k, p)));
            match opened {
                Some(e) => out.push(e),
                None => unopened += 1,
            }
        }
        if unopened > 0 {
            tracing::warn!(target: "ruum::gateway", count = unopened, "shared visit entries did not open");
        }
        Ok(out)
    }

    async fn sweep(&self) -> StoreResult<u64> {
        let n = sqlx::query_scalar::<_, i64>("select ruum_gateway_visit_sweep()")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| db_error("sweep", e))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

// ---------------------------------------------------------------------------- the gateway's side

/// The payload of a shared entry (inside the seal): what the replica's own map keeps, without
/// the tenant (the row has it). `s` is the hex of the hash of the app session secret.
#[derive(Serialize, Deserialize)]
struct Wire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    t: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r: Option<RecordId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    s: Option<String>,
    a: uuid::Uuid,
    d: uuid::Uuid,
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn encode(entry: &VisitEntry) -> (TenantId, EntryKind, String) {
    let (kind, site, session, t, r) = match entry {
        VisitEntry::Trace(t) => (
            EntryKind::Trace,
            t.site,
            t.session,
            Some(t.trace_id.clone()),
            None,
        ),
        VisitEntry::Record(r) => (
            EntryKind::Record,
            r.site,
            r.session,
            None,
            Some(r.record.clone()),
        ),
    };
    let wire = Wire {
        t,
        r,
        s: session.map(|h| hex(&h)),
        a: site.app.0,
        d: site.deployment,
    };
    let text = serde_json::to_string(&wire).unwrap_or_default();
    (site.tenant, kind, text)
}

fn decode(tenant: TenantId, kind: EntryKind, text: &str) -> Option<VisitEntry> {
    let w: Wire = serde_json::from_str(text).ok()?;
    let session = match &w.s {
        Some(s) => Some(unhex32(s)?),
        None => None,
    };
    let site = VisitSite {
        tenant,
        app: NodeId(w.a),
        deployment: w.d,
    };
    match (kind, w.t, w.r) {
        (EntryKind::Trace, Some(trace_id), None)
            if ruum_core::telemetry::is_trace_id(&trace_id) =>
        {
            Some(VisitEntry::Trace(VisitTrace {
                trace_id,
                session,
                site,
            }))
        }
        (EntryKind::Record, None, Some(record)) => Some(VisitEntry::Record(VisitRecord {
            record,
            session,
            site,
        })),
        _ => None,
    }
}

/// The gateway's handle of the shared visit map: off (no store) or a store and the key of the
/// row keys.
pub struct SharedVisits {
    store: Option<Arc<dyn VisitStore>>,
    hash_key: [u8; 32],
    max: usize,
    tenant_max: usize,
    /// Wakes the flusher before its next round ([`SharedVisits::written`]).
    soon: tokio::sync::Notify,
    /// How many rounds began, and the last one that ended.
    begun: std::sync::atomic::AtomicU64,
    ended: tokio::sync::watch::Sender<u64>,
}

impl SharedVisits {
    /// No shared map: reports use the replica's own map only.
    pub fn off() -> Self {
        SharedVisits {
            store: None,
            hash_key: [0u8; 32],
            max: VISIT_ENTRIES_MAX,
            tenant_max: VISIT_ENTRIES_PER_TENANT,
            soon: tokio::sync::Notify::new(),
            begun: std::sync::atomic::AtomicU64::new(0),
            ended: tokio::sync::watch::Sender::new(0),
        }
    }

    /// The shared map in `store`, with row keys from a key derived from `tokens`.
    pub fn new(store: Arc<dyn VisitStore>, tokens: &UserTokenSigner) -> Self {
        SharedVisits {
            store: Some(store),
            hash_key: tokens.visit_map_keys().1,
            max: VISIT_ENTRIES_MAX,
            tenant_max: VISIT_ENTRIES_PER_TENANT,
            soon: tokio::sync::Notify::new(),
            begun: std::sync::atomic::AtomicU64::new(0),
            ended: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Other bounds (tests).
    pub fn with_bounds(mut self, max: usize, tenant_max: usize) -> Self {
        self.max = max;
        self.tenant_max = tenant_max;
        self
    }

    pub fn is_on(&self) -> bool {
        self.store.is_some()
    }

    /// The row key of a visit: a keyed hash of the hash of its page code.
    fn row_key(&self, visit_hash: &[u8; 32]) -> [u8; 32] {
        *blake3::keyed_hash(&self.hash_key, visit_hash).as_bytes()
    }

    /// Waits until the flusher ([`spawn_visit_flusher`]) has written what is in the outbox now, at
    /// most [`WRITTEN_WAIT`]. For the press of the report button: the next request of the report
    /// may reach another replica, which must find the page's traces. The caller takes no
    /// connection, and all who wait share one round. When the store is too slow or fails, the
    /// report has fewer records, as with [`SharedVisits::fetch`].
    pub(crate) async fn written(&self) {
        if !self.is_on() {
            return;
        }
        // A round that began before now may have taken the outbox already: the next one counts.
        let round = self.begun.load(std::sync::atomic::Ordering::SeqCst) + 1;
        let mut ended = self.ended.subscribe();
        self.soon.notify_one();
        let done = ended.wait_for(|e| *e >= round);
        if tokio::time::timeout(WRITTEN_WAIT, done).await.is_err() {
            tracing::warn!(target: "ruum::gateway", "the shared visit map was not written in time for a report");
        }
    }

    /// Writes the waiting entries of `visits` (all of them, in batches). Per visit and kind only
    /// the newest that the store would keep go out. The number stored. On an error the rest of
    /// this round is dropped (the replica's own map still has them).
    pub async fn flush(&self, visits: &Visits) -> StoreResult<u64> {
        let Some(store) = &self.store else {
            return Ok(0);
        };
        let out = visits.take_outgoing(crate::session::OUTBOX_MAX);
        if out.is_empty() {
            return Ok(0);
        }
        let entries = self.coalesce(out);
        store
            .put(&entries, VISIT_TTL, self.max, self.tenant_max)
            .await
    }

    /// The entries to store: the newest `cap` per visit, tenant and kind, in their order.
    fn coalesce(&self, out: Vec<Outgoing>) -> Vec<StoredEntry> {
        let mut seen: HashMap<(TenantId, [u8; 32], EntryKind), usize> = HashMap::new();
        let mut keep: Vec<StoredEntry> = Vec::with_capacity(out.len());
        for o in out.into_iter().rev() {
            let (tenant, kind, payload) = encode(&o.entry);
            let visit = self.row_key(&o.visit);
            let n = seen.entry((tenant, visit, kind)).or_default();
            if *n >= kind.cap() {
                continue;
            }
            *n += 1;
            keep.push(StoredEntry {
                tenant,
                visit,
                kind,
                payload,
            });
        }
        keep.reverse();
        keep
    }

    /// The shared traces and locators of the visit `visit` (the page's code) of `tenant`, oldest
    /// first. Entries that do not decode are left out.
    pub async fn fetch(
        &self,
        visit: &str,
        tenant: TenantId,
    ) -> StoreResult<(Vec<VisitTrace>, Vec<VisitRecord>)> {
        let Some(store) = &self.store else {
            return Ok((Vec::new(), Vec::new()));
        };
        let key = self.row_key(&crate::core_api::credential_key(visit));
        let mut traces = Vec::new();
        let mut records = Vec::new();
        for (kind, text) in store.get(tenant, key).await? {
            match decode(tenant, kind, &text) {
                Some(VisitEntry::Trace(t)) => traces.push(t),
                Some(VisitEntry::Record(r)) => records.push(r),
                None => {}
            }
        }
        Ok((traces, records))
    }

    /// Deletes expired entries.
    pub async fn sweep(&self) -> StoreResult<u64> {
        match &self.store {
            Some(store) => store.sweep().await,
            None => Ok(0),
        }
    }
}

/// Writes the outbox of `gw.visits` every `every`, and sweeps about every minute. Does nothing
/// while the shared map is off.
pub fn spawn_visit_flusher(gw: Arc<Gateway>, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut flushes = 0u32;
        let mut dropped = 0u64;
        loop {
            let asked = tokio::select! {
                _ = tick.tick() => false,
                () = gw.shared_visits.soon.notified() => true,
            };
            if !gw.shared_visits.is_on() {
                continue;
            }
            let shared = &gw.shared_visits;
            let round = 1 + shared
                .begun
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Err(e) = shared.flush(&gw.visits).await {
                tracing::warn!(target: "ruum::gateway", error = %e, "the shared visit map write failed");
            }
            shared.ended.send_replace(round);
            let now = gw.visits.outgoing_dropped();
            if now > dropped {
                tracing::warn!(target: "ruum::gateway", count = now - dropped, "the shared visit map outbox was full");
                dropped = now;
            }
            if asked {
                // At most ten rounds a second, so the reads of reports get the connection too.
                tokio::time::sleep(SOONEST).await;
                continue;
            }
            flushes += 1;
            if flushes >= SWEEP_EVERY_FLUSHES {
                flushes = 0;
                if let Err(e) = gw.shared_visits.sweep().await {
                    tracing::warn!(target: "ruum::gateway", error = %e, "the shared visit map sweep failed");
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------- conformance

/// The conformance suite of [`VisitStore`]: every case runs on two stores that stand for two
/// gateway replicas (the same store twice for [`MemoryVisitStore`], two pools of one database
/// for [`PgVisitStore`]). A case panics on a failure.
#[doc(hidden)]
pub mod conformance {
    use super::*;

    fn key(n: u8) -> [u8; 32] {
        let mut k = [0u8; 32];
        k[0] = n;
        k[31] = 0xa5;
        k
    }

    fn entry(tenant: TenantId, visit: [u8; 32], kind: EntryKind, text: &str) -> StoredEntry {
        StoredEntry {
            tenant,
            visit,
            kind,
            payload: text.into(),
        }
    }

    fn texts(got: &[(EntryKind, String)], kind: EntryKind) -> Vec<String> {
        got.iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, t)| t.clone())
            .collect()
    }

    /// Runs every case. The full-store case runs first: it counts every entry of the store.
    pub async fn all(a: &dyn VisitStore, b: &dyn VisitStore) {
        a_full_store_never_ends_another_tenants_entries(a, b).await;
        entries_written_on_one_replica_are_read_on_another(a, b).await;
        a_visit_keeps_its_newest_entries(a, b).await;
        entries_expire_and_the_sweep_deletes_them(a, b).await;
    }

    /// Entries of replica A are read on replica B, in their order; another tenant's visit with
    /// the same key and another visit see none of them.
    pub async fn entries_written_on_one_replica_are_read_on_another(
        a: &dyn VisitStore,
        b: &dyn VisitStore,
    ) {
        let t = TenantId::new();
        let other = TenantId::new();
        let v = key(1);
        let put = vec![
            entry(t, v, EntryKind::Trace, "trace-one"),
            entry(t, v, EntryKind::Record, "record-one"),
            entry(t, v, EntryKind::Trace, "trace-two"),
        ];
        assert_eq!(
            a.put(&put, VISIT_TTL, VISIT_ENTRIES_MAX, VISIT_ENTRIES_PER_TENANT)
                .await
                .unwrap(),
            3
        );
        let got = b.get(t, v).await.unwrap();
        assert_eq!(
            got,
            vec![
                (EntryKind::Trace, "trace-one".to_string()),
                (EntryKind::Record, "record-one".to_string()),
                (EntryKind::Trace, "trace-two".to_string()),
            ]
        );
        assert!(b.get(other, v).await.unwrap().is_empty(), "another tenant");
        assert!(b.get(t, key(2)).await.unwrap().is_empty(), "another visit");
    }

    /// A visit keeps its newest 64 traces and 256 locators.
    pub async fn a_visit_keeps_its_newest_entries(a: &dyn VisitStore, b: &dyn VisitStore) {
        let t = TenantId::new();
        let v = key(3);
        let traces: Vec<StoredEntry> = (0..(TRACES_PER_VISIT + 6))
            .map(|i| entry(t, v, EntryKind::Trace, &format!("t{i}")))
            .collect();
        a.put(
            &traces,
            VISIT_TTL,
            VISIT_ENTRIES_MAX,
            VISIT_ENTRIES_PER_TENANT,
        )
        .await
        .unwrap();
        let records: Vec<StoredEntry> = (0..(RECORDS_PER_VISIT + 4))
            .map(|i| entry(t, v, EntryKind::Record, &format!("r{i}")))
            .collect();
        b.put(
            &records,
            VISIT_TTL,
            VISIT_ENTRIES_MAX,
            VISIT_ENTRIES_PER_TENANT,
        )
        .await
        .unwrap();
        let got = a.get(t, v).await.unwrap();
        let tr = texts(&got, EntryKind::Trace);
        assert_eq!(tr.len(), TRACES_PER_VISIT);
        assert_eq!(tr[0], "t6");
        assert_eq!(tr.last().unwrap(), &format!("t{}", TRACES_PER_VISIT + 5));
        let rr = texts(&got, EntryKind::Record);
        assert_eq!(rr.len(), RECORDS_PER_VISIT);
        assert_eq!(rr[0], "r4");
    }

    /// A tenant at its share lets go its own oldest entry; in a full store a tenant that holds
    /// none gets nothing stored, and no write ends another tenant's entry.
    pub async fn a_full_store_never_ends_another_tenants_entries(
        a: &dyn VisitStore,
        b: &dyn VisitStore,
    ) {
        let (max, share) = (10, 5);
        let (t1, t2, t3) = (TenantId::new(), TenantId::new(), TenantId::new());
        let many = |t: TenantId, v: u8, n: usize, p: &str| -> Vec<StoredEntry> {
            (0..n)
                .map(|i| entry(t, key(v), EntryKind::Trace, &format!("{p}{i}")))
                .collect()
        };
        // t1 writes 8: it keeps its newest 5 (its share).
        assert_eq!(
            a.put(&many(t1, 10, 8, "a"), VISIT_TTL, max, share)
                .await
                .unwrap(),
            8
        );
        let got = texts(&b.get(t1, key(10)).await.unwrap(), EntryKind::Trace);
        assert_eq!(got, vec!["a3", "a4", "a5", "a6", "a7"]);
        // t2 fills the store.
        assert_eq!(
            b.put(&many(t2, 11, 5, "b"), VISIT_TTL, max, share)
                .await
                .unwrap(),
            5
        );
        // t3 holds nothing in a full store: nothing stored, nobody else's entry ends.
        assert_eq!(
            a.put(&many(t3, 12, 3, "c"), VISIT_TTL, max, share)
                .await
                .unwrap(),
            0
        );
        assert!(b.get(t3, key(12)).await.unwrap().is_empty());
        assert_eq!(b.get(t1, key(10)).await.unwrap().len(), 5);
        assert_eq!(b.get(t2, key(11)).await.unwrap().len(), 5);
        // t2 writes more: only its own oldest go.
        assert_eq!(
            a.put(&many(t2, 13, 2, "d"), VISIT_TTL, max, share)
                .await
                .unwrap(),
            2
        );
        assert_eq!(b.get(t1, key(10)).await.unwrap().len(), 5);
        assert_eq!(
            texts(&b.get(t2, key(11)).await.unwrap(), EntryKind::Trace),
            vec!["b2", "b3", "b4"]
        );
        assert_eq!(b.get(t2, key(13)).await.unwrap().len(), 2);
    }

    /// An entry is gone after its life; the sweep deletes it.
    pub async fn entries_expire_and_the_sweep_deletes_them(a: &dyn VisitStore, b: &dyn VisitStore) {
        let t = TenantId::new();
        let v = key(20);
        a.put(
            &[entry(t, v, EntryKind::Trace, "short")],
            Duration::from_millis(400),
            VISIT_ENTRIES_MAX,
            VISIT_ENTRIES_PER_TENANT,
        )
        .await
        .unwrap();
        assert_eq!(b.get(t, v).await.unwrap().len(), 1);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(b.get(t, v).await.unwrap().is_empty(), "expired");
        assert!(b.sweep().await.unwrap() >= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_memory_store_conforms() {
        let s = MemoryVisitStore::new();
        conformance::all(&s, &s).await;
    }

    fn site() -> VisitSite {
        VisitSite {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        }
    }

    fn record(n: u8) -> RecordId {
        RecordId {
            id: uuid::Uuid::now_v7(),
            time: time::OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(i64::from(n)),
            trace_id: None,
            available_fields: vec![format!("f{n}")],
        }
    }

    /// The traces of replica A and the locators of replica B reach a third replica through the
    /// shared map, with their site and session; another tenant reads none of them.
    #[tokio::test]
    async fn entries_of_two_replicas_reach_a_third() {
        let tokens = UserTokenSigner::from_seed("https://ruum.localhost", [3u8; 32]).unwrap();
        let store: Arc<dyn VisitStore> = Arc::new(MemoryVisitStore::new());
        let shared = SharedVisits::new(store.clone(), &tokens);
        let (a, b) = (Visits::default(), Visits::default());
        a.share();
        b.share();
        let s = site();
        let visit = crate::session::random_value();
        a.record(&visit, Some("sess"), s, format!("{:032x}", 7), true);
        let r = record(1);
        b.record_raw(&visit, Some("sess"), s, vec![r.clone()], true);
        assert_eq!(shared.flush(&a).await.unwrap(), 1);
        assert_eq!(shared.flush(&b).await.unwrap(), 1);
        let (traces, records) = shared.fetch(&visit, s.tenant).await.unwrap();
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].trace_id, format!("{:032x}", 7));
        assert_eq!(
            traces[0].session,
            Some(crate::core_api::credential_key("sess"))
        );
        assert_eq!(traces[0].site, s);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].record, r);
        assert_eq!(records[0].site, s);
        let (t2, r2) = shared.fetch(&visit, TenantId::new()).await.unwrap();
        assert!(t2.is_empty() && r2.is_empty(), "another tenant");
        let (t3, r3) = shared
            .fetch(&crate::session::random_value(), s.tenant)
            .await
            .unwrap();
        assert!(t3.is_empty() && r3.is_empty(), "another visit");
        // Another user-token key hashes the visit to another row.
        let other = SharedVisits::new(
            store,
            &UserTokenSigner::from_seed("https://ruum.localhost", [4u8; 32]).unwrap(),
        );
        assert!(other.fetch(&visit, s.tenant).await.unwrap().0.is_empty());
    }

    /// A flush sends only the newest entries per visit that the store keeps.
    #[tokio::test]
    async fn a_flush_coalesces_a_busy_visit() {
        let tokens = UserTokenSigner::generate("https://ruum.localhost");
        let store = Arc::new(MemoryVisitStore::new());
        let shared = SharedVisits::new(store.clone(), &tokens);
        let v = Visits::default();
        v.share();
        let s = site();
        let visit = crate::session::random_value();
        for i in 0..(TRACES_PER_VISIT + 10) {
            v.record(&visit, None, s, format!("{i:032x}"), true);
        }
        assert_eq!(shared.flush(&v).await.unwrap(), TRACES_PER_VISIT as u64);
        let (traces, _) = shared.fetch(&visit, s.tenant).await.unwrap();
        assert_eq!(traces.len(), TRACES_PER_VISIT);
        assert_eq!(traces[0].trace_id, format!("{:032x}", 10));
        assert!(v.take_outgoing(10).is_empty(), "the outbox is empty");
    }

    #[test]
    fn payloads_decode_only_as_their_kind() {
        let s = site();
        let t = VisitEntry::Trace(VisitTrace {
            trace_id: format!("{:032x}", 9),
            session: Some([7u8; 32]),
            site: s,
        });
        let (tenant, kind, text) = encode(&t);
        assert_eq!((tenant, kind), (s.tenant, EntryKind::Trace));
        assert_eq!(decode(s.tenant, EntryKind::Trace, &text), Some(t));
        assert_eq!(decode(s.tenant, EntryKind::Record, &text), None);
        // A trace ID that is not one is left out.
        let bad = text.replace(&format!("{:032x}", 9), "not-a-trace");
        assert_eq!(decode(s.tenant, EntryKind::Trace, &bad), None);
        assert_eq!(decode(s.tenant, EntryKind::Trace, "{}"), None);
    }
}
