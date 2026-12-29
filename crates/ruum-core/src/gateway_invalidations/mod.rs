//! The feed that tells the app gateways of a change (card GW-FEED; backlog T-549, T-190, PR1-4,
//! T-209, G1A-1).
//!
//! A gateway keeps answers of the core and of its lookups for up to 3 seconds. Every write that
//! makes such an answer wrong adds a row ([`NewInvalidation`]) in its own transaction; the row
//! says which answers to drop. The gateways wait on the internal listener of the server
//! (`GET /internal/gateway/v1/invalidations`), which reads the rows through [`GatewayFeed`]. The
//! time limits of the gateway stay as they are: the feed only makes a change arrive sooner, and
//! whatever goes wrong with it costs no more than those limits.
//!
//! # Nothing is missed
//!
//! Rows cannot be numbered in the order of their commits, so a reader does not remember a number.
//! It remembers a [`Snapshot`]: which transactions had ended when it looked. New to it are the
//! rows of the transactions that were open then, and of all later ones. An answer always covers
//! everything up to its own snapshot: when that is too much, it names whole workspaces
//! ([`InvalidationKind::TenantChanged`]) and, in the extreme, asks the reader to drop everything
//! (`resync`). So there are no pages, and a reader always gets on.
//!
//! # Looking, not `NOTIFY`
//!
//! Postgres takes one lock for the whole cluster at the commit of a transaction that notifies, so
//! all these writes would commit one after the other. Instead, while at least one gateway waits,
//! one of the waiting requests of a server looks for all of them every [`LOOK_EVERY`] and hands
//! them what it read ([`GatewayFeed::wait_after`]). A request looks for itself only when it did not
//! follow the last look, for example the first time. Nothing runs while no gateway waits, and no connection is kept.

pub mod memory;
pub mod postgres;

#[cfg(test)]
mod conformance;

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::journal::EventType;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;
use uuid::Uuid;

/// The most single items of one answer. More changes name whole workspaces.
pub const MAX_ITEMS: usize = 512;
/// The most rows that one look reads to name the workspaces. More: the reader drops everything.
pub const MAX_SCAN: usize = 50_000;
/// How often a server looks for new rows while a gateway waits.
pub const LOOK_EVERY: Duration = Duration::from_millis(250);
/// The longest wait of one request. Short, so that a server that stops does not wait for it.
pub const MAX_WAIT_SECS: u64 = 10;
/// How long a row stays at least after its commit. Readers come back every [`MAX_WAIT_SECS`]; one
/// that stays away longer drops everything.
pub const SWEEP_AGE: Duration = Duration::from_secs(5 * 60);
/// The most rows of one delete.
pub const SWEEP_BATCH: u32 = 500;
/// How often the server sweeps.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// The most deletes of one sweep; the rest waits for the next one.
const SWEEP_TURNS: usize = 200;
/// The most open transactions in a snapshot. A database has at most as many as connections.
const MAX_OPEN: usize = 1024;
/// The longest cursor: [`MAX_OPEN`] numbers of 20 digits, and the origin.
pub const MAX_CURSOR_LEN: usize = 24_576;
/// `gw1.` had no origin. A server of another release answers a cursor of this one with "drop
/// everything", so a gateway goes on over a rollout.
const CURSOR_VERSION: &str = "gw2.";
/// The longest name of an origin ([`Place::origin`]).
const MAX_ORIGIN_LEN: usize = 64;

/// What a gateway must drop. Stored as a number, sent as [`InvalidationKind::as_str`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(i16)]
pub enum InvalidationKind {
    /// A partner API key was revoked (`target_id`).
    PartnerKeyRevoked = 1,
    /// A publish, a rollback, a preview or the settings of an app (`app_id`).
    AppChanged = 2,
    /// An app role was given or taken (`app_id`).
    AppRolesChanged = 3,
    /// A custom domain (`host`) was added, activated, taken away or removed.
    DomainChanged = 4,
    /// Rights in the workspace: shares, members, agents.
    TenantAccessChanged = 5,
    /// Any app of the workspace: the approval of public apps, the trash, a move, a publication.
    TenantAppsChanged = 6,
    /// One sign-in to an app ended (`app_id`, `target_id` = its session).
    AppSessionEnded = 7,
    /// The page that says where an app moved to.
    MovedChanged = 8,
    /// Everything of the workspace. Never stored: an answer with too many items says it.
    TenantChanged = 9,
}

impl InvalidationKind {
    const ALL: [Self; 9] = [
        Self::PartnerKeyRevoked,
        Self::AppChanged,
        Self::AppRolesChanged,
        Self::DomainChanged,
        Self::TenantAccessChanged,
        Self::TenantAppsChanged,
        Self::AppSessionEnded,
        Self::MovedChanged,
        Self::TenantChanged,
    ];

    pub const fn as_i16(self) -> i16 {
        self as i16
    }

    pub fn from_i16(v: i16) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_i16() == v)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PartnerKeyRevoked => "partner_key_revoked",
            Self::AppChanged => "app_changed",
            Self::AppRolesChanged => "app_roles_changed",
            Self::DomainChanged => "domain_changed",
            Self::TenantAccessChanged => "tenant_access_changed",
            Self::TenantAppsChanged => "tenant_apps_changed",
            Self::AppSessionEnded => "app_session_ended",
            Self::MovedChanged => "moved_changed",
            Self::TenantChanged => "tenant_changed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Whether the row matters only when the workspace has an app: most workspaces share files and
    /// have none, and their writes should not cost a row.
    pub(crate) const fn needs_an_app(self) -> bool {
        matches!(self, Self::TenantAccessChanged | Self::TenantAppsChanged)
    }
}

/// A host name as the gateways keep it: lower case, no dot at the end.
fn normal_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty() && host.chars().count() <= 255).then_some(host)
}

/// A row to write in the transaction of the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewInvalidation {
    pub kind: InvalidationKind,
    pub tenant_id: TenantId,
    pub app_id: Option<NodeId>,
    pub target_id: Option<Uuid>,
    pub host: Option<String>,
}

impl NewInvalidation {
    fn of(kind: InvalidationKind, tenant_id: TenantId) -> Self {
        Self {
            kind,
            tenant_id,
            app_id: None,
            target_id: None,
            host: None,
        }
    }

    pub fn partner_key_revoked(tenant: TenantId, app: Option<NodeId>, key: Uuid) -> Self {
        Self {
            app_id: app,
            target_id: Some(key),
            ..Self::of(InvalidationKind::PartnerKeyRevoked, tenant)
        }
    }

    pub fn app_changed(tenant: TenantId, app: NodeId) -> Self {
        Self {
            app_id: Some(app),
            ..Self::of(InvalidationKind::AppChanged, tenant)
        }
    }

    pub fn app_roles_changed(tenant: TenantId, app: NodeId) -> Self {
        Self {
            app_id: Some(app),
            ..Self::of(InvalidationKind::AppRolesChanged, tenant)
        }
    }

    pub fn domain_changed(tenant: TenantId, app: Option<NodeId>, host: Option<&str>) -> Self {
        Self {
            app_id: app,
            host: host.and_then(normal_host),
            ..Self::of(InvalidationKind::DomainChanged, tenant)
        }
    }

    pub fn tenant_access_changed(tenant: TenantId) -> Self {
        Self::of(InvalidationKind::TenantAccessChanged, tenant)
    }

    pub fn tenant_apps_changed(tenant: TenantId) -> Self {
        Self::of(InvalidationKind::TenantAppsChanged, tenant)
    }

    pub fn app_session_ended(tenant: TenantId, app: NodeId, session: Uuid) -> Self {
        Self {
            app_id: Some(app),
            target_id: Some(session),
            ..Self::of(InvalidationKind::AppSessionEnded, tenant)
        }
    }

    pub fn moved_changed(tenant: TenantId) -> Self {
        Self::of(InvalidationKind::MovedChanged, tenant)
    }

    /// The item that a gateway gets for this row.
    pub fn item(&self, tenant_slug: Option<String>) -> InvalidationItem {
        InvalidationItem {
            kind: self.kind.as_str().to_owned(),
            tenant_id: self.tenant_id,
            app_id: self.app_id,
            target_id: self.target_id,
            host: self.host.clone(),
            tenant_slug,
        }
    }
}

/// The row for a journal entry, if a gateway keeps something about it. The journal writes it with
/// the entry, in Postgres and in memory; the gateway's `on_journal_event` uses it too (T-209).
pub fn from_journal_entry(
    tenant: TenantId,
    node_id: Option<NodeId>,
    event: EventType,
    data: &serde_json::Value,
) -> Option<NewInvalidation> {
    let text = |name: &str| data.get(name).and_then(|v| v.as_str());
    let of_app = |f: fn(TenantId, NodeId) -> NewInvalidation| match node_id {
        Some(app) => f(tenant, app),
        None => NewInvalidation::tenant_apps_changed(tenant),
    };
    Some(match event {
        EventType::AppApiKeyRevoked => match text("credential_id").and_then(|s| s.parse().ok()) {
            Some(key) => NewInvalidation::partner_key_revoked(tenant, node_id, key),
            None => of_app(NewInvalidation::app_changed),
        },
        EventType::AppDeployed | EventType::AppRolledBack | EventType::AppSettingsChanged => {
            of_app(NewInvalidation::app_changed)
        }
        EventType::AppRoleGranted | EventType::AppRoleRevoked => {
            of_app(NewInvalidation::app_roles_changed)
        }
        EventType::AppDomainAdded | EventType::AppDomainRemoved => {
            NewInvalidation::domain_changed(tenant, node_id, text("host"))
        }
        EventType::GrantAdded | EventType::GrantUpdated | EventType::GrantRemoved => {
            NewInvalidation::tenant_access_changed(tenant)
        }
        // The node can be a folder above an app.
        EventType::NodeTrashed
        | EventType::NodeRestored
        | EventType::NodePurged
        | EventType::NodeMoved
        | EventType::ProjectPublicationChanged => NewInvalidation::tenant_apps_changed(tenant),
        _ => return None,
    })
}

/// One item of an answer: IDs, a kind and host names, nothing else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidationItem {
    pub kind: String,
    pub tenant_id: TenantId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The workspace's part of its app host names. The gateway needs it for the "no such app"
    /// answers it keeps, which name no workspace ID. `None`: the workspace has none, or the store
    /// does not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_slug: Option<String>,
}

/// The answer of `GET /internal/gateway/v1/invalidations`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPage {
    /// What to send as `after` the next time.
    pub cursor: String,
    /// The server cannot say what the gateway missed: drop everything.
    #[serde(default)]
    pub resync: bool,
    #[serde(default)]
    pub items: Vec<InvalidationItem>,
}

/// Which transactions had ended at a moment (`pg_snapshot`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    xmin: u64,
    /// The first number that was not given out yet.
    xmax: u64,
    /// The transactions that were open, ascending.
    open: Vec<u64>,
}

impl Snapshot {
    pub(crate) fn new(xmax: u64, open: Vec<u64>) -> Self {
        Self {
            xmin: open.first().copied().unwrap_or(xmax),
            xmax,
            open,
        }
    }

    /// Reads the text form of Postgres: `xmin:xmax:open,open`.
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split(':');
        let (xmin, xmax, open) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let number = |s: &str| -> Option<u64> {
            // No sign, no spaces: what `parse` takes and Postgres does not.
            s.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
            // Postgres refuses a number whose lower 32 bits are zero: it gives out none.
            s.parse().ok().filter(|n: &u64| n & 0xffff_ffff != 0)
        };
        let (xmin, xmax) = (number(xmin)?, number(xmax)?);
        let open = match open {
            "" => Vec::new(),
            list => list.split(',').map(number).collect::<Option<Vec<_>>>()?,
        };
        let ordered = open.is_sorted_by(|a, b| a < b);
        let inside = open.iter().all(|x| (xmin..xmax).contains(x));
        (xmin <= xmax && open.len() <= MAX_OPEN && ordered && inside).then_some(Self {
            xmin,
            xmax,
            open,
        })
    }

    pub fn format(&self) -> String {
        let open: Vec<String> = self.open.iter().map(u64::to_string).collect();
        format!("{}:{}:{}", self.xmin, self.xmax, open.join(","))
    }

    /// Whether the transaction had ended.
    pub fn sees(&self, txid: u64) -> bool {
        txid < self.xmax && self.open.binary_search(&txid).is_err()
    }

    /// Whether every transaction that `other` sees is seen here too.
    fn covers(&self, other: &Self) -> bool {
        self.xmax >= other.xmax && !self.open.iter().any(|&x| other.sees(x))
    }
}

/// How far a reader has read, and in which database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Which run of which database gave out the numbers of `seen`. A restored database gives out
    /// numbers again that a reader has seen, so the numbers of two origins say nothing about each
    /// other. Letters, digits and `-`.
    pub origin: String,
    pub seen: Snapshot,
}

impl Place {
    /// Whether everything that `other` has seen is seen here too.
    fn covers(&self, other: &Self) -> bool {
        self.origin == other.origin && self.seen.covers(&other.seen)
    }

    fn cursor(&self) -> String {
        format!("{CURSOR_VERSION}{}.{}", self.origin, self.seen.format())
    }

    /// Reads what follows the version in a cursor.
    fn parse(raw: &str) -> Option<Self> {
        let (origin, seen) = raw.split_once('.')?;
        let good = (1..=MAX_ORIGIN_LEN).contains(&origin.len())
            && origin
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        Some(Self {
            origin: good.then(|| origin.to_owned())?,
            seen: Snapshot::parse(seen)?,
        })
    }
}

/// A cursor from a gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Cursor {
    After(Place),
    /// Of another release of the server.
    Unknown,
    Invalid,
}

impl Cursor {
    fn read(raw: &str) -> Self {
        if raw.len() > MAX_CURSOR_LEN {
            return Self::Invalid;
        }
        match raw.strip_prefix(CURSOR_VERSION) {
            Some(rest) => Place::parse(rest).map_or(Self::Invalid, Self::After),
            None => match raw.strip_prefix("gw").and_then(|r| r.split_once('.')) {
                Some((n, _)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                    Self::Unknown
                }
                _ => Self::Invalid,
            },
        }
    }
}

/// A workspace (no host), or a host name of it. A gateway keeps "no such domain" by the host only,
/// so the workspace does not reach it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Name {
    pub tenant_id: TenantId,
    pub tenant_slug: Option<String>,
    pub host: Option<String>,
}

/// What a store found after a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Items(Vec<InvalidationItem>),
    /// Too many items: each workspace once, and each host name once.
    Names(Vec<Name>),
    TooMany,
}

/// One look of a store.
#[derive(Clone, Debug)]
pub struct Look {
    /// The moment of the look. `found` has everything between the asked snapshot and this one,
    /// when the asked one is of the same origin.
    pub now: Place,
    /// The rows that this snapshot sees may be gone.
    pub swept: Option<Snapshot>,
    pub found: Found,
}

/// The rows, in Postgres ([`postgres::PgGatewayInvalidations`]) and in memory
/// ([`memory::MemoryGatewayInvalidations`]).
#[async_trait]
pub trait GatewayInvalidationStore: Send + Sync {
    /// What is new since `after`; `None` finds nothing and only says what is now.
    async fn look(&self, after: Option<&Snapshot>) -> Result<Look>;

    /// Deletes at most `batch` rows that were committed at least `age` ago. Returns how many.
    async fn sweep(&self, age: Duration, batch: u32) -> Result<u32>;
}

/// What one look for all found: everything between `from` and `look.now`.
struct Shared {
    from: Place,
    look: Look,
    at: Instant,
}

/// What a look for all says to a reader at a snapshot.
enum Told {
    /// The reader has seen all of it.
    Nothing,
    /// What is new to it, perhaps with something that it has seen.
    News,
    /// Not enough: the reader looks for itself.
    Unknown,
}

impl Shared {
    fn tell(&self, after: &Place) -> Told {
        if *after == self.look.now {
            Told::Nothing
        } else if after.covers(&self.from) && self.look.now.covers(after) {
            Told::News
        } else {
            Told::Unknown
        }
    }
}

/// The feed of one server.
pub struct GatewayFeed {
    store: Arc<dyn GatewayInvalidationStore>,
    /// The last look for all.
    shared: watch::Sender<Option<Arc<Shared>>>,
    /// Held by the waiting request that looks for all of them; what it saw last, and when.
    looker: Mutex<Option<(Place, Instant)>>,
    resyncs: AtomicU64,
    looks: AtomicU64,
}

impl GatewayFeed {
    pub fn new(store: Arc<dyn GatewayInvalidationStore>) -> Self {
        Self {
            store,
            shared: watch::Sender::new(None),
            looker: Mutex::new(None),
            resyncs: AtomicU64::new(0),
            looks: AtomicU64::new(0),
        }
    }

    async fn look(&self, after: Option<&Place>) -> Result<Look> {
        self.looks.fetch_add(1, Ordering::Relaxed);
        self.store.look(after.map(|p| &p.seen)).await
    }

    /// A cursor that begins now.
    pub async fn latest(&self) -> Result<FeedPage> {
        let look = self.look(None).await?;
        Ok(FeedPage {
            cursor: look.now.cursor(),
            resync: false,
            items: Vec::new(),
        })
    }

    /// What is new since `cursor`. Waits up to `wait` when nothing is.
    pub async fn wait_after(&self, cursor: &str, wait: Duration) -> Result<FeedPage> {
        let mut after = match Cursor::read(cursor) {
            Cursor::After(place) => place,
            Cursor::Unknown => {
                let latest = self.latest().await?;
                return Ok(self.resync(latest.cursor));
            }
            Cursor::Invalid => {
                return Err(Error::Api(ApiError::new(
                    ErrorCode::BadRequest,
                    "the cursor is not valid",
                )));
            }
        };
        let until = Instant::now() + wait;
        let mut shared = self.shared.subscribe();
        let look_for_all = self.look_for_all();
        tokio::pin!(look_for_all);
        loop {
            let last = shared.borrow_and_update().clone();
            // Who does not wait asks for what is there now.
            let last = last.filter(|s| !wait.is_zero() && s.at.elapsed() < LOOK_EVERY * 2);
            let own;
            let look = match last.as_ref().map(|s| (s.tell(&after), s)) {
                Some((Told::Nothing, _)) => None,
                Some((Told::News, s)) => Some(&s.look),
                Some((Told::Unknown, _)) | None => {
                    own = self.look(Some(&after)).await?;
                    Some(&own)
                }
            };
            if let Some(look) = look {
                let page = self.page(&after, look);
                if page.resync || !page.items.is_empty() {
                    return Ok(page);
                }
                after = look.now.clone();
            }
            tokio::select! {
                () = tokio::time::sleep_until(until) => return Ok(FeedPage {
                    cursor: after.cursor(),
                    resync: false,
                    items: Vec::new(),
                }),
                _ = shared.changed() => {}
                never = &mut look_for_all => match never {},
            }
        }
    }

    /// Looks for new rows for all waiting requests, while this one waits. One request at a time
    /// gets past the lock; when it goes, the next one goes on where it stopped.
    async fn look_for_all(&self) -> Infallible {
        let mut seen = self.looker.lock().await;
        let mut warned: Option<Instant> = None;
        loop {
            // After a time without readers it begins now: what changed before is not news to all.
            let from = seen
                .as_ref()
                .filter(|(_, at)| at.elapsed() < LOOK_EVERY * 4)
                .cloned();
            if let Some((_, at)) = &from {
                tokio::time::sleep_until(*at + LOOK_EVERY).await;
            }
            let from = from.map(|(place, _)| place);
            match self.look(from.as_ref()).await {
                Ok(look) => {
                    let at = Instant::now();
                    *seen = Some((look.now.clone(), at));
                    if let Some(from) = from {
                        self.shared
                            .send_replace(Some(Arc::new(Shared { from, look, at })));
                    }
                }
                Err(e) => {
                    if warned.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                        warned = Some(Instant::now());
                        tracing::warn!(target: "ruum::gateway_feed", error = %e, "a look for changes failed");
                    }
                    tokio::time::sleep(LOOK_EVERY).await;
                }
            }
        }
    }

    fn page(&self, after: &Place, look: &Look) -> FeedPage {
        let cursor = look.now.cursor();
        if is_lost(after, look) {
            return self.resync(cursor);
        }
        let items = match &look.found {
            Found::TooMany => return self.resync(cursor),
            Found::Items(items) => items.clone(),
            Found::Names(names) => names
                .iter()
                .map(|n| {
                    match &n.host {
                        None => NewInvalidation::of(InvalidationKind::TenantChanged, n.tenant_id),
                        host => NewInvalidation::domain_changed(n.tenant_id, None, host.as_deref()),
                    }
                    .item(n.tenant_slug.clone())
                })
                .collect(),
        };
        FeedPage {
            cursor,
            resync: false,
            items,
        }
    }

    fn resync(&self, cursor: String) -> FeedPage {
        self.resyncs.fetch_add(1, Ordering::Relaxed);
        FeedPage {
            cursor,
            resync: true,
            items: Vec::new(),
        }
    }

    /// How often this server told a gateway to drop everything.
    pub fn resyncs(&self) -> u64 {
        self.resyncs.load(Ordering::Relaxed)
    }

    /// How often this server asked its store what is new.
    pub fn looks(&self) -> u64 {
        self.looks.load(Ordering::Relaxed)
    }

    /// Deletes old rows, for ever.
    pub async fn run_sweeper(self: Arc<Self>, every: Duration) {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            for _ in 0..SWEEP_TURNS {
                match self.store.sweep(SWEEP_AGE, SWEEP_BATCH).await {
                    Ok(n) if n >= SWEEP_BATCH => {}
                    Ok(_) => break,
                    Err(e) => {
                        tracing::warn!(target: "ruum::gateway_feed", error = %e, "the sweep of old rows failed");
                        break;
                    }
                }
            }
        }
    }
}

/// Whether a reader at `place` can have missed something: rows that it did not see are swept, or
/// its numbers are not of this run of this database (which was restored, or is another one).
fn is_lost(place: &Place, look: &Look) -> bool {
    let after = &place.seen;
    place.origin != look.now.origin
        || after.xmax > look.now.seen.xmax
        || look.swept.as_ref().is_some_and(|s| !after.covers(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_reads_and_writes_the_form_of_postgres() {
        let s = Snapshot::parse("100:105:100,102").unwrap();
        assert_eq!(s.format(), "100:105:100,102");
        for (txid, seen) in [
            (99, true),
            (100, false),
            (101, true),
            (102, false),
            (104, true),
            (105, false),
        ] {
            assert_eq!(s.sees(txid), seen, "{txid}");
        }
        for bad in [
            "",
            "10:12",
            "10:9:",
            "0:9:",
            "10:12:9",
            "10:12:12",
            "10:12:11,10",
            "10:12:10,10",
            "10:12:10,",
            "10:12:10:",
            "+10:12:",
            "a:b:",
        ] {
            assert_eq!(Snapshot::parse(bad), None, "{bad:?}");
        }
        let many: Vec<u64> = (1..=MAX_OPEN as u64 + 1).collect();
        let too_many = Snapshot::new(MAX_OPEN as u64 + 2, many);
        assert_eq!(Snapshot::parse(&too_many.format()), None);
        // The longest cursor is one that the server takes back.
        let top = u64::MAX - MAX_OPEN as u64;
        let longest = Place {
            origin: "9".repeat(MAX_ORIGIN_LEN),
            seen: Snapshot::new(u64::MAX, (top..u64::MAX).collect()),
        };
        assert_eq!(Cursor::read(&longest.cursor()), Cursor::After(longest));
    }

    #[test]
    fn a_cursor_of_another_release_is_not_an_error() {
        let s = Place::parse("17-5.100:104:100,103").unwrap();
        assert_eq!(s.cursor(), "gw2.17-5.100:104:100,103");
        assert_eq!(Cursor::read(&s.cursor()), Cursor::After(s));
        assert_eq!(Cursor::read("gw1.100:104:100,103"), Cursor::Unknown);
        let long_origin = format!("gw2.{}.1:2:", "a".repeat(MAX_ORIGIN_LEN + 1));
        for bad in [
            "",
            "gw",
            "gw.",
            "gwx.1",
            "gw2.",
            "gw2.1:2",
            "gw2.1:2:",
            "gw2..1:2:",
            "gw2.a_b.1:2:",
            "gw2.a.1:2",
            &long_origin,
            "latest",
            "%%%",
        ] {
            assert_eq!(Cursor::read(bad), Cursor::Invalid, "{bad:?}");
        }
        let long = format!("gw2.a.1:2:{}", "1".repeat(MAX_CURSOR_LEN));
        assert_eq!(Cursor::read(&long), Cursor::Invalid);
    }

    #[test]
    fn a_reader_is_lost_only_when_something_it_did_not_see_is_swept() {
        let snap = |s: &str| Snapshot::parse(s).unwrap();
        let at = |origin: &str, s: &str| Place {
            origin: origin.into(),
            seen: snap(s),
        };
        let lost_in = |origin: &str, after: &str, now: &str, swept: Option<&str>| {
            is_lost(
                &at(origin, after),
                &Look {
                    now: at("a", now),
                    swept: swept.map(snap),
                    found: Found::Items(vec![]),
                },
            )
        };
        let lost = |after: &str, now: &str, swept: Option<&str>| lost_in("a", after, now, swept);
        assert!(!lost("10:10:", "20:20:", None));
        assert!(!lost("10:10:", "20:20:", Some("10:10:")));
        assert!(lost("10:10:", "20:20:", Some("11:11:")));
        // 7 was open for the reader and is swept.
        assert!(lost("7:10:7", "20:20:", Some("10:10:")));
        // 7 is open for hours: nothing of it is swept, and nobody starts again.
        assert!(!lost("7:15:7", "7:20:7", Some("7:15:7")));
        assert!(!lost("7:19:7", "7:20:7", Some("7:15:7")));
        // From the future.
        assert!(lost("21:21:", "20:20:", None));
        // Of the database before it was restored; the new one has gone past the number since.
        assert!(lost_in("b", "10:10:", "20:20:", None));
        assert!(!at("a", "20:20:").covers(&at("b", "10:10:")));
    }

    #[test]
    fn every_kind_has_its_own_number_and_name() {
        for k in InvalidationKind::ALL {
            assert_eq!(InvalidationKind::from_i16(k.as_i16()), Some(k));
            assert_eq!(InvalidationKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(InvalidationKind::parse("new_kind"), None);
        assert_eq!(InvalidationKind::from_i16(32), None);
    }
}
