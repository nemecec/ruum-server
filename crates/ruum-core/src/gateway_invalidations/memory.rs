//! In-memory [`GatewayInvalidationStore`] for unit tests and running without Postgres.
//!
//! Uses the exact same MVCC snapshot model (`xmin:xmax:xip...`) as the Postgres store, and
//! exposes [`MemoryTx`] so tests can commit two transactions out of `seq` order.

use super::{
    CursorDecode, FeedCursor, FeedPage, GatewayInvalidationStore, InvalidationItem, MAX_LIMIT,
    NewInvalidation, RETENTION, Snapshot, compute_next_cursor, needs_resync, unix_millis,
};
use crate::error::{ApiError, Error, ErrorCode, Result};
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::broadcast;

#[derive(Clone, Debug)]
struct Row {
    seq: i64,
    txid: u64,
    created_at: OffsetDateTime,
    inv: NewInvalidation,
}

#[derive(Debug)]
struct State {
    next_seq: i64,
    next_txid: u64,
    /// Transactions currently in progress (for out-of-order commit tests).
    in_flight: BTreeMap<u64, Vec<Row>>,
    /// Committed rows, keyed by `(txid, seq)`.
    committed: BTreeMap<(u64, i64), Row>,
    swept_through_xid: Option<u64>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            next_seq: 0,
            next_txid: 1,
            in_flight: BTreeMap::new(),
            committed: BTreeMap::new(),
            swept_through_xid: None,
        }
    }
}

impl State {
    fn snapshot(&self) -> Snapshot {
        let xip: Vec<u64> = self.in_flight.keys().copied().collect();
        let xmax = self.next_txid;
        let xmin = xip.first().copied().unwrap_or(xmax);
        Snapshot { xmin, xmax, xip }
    }
}

/// In-memory implementation of [`GatewayInvalidationStore`].
#[derive(Debug)]
pub struct MemoryGatewayInvalidations {
    state: Mutex<State>,
    notify: broadcast::Sender<()>,
    retention: Duration,
    resyncs: AtomicU64,
}

impl Default for MemoryGatewayInvalidations {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryGatewayInvalidations {
    pub fn new() -> Self {
        Self::with_retention(RETENTION)
    }

    pub fn with_retention(retention: Duration) -> Self {
        let (notify, _) = broadcast::channel(64);
        Self {
            state: Mutex::new(State::default()),
            notify,
            retention,
            resyncs: AtomicU64::new(0),
        }
    }

    /// Appends one invalidation and commits it immediately, notifying waiting subscribers.
    pub fn record(&self, inv: NewInvalidation) -> i64 {
        let seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.next_seq += 1;
            let seq = st.next_seq;
            let txid = st.next_txid;
            st.next_txid += 1;
            let row = Row {
                seq,
                txid,
                created_at: crate::now(),
                inv,
            };
            st.committed.insert((txid, seq), row);
            seq
        };
        let _ = self.notify.send(());
        seq
    }

    /// Starts an explicit transaction whose rows stay invisible until [`Self::commit_tx`] is
    /// called (for testing out-of-order commits in conformance and unit tests).
    pub fn begin_tx(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let txid = st.next_txid;
        st.next_txid += 1;
        st.in_flight.insert(txid, Vec::new());
        txid
    }

    /// Appends a row inside an open transaction started by [`Self::begin_tx`].
    pub fn record_in_tx(&self, txid: u64, inv: NewInvalidation) -> i64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next_seq += 1;
        let seq = st.next_seq;
        let row = Row {
            seq,
            txid,
            created_at: crate::now(),
            inv,
        };
        st.in_flight
            .get_mut(&txid)
            .expect("txid must be open")
            .push(row);
        seq
    }

    /// Commits a transaction started by [`Self::begin_tx`], making its rows visible and waking
    /// subscribers.
    pub fn commit_tx(&self, txid: u64) {
        let had_rows = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let rows = st.in_flight.remove(&txid).unwrap_or_default();
            let had = !rows.is_empty();
            for row in rows {
                st.committed.insert((row.txid, row.seq), row);
            }
            had
        };
        if had_rows {
            let _ = self.notify.send(());
        }
    }

    /// Rolls back a transaction started by [`Self::begin_tx`].
    pub fn rollback_tx(&self, txid: u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.in_flight.remove(&txid);
    }

    /// Returns all currently committed invalidations (for test assertions).
    pub fn all(&self) -> Vec<InvalidationItem> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.committed
            .values()
            .map(|r| InvalidationItem {
                seq: r.seq,
                kind: r.inv.kind.as_str().to_owned(),
                tenant_id: r.inv.tenant_id,
                app_id: r.inv.app_id,
                target_id: r.inv.target_id,
                host: r.inv.host.clone(),
            })
            .collect()
    }
}

#[async_trait]
impl GatewayInvalidationStore for MemoryGatewayInvalidations {
    async fn latest_cursor(&self) -> Result<String> {
        let now = crate::now();
        let snap = self.state.lock().unwrap_or_else(|e| e.into_inner()).snapshot();
        Ok(FeedCursor {
            at_ms: unix_millis(now),
            snap,
            partial: None,
        }
        .encode())
    }

    async fn read_after(&self, after_cursor: &str, limit: u32) -> Result<FeedPage> {
        let limit = limit.clamp(1, MAX_LIMIT) as usize;
        let now = crate::now();
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let head_snap = st.snapshot();
        let latest = FeedCursor {
            at_ms: unix_millis(now),
            snap: head_snap.clone(),
            partial: None,
        }
        .encode();
        let prev = match FeedCursor::decode(after_cursor) {
            CursorDecode::Valid(c) => c,
            CursorDecode::UnknownVersion => {
                self.resyncs.fetch_add(1, Ordering::Relaxed);
                return Ok(FeedPage {
                    cursor: latest,
                    resync: true,
                    has_more: false,
                    items: Vec::new(),
                });
            }
            CursorDecode::Invalid => {
                return Err(Error::Api(ApiError::new(
                    ErrorCode::BadRequest,
                    "the invalidation feed cursor is not valid",
                )));
            }
        };
        if needs_resync(&prev, &head_snap, st.swept_through_xid, now, self.retention) {
            self.resyncs.fetch_add(1, Ordering::Relaxed);
            return Ok(FeedPage {
                cursor: latest,
                resync: true,
                has_more: false,
                items: Vec::new(),
            });
        }

        let mut matched: Vec<&Row> = Vec::with_capacity(limit + 1);
        for (&(txid, seq), row) in st.committed.range((prev.snap.xmin, 0)..) {
            if prev.snap.visible(txid) {
                continue;
            }
            if let Some((px, ps)) = prev.partial
                && txid == px
                && seq <= ps
            {
                continue;
            }
            matched.push(row);
            if matched.len() > limit {
                break;
            }
        }
        let has_more = matched.len() > limit;
        let next_row = if has_more {
            let r = matched.pop().expect("len > limit");
            Some((r.txid, r.seq))
        } else {
            None
        };
        let page_keys: Vec<(u64, i64)> = matched.iter().map(|r| (r.txid, r.seq)).collect();
        let next_cursor = compute_next_cursor(&head_snap, now, &prev, &page_keys, next_row);
        let items = matched
            .into_iter()
            .map(|r| InvalidationItem {
                seq: r.seq,
                kind: r.inv.kind.as_str().to_owned(),
                tenant_id: r.inv.tenant_id,
                app_id: r.inv.app_id,
                target_id: r.inv.target_id,
                host: r.inv.host.clone(),
            })
            .collect();
        Ok(FeedPage {
            cursor: next_cursor.encode(),
            resync: false,
            has_more,
            items,
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<()> {
        self.notify.subscribe()
    }

    async fn sweep(&self, cutoff: OffsetDateTime, batch: u32) -> Result<u64> {
        let batch = batch.clamp(1, 5000) as usize;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let xmin = st.snapshot().xmin;
        let victims: Vec<(u64, i64)> = {
            let mut cand: Vec<(OffsetDateTime, i64, u64)> = st
                .committed
                .values()
                .filter(|r| r.created_at < cutoff && r.txid < xmin)
                .map(|r| (r.created_at, r.seq, r.txid))
                .collect();
            cand.sort_by_key(|(at, seq, _)| (*at, *seq));
            cand.into_iter()
                .take(batch)
                .map(|(_, seq, txid)| (txid, seq))
                .collect()
        };
        let victim_set: BTreeSet<(u64, i64)> = victims.iter().copied().collect();
        let mut max_txid: Option<u64> = None;
        for key in &victim_set {
            if st.committed.remove(key).is_some() {
                max_txid = Some(max_txid.map_or(key.0, |m| m.max(key.0)));
            }
        }
        if let Some(m) = max_txid {
            st.swept_through_xid = Some(st.swept_through_xid.map_or(m, |cur| cur.max(m)));
        }
        Ok(victim_set.len() as u64)
    }

    fn resync_count(&self) -> u64 {
        self.resyncs.load(Ordering::Relaxed)
    }
}
