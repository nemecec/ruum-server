//! App gateway cache invalidation feed (card GW-FEED; backlog T-549, T-190, PR1-4, T-209,
//! G1A-1; `panel/design-t190.md` Option A).
//!
//! Writes that change what `ruum-gateway` caches append a minimal technical row (IDs, kind,
//! optional host name; never emails, secrets, tokens or event payloads) to
//! `gateway_invalidations` in the **same transaction** as the change, and fire `NOTIFY
//! ruum_gateway_inv` (empty payload, delivered on commit).
//!
//! # Commit-order safety
//!
//! Identity sequence numbers (`seq`) are not committed in order: transaction T1 can allocate
//! `seq = 1`, T2 can allocate `seq = 2` and commit first, and a reader advancing a plain `seq`
//! cursor to `2` would permanently skip T1 when T1 commits later.
//!
//! Every row stores `txid = pg_current_xact_id()` (`xid8`), and each read executes in a single
//! `REPEATABLE READ READ ONLY` snapshot `S`. The opaque cursor encodes `S` (`xmin:xmax:xip...`),
//! its timestamp, and an optional mid-transaction pagination position `(partial_xid, partial_seq)`.
//! The next poll reads rows with `txid >= xmin(prev)` and `NOT pg_visible_in_snapshot(txid, prev)`,
//! ordered by `(txid, seq)`:
//! - Already-committed rows with `txid >= xmin` are delivered immediately (no head-of-line delay
//!   from an unrelated long transaction).
//! - Rows from in-flight transactions in `xip(prev)` are delivered as soon as they commit, even
//!   when their `seq` is smaller than rows already delivered.
//! - Rows older than [`SWEEP_AGE`] are swept in small batches once settled (`txid < xmin`),
//!   advancing `swept_through_xid`; any cursor whose `xmin <= swept_through_xid` or whose age
//!   exceeds [`RETENTION`] receives `resync: true` with the latest cursor.

pub mod memory;
pub mod postgres;

#[cfg(test)]
mod conformance;

use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use crate::journal::EventType;
use async_trait::async_trait;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// Postgres `LISTEN`/`NOTIFY` channel carrying empty wakeup notifications on commit.
pub const NOTIFY_CHANNEL: &str = "ruum_gateway_inv";
/// Default and maximum number of invalidation items returned in one poll response.
pub const DEFAULT_LIMIT: u32 = 512;
pub const MAX_LIMIT: u32 = 512;
/// Maximum long-poll wait in seconds (strictly below `RUUM_SHUTDOWN_GRACE_SECONDS` = 35 s).
pub const MAX_WAIT_SECS: u64 = 25;
/// Maximum accepted cursor query-parameter length in bytes.
pub const MAX_CURSOR_LEN: usize = 24_576;
/// Maximum in-progress transaction IDs accepted in a decoded snapshot cursor.
pub const MAX_XIP: usize = 1024;
/// Cursors older than this receive `resync: true`.
pub const RETENTION: Duration = Duration::from_secs(5 * 60);
/// Rows older than this are eligible for sweeping (1-minute margin beyond [`RETENTION`]).
pub const SWEEP_AGE: Duration = Duration::from_secs(6 * 60);
/// Maximum rows deleted per sweep batch.
pub const SWEEP_BATCH: u32 = 500;
/// How often the server sweeps old invalidation rows.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// Maximum forward clock skew tolerated on a cursor timestamp before forcing resync.
pub const FUTURE_SKEW: Duration = Duration::from_secs(60);

const CURSOR_VERSION: &str = "gw1";

/// What kind of gateway cache entry was invalidated.
///
/// Stored as `smallint` in Postgres and serialized as a snake_case string on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i16)]
pub enum InvalidationKind {
    /// A partner API key was revoked (`target_id` = `key_id`).
    PartnerKeyRevoked = 1,
    /// An app's live/preview deployment, rollback, settings or lifecycle changed (`app_id`).
    AppChanged = 2,
    /// An app role grant was added or removed (`app_id`).
    AppRolesChanged = 3,
    /// A custom domain was added, activated, revoked or removed (`app_id`, `host`).
    DomainChanged = 4,
    /// Tenant-level access changed: grants, member removal/role change, agent disable/scope.
    TenantAccessChanged = 5,
    /// Tenant-wide app state changed: public approval, folder trash/restore/move/purge,
    /// or project publication change.
    TenantAppsChanged = 6,
    /// A platform or app session ended (`app_id` if known, else tenant-wide).
    AppSessionEnded = 7,
    /// Former app address ("moved" page) mapping changed (`host` = tenant slug if known).
    MovedChanged = 8,
}

impl InvalidationKind {
    pub const fn as_i16(self) -> i16 {
        self as i16
    }

    pub const fn from_i16(v: i16) -> Option<Self> {
        match v {
            1 => Some(Self::PartnerKeyRevoked),
            2 => Some(Self::AppChanged),
            3 => Some(Self::AppRolesChanged),
            4 => Some(Self::DomainChanged),
            5 => Some(Self::TenantAccessChanged),
            6 => Some(Self::TenantAppsChanged),
            7 => Some(Self::AppSessionEnded),
            8 => Some(Self::MovedChanged),
            _ => None,
        }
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
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "partner_key_revoked" => Some(Self::PartnerKeyRevoked),
            "app_changed" => Some(Self::AppChanged),
            "app_roles_changed" => Some(Self::AppRolesChanged),
            "domain_changed" => Some(Self::DomainChanged),
            "tenant_access_changed" => Some(Self::TenantAccessChanged),
            "tenant_apps_changed" => Some(Self::TenantAppsChanged),
            "app_session_ended" => Some(Self::AppSessionEnded),
            "moved_changed" => Some(Self::MovedChanged),
            _ => None,
        }
    }
}

/// Normalizes an optional host or slug for storage: trimmed, no trailing dot, ASCII lowercase,
/// non-empty and at most 255 bytes.
pub fn normalize_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 255 {
        return None;
    }
    Some(host)
}

/// One invalidation row to write in the same transaction as the underlying state change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewInvalidation {
    pub kind: InvalidationKind,
    pub tenant_id: TenantId,
    pub app_id: Option<NodeId>,
    pub target_id: Option<Uuid>,
    pub host: Option<String>,
}

impl NewInvalidation {
    pub fn partner_key_revoked(tenant_id: TenantId, app_id: Option<NodeId>, key_id: Uuid) -> Self {
        Self {
            kind: InvalidationKind::PartnerKeyRevoked,
            tenant_id,
            app_id,
            target_id: Some(key_id),
            host: None,
        }
    }

    pub fn app_changed(tenant_id: TenantId, app_id: NodeId) -> Self {
        Self {
            kind: InvalidationKind::AppChanged,
            tenant_id,
            app_id: Some(app_id),
            target_id: None,
            host: None,
        }
    }

    pub fn app_roles_changed(tenant_id: TenantId, app_id: NodeId) -> Self {
        Self {
            kind: InvalidationKind::AppRolesChanged,
            tenant_id,
            app_id: Some(app_id),
            target_id: None,
            host: None,
        }
    }

    pub fn domain_changed(
        tenant_id: TenantId,
        app_id: Option<NodeId>,
        host: Option<&str>,
    ) -> Self {
        Self {
            kind: InvalidationKind::DomainChanged,
            tenant_id,
            app_id,
            target_id: None,
            host: host.and_then(normalize_host),
        }
    }

    pub fn tenant_access_changed(tenant_id: TenantId) -> Self {
        Self {
            kind: InvalidationKind::TenantAccessChanged,
            tenant_id,
            app_id: None,
            target_id: None,
            host: None,
        }
    }

    pub fn tenant_apps_changed(tenant_id: TenantId) -> Self {
        Self {
            kind: InvalidationKind::TenantAppsChanged,
            tenant_id,
            app_id: None,
            target_id: None,
            host: None,
        }
    }

    pub fn app_session_ended(tenant_id: TenantId, app_id: Option<NodeId>) -> Self {
        Self {
            kind: InvalidationKind::AppSessionEnded,
            tenant_id,
            app_id,
            target_id: None,
            host: None,
        }
    }

    pub fn moved_changed(tenant_id: TenantId, tenant_slug: Option<&str>) -> Self {
        Self {
            kind: InvalidationKind::MovedChanged,
            tenant_id,
            app_id: None,
            target_id: None,
            host: tenant_slug.and_then(normalize_host),
        }
    }
}

/// Maps a journal entry to the gateway invalidation row (if any) written in the same transaction.
///
/// Both Postgres (`journal::postgres::append`) and in-memory (`MemoryJournal::append`) call this
/// single mapping, and `ruum-gateway`'s `on_journal_event` test hook uses it as well (closing
/// T-209).
pub fn from_journal_entry(
    tenant: TenantId,
    node_id: Option<NodeId>,
    event: EventType,
    data: &serde_json::Value,
) -> Option<NewInvalidation> {
    match event {
        EventType::AppApiKeyRevoked => {
            let key_id = data
                .get("credential_id")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Uuid>().ok());
            Some(match key_id {
                Some(id) => NewInvalidation::partner_key_revoked(tenant, node_id, id),
                None => match node_id {
                    Some(app) => NewInvalidation::app_changed(tenant, app),
                    None => NewInvalidation::tenant_apps_changed(tenant),
                },
            })
        }
        EventType::AppDeployed | EventType::AppRolledBack | EventType::AppSettingsChanged => {
            Some(match node_id {
                Some(app) => NewInvalidation::app_changed(tenant, app),
                None => NewInvalidation::tenant_apps_changed(tenant),
            })
        }
        EventType::AppRoleGranted | EventType::AppRoleRevoked => Some(match node_id {
            Some(app) => NewInvalidation::app_roles_changed(tenant, app),
            None => NewInvalidation::tenant_access_changed(tenant),
        }),
        EventType::AppDomainAdded | EventType::AppDomainRemoved => {
            let host = data.get("host").and_then(|v| v.as_str());
            Some(NewInvalidation::domain_changed(tenant, node_id, host))
        }
        EventType::GrantAdded | EventType::GrantUpdated | EventType::GrantRemoved => {
            Some(NewInvalidation::tenant_access_changed(tenant))
        }
        // A node trash, restore, purge or move can target either an app node or an ancestor folder
        // containing apps; tenant-wide app invalidation covers both without extra DB lookups.
        EventType::NodeTrashed
        | EventType::NodeRestored
        | EventType::NodePurged
        | EventType::NodeMoved
        | EventType::ProjectPublicationChanged => {
            Some(NewInvalidation::tenant_apps_changed(tenant))
        }
        _ => None,
    }
}

/// Wire representation of one invalidation item (`GET /internal/gateway/v1/invalidations`).
///
/// Holds only IDs, kinds and host names — never emails, secrets, tokens or event payloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidationItem {
    pub seq: i64,
    pub kind: String,
    pub tenant_id: TenantId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// Wire answer of `GET /internal/gateway/v1/invalidations`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPage {
    /// Opaque cursor to pass as `?after=` on the next poll (also the latest cursor on resync).
    pub cursor: String,
    /// True when the caller's cursor is too old, swept, or unrecognized: clear all caches once
    /// and continue from `cursor`.
    #[serde(default)]
    pub resync: bool,
    /// True when more items are immediately available without waiting.
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub items: Vec<InvalidationItem>,
}

/// An MVCC transaction-visibility snapshot (`xmin:xmax:xip1,xip2,...`), identical in semantics to
/// PostgreSQL's `pg_snapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub xmin: u64,
    pub xmax: u64,
    /// Strictly ascending in-progress transaction IDs in `[xmin, xmax)`.
    pub xip: Vec<u64>,
}

impl Snapshot {
    /// Parses PostgreSQL's `pg_snapshot` text form `xmin:xmax:xip1,xip2,...`.
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(3, ':');
        let xmin: u64 = parts.next()?.parse().ok()?;
        let xmax: u64 = parts.next()?.parse().ok()?;
        let xip_str = parts.next()?;
        if xmin > xmax {
            return None;
        }
        let mut xip = Vec::new();
        if !xip_str.is_empty() {
            for piece in xip_str.split(',') {
                if xip.len() >= MAX_XIP {
                    return None;
                }
                let x: u64 = piece.parse().ok()?;
                if x < xmin || x >= xmax {
                    return None;
                }
                if xip.last().is_some_and(|&prev| prev >= x) {
                    return None;
                }
                xip.push(x);
            }
        }
        Some(Self { xmin, xmax, xip })
    }

    /// Formats as PostgreSQL's `pg_snapshot` text form.
    pub fn format(&self) -> String {
        let mut out = format!("{}:{}:", self.xmin, self.xmax);
        for (i, x) in self.xip.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&x.to_string());
        }
        out
    }

    /// True iff `txid` was already finished (committed) in this snapshot, matching
    /// `pg_visible_in_snapshot(txid, snap)`.
    pub fn visible(&self, txid: u64) -> bool {
        txid < self.xmax && (txid < self.xmin || self.xip.binary_search(&txid).is_err())
    }
}

/// Decoded opaque cursor of the gateway invalidation feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedCursor {
    pub at_ms: i64,
    pub snap: Snapshot,
    /// Set when paginating through a single transaction that wrote more than one page of rows:
    /// `partial.0` stays in `snap.xip` and rows of that transaction with `seq <= partial.1` are
    /// skipped on the next page.
    pub partial: Option<(u64, i64)>,
}

/// Outcome of decoding a caller-supplied `?after=` cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CursorDecode {
    Valid(FeedCursor),
    /// A cursor written by another release's cursor version (e.g. during rollback): trigger resync.
    UnknownVersion,
    /// Structurally malformed or overlong cursor (`400 Bad Request`).
    Invalid,
}

impl FeedCursor {
    pub fn encode(&self) -> String {
        let partial = match self.partial {
            Some((xid, seq)) => format!("{xid}:{seq}"),
            None => String::new(),
        };
        let plain = format!(
            "{CURSOR_VERSION};{};{};{partial}",
            self.at_ms,
            self.snap.format()
        );
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(plain.as_bytes())
    }

    pub fn decode(raw: &str) -> CursorDecode {
        if raw.is_empty() || raw.len() > MAX_CURSOR_LEN || !raw.is_ascii() {
            return CursorDecode::Invalid;
        }
        let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw.as_bytes())
        else {
            return CursorDecode::Invalid;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return CursorDecode::Invalid;
        };
        let Some((ver, rest)) = text.split_once(';') else {
            return CursorDecode::Invalid;
        };
        if ver != CURSOR_VERSION {
            let looks_like_version = ver.len() >= 3
                && ver.len() <= 8
                && ver.starts_with("gw")
                && ver[2..].bytes().all(|b| b.is_ascii_digit());
            return if looks_like_version {
                CursorDecode::UnknownVersion
            } else {
                CursorDecode::Invalid
            };
        }
        let mut parts = rest.splitn(3, ';');
        let (Some(at_s), Some(snap_s), Some(partial_s)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return CursorDecode::Invalid;
        };
        let Ok(at_ms) = at_s.parse::<i64>() else {
            return CursorDecode::Invalid;
        };
        let Some(snap) = Snapshot::parse(snap_s) else {
            return CursorDecode::Invalid;
        };
        let partial = if partial_s.is_empty() {
            None
        } else {
            let Some((px_s, ps_s)) = partial_s.split_once(':') else {
                return CursorDecode::Invalid;
            };
            let (Ok(px), Ok(ps)) = (px_s.parse::<u64>(), ps_s.parse::<i64>()) else {
                return CursorDecode::Invalid;
            };
            if ps < 1 || snap.xip.binary_search(&px).is_err() {
                return CursorDecode::Invalid;
            }
            Some((px, ps))
        };
        CursorDecode::Valid(Self {
            at_ms,
            snap,
            partial,
        })
    }
}

pub(crate) fn unix_millis(at: OffsetDateTime) -> i64 {
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).unwrap_or(0)
}

/// Whether `prev` must be replaced by a full cache resync at `head_snap` / `head_now`.
pub(crate) fn needs_resync(
    prev: &FeedCursor,
    head_snap: &Snapshot,
    swept_xid: Option<u64>,
    head_now: OffsetDateTime,
    retention: Duration,
) -> bool {
    let now_ms = unix_millis(head_now);
    let retention_ms = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
    let skew_ms = i64::try_from(FUTURE_SKEW.as_millis()).unwrap_or(60_000);
    if now_ms.saturating_sub(prev.at_ms) > retention_ms {
        return true;
    }
    if prev.at_ms.saturating_sub(now_ms) > skew_ms {
        return true;
    }
    if prev.snap.xmin > head_snap.xmax {
        return true;
    }
    if swept_xid.is_some_and(|swept| swept >= prev.snap.xmin) {
        return true;
    }
    false
}

/// Computes the next cursor after reading `page_rows` (`(txid, seq)`) in `head_snap`, with
/// `next_row` being the optional `limit + 1` lookahead row when truncated.
pub(crate) fn compute_next_cursor(
    head_snap: &Snapshot,
    head_now: OffsetDateTime,
    prev: &FeedCursor,
    page_rows: &[(u64, i64)],
    next_row: Option<(u64, i64)>,
) -> FeedCursor {
    let now_ms = unix_millis(head_now);
    let Some((next_txid, _)) = next_row else {
        return FeedCursor {
            at_ms: now_ms,
            snap: head_snap.clone(),
            partial: None,
        };
    };
    let (last_txid, last_seq) = *page_rows
        .last()
        .expect("page_rows is non-empty when next_row is Some");
    let xmax = last_txid.saturating_add(1);
    let at_ms = prev.at_ms.min(now_ms);
    if next_txid == last_txid {
        let mut xip: Vec<u64> = head_snap
            .xip
            .iter()
            .copied()
            .filter(|&x| x < last_txid)
            .collect();
        xip.push(last_txid);
        let xmin = xip.first().copied().unwrap_or(xmax);
        FeedCursor {
            at_ms,
            snap: Snapshot { xmin, xmax, xip },
            partial: Some((last_txid, last_seq)),
        }
    } else {
        let xip: Vec<u64> = head_snap
            .xip
            .iter()
            .copied()
            .filter(|&x| x < xmax)
            .collect();
        let xmin = xip.first().copied().unwrap_or(xmax);
        FeedCursor {
            at_ms,
            snap: Snapshot { xmin, xmax, xip },
            partial: None,
        }
    }
}

/// Store border for the gateway invalidation feed (implemented by both
/// [`memory::MemoryGatewayInvalidations`] and [`postgres::PgGatewayInvalidations`]).
#[async_trait]
pub trait GatewayInvalidationStore: Send + Sync {
    /// Returns the current head cursor without replaying history (`?after=latest`).
    async fn latest_cursor(&self) -> Result<String>;

    /// Reads up to `limit` (clamped to `1..=MAX_LIMIT`) invalidations committed since
    /// `after_cursor`. Returns `Err(Error::Api(BadRequest))` for malformed cursors and
    /// `Ok(FeedPage { resync: true, .. })` when the cursor is expired, swept, or from another
    /// cursor version.
    async fn read_after(&self, after_cursor: &str, limit: u32) -> Result<FeedPage>;

    /// Subscribes to wakeup notifications fired when new invalidations commit.
    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<()>;

    /// Sweeps up to `batch` settled rows older than `cutoff` and returns the deleted count.
    async fn sweep(&self, cutoff: OffsetDateTime, batch: u32) -> Result<u64>;

    /// Count of resync responses emitted by this store since start.
    fn resync_count(&self) -> u64;
}

/// Periodically sweeps invalidation rows older than [`SWEEP_AGE`] in small batches.
pub async fn run_sweeper(store: std::sync::Arc<dyn GatewayInvalidationStore>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let cutoff = crate::now() - time::Duration::seconds(SWEEP_AGE.as_secs() as i64);
        loop {
            match store.sweep(cutoff, SWEEP_BATCH).await {
                Ok(n) if n >= u64::from(SWEEP_BATCH) => {
                    tracing::debug!(
                        target: "ruum::gateway_invalidations",
                        deleted = n,
                        "swept a batch of old gateway invalidations"
                    );
                    continue;
                }
                Ok(n) if n > 0 => {
                    tracing::debug!(
                        target: "ruum::gateway_invalidations",
                        deleted = n,
                        "swept old gateway invalidations"
                    );
                    break;
                }
                Ok(_) => break,
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::gateway_invalidations",
                        error = %e,
                        "gateway invalidations sweep failed"
                    );
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_parse_format_and_visibility() {
        let s = Snapshot::parse("100:105:100,102").unwrap();
        assert_eq!(s.format(), "100:105:100,102");
        assert!(s.visible(99));
        assert!(!s.visible(100));
        assert!(s.visible(101));
        assert!(!s.visible(102));
        assert!(s.visible(103));
        assert!(s.visible(104));
        assert!(!s.visible(105));
        assert!(!s.visible(200));

        let empty = Snapshot::parse("42:42:").unwrap();
        assert_eq!(empty.format(), "42:42:");
        assert!(empty.visible(41));
        assert!(!empty.visible(42));

        // Bad snapshots are refused.
        for bad in [
            "",
            "10:9:",
            "10:12:9",
            "10:12:12",
            "10:12:11,10",
            "10:12:10,10",
            "a:b:",
        ] {
            assert!(Snapshot::parse(bad).is_none(), "expected None for {bad:?}");
        }
    }

    #[test]
    fn cursor_round_trip_and_version_handling() {
        let c = FeedCursor {
            at_ms: 1_798_170_000_000,
            snap: Snapshot::parse("100:104:100,103").unwrap(),
            partial: Some((103, 7)),
        };
        let enc = c.encode();
        assert_eq!(FeedCursor::decode(&enc), CursorDecode::Valid(c));

        // Future version cursor triggers UnknownVersion -> resync on rollback.
        let future =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"gw2;1798170000000;10:10:;");
        assert_eq!(FeedCursor::decode(&future), CursorDecode::UnknownVersion);

        // Garbage is Invalid.
        assert_eq!(FeedCursor::decode(""), CursorDecode::Invalid);
        assert_eq!(FeedCursor::decode("not-base64!!!"), CursorDecode::Invalid);
    }
}
