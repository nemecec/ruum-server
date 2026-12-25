//! The rows of the feed in memory, with the transactions of Postgres: tests can leave one open and
//! commit it late.

use super::{
    Found, GatewayInvalidationStore, InvalidationItem, Look, MAX_ITEMS, MAX_SCAN, Name,
    NewInvalidation, Snapshot,
};
use crate::error::Result;
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use time::OffsetDateTime;

#[derive(Debug, Default)]
struct State {
    /// The last number given to a transaction.
    last_txid: u64,
    open: BTreeMap<u64, Vec<NewInvalidation>>,
    committed: BTreeMap<u64, Vec<NewInvalidation>>,
    pending: Option<(Snapshot, OffsetDateTime)>,
    swept: Option<Snapshot>,
}

impl State {
    fn now(&self) -> Snapshot {
        Snapshot::new(self.last_txid + 1, self.open.keys().copied().collect())
    }
}

#[derive(Debug)]
pub struct MemoryGatewayInvalidations {
    state: Mutex<State>,
    max_items: usize,
    max_scan: usize,
}

impl Default for MemoryGatewayInvalidations {
    fn default() -> Self {
        Self::with_limits(MAX_ITEMS, MAX_SCAN)
    }
}

impl MemoryGatewayInvalidations {
    pub(crate) fn with_limits(max_items: usize, max_scan: usize) -> Self {
        Self {
            state: Mutex::default(),
            max_items,
            max_scan,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes a row in a transaction of its own.
    pub fn record(&self, inv: NewInvalidation) {
        let tx = self.begin();
        self.record_in(tx, inv);
        self.commit(tx);
    }

    /// Opens a transaction.
    pub fn begin(&self) -> u64 {
        let mut st = self.state();
        st.last_txid += 1;
        let tx = st.last_txid;
        st.open.insert(tx, Vec::new());
        tx
    }

    /// Writes a row in the open transaction, once.
    pub fn record_in(&self, tx: u64, inv: NewInvalidation) {
        let mut st = self.state();
        let rows = st.open.get_mut(&tx).expect("the transaction is open");
        if !rows.contains(&inv) {
            rows.push(inv);
        }
    }

    pub fn commit(&self, tx: u64) {
        let mut st = self.state();
        let rows = st.open.remove(&tx).expect("the transaction is open");
        st.committed.insert(tx, rows);
    }

    /// The rows that are there now.
    pub fn all(&self) -> Vec<InvalidationItem> {
        let st = self.state();
        st.committed
            .values()
            .flatten()
            .map(|r| r.item(None))
            .collect()
    }
}

#[async_trait]
impl GatewayInvalidationStore for MemoryGatewayInvalidations {
    async fn look(&self, after: Option<&Snapshot>) -> Result<Look> {
        let st = self.state();
        let new: Vec<&NewInvalidation> = after.map_or_else(Vec::new, |after| {
            st.committed
                .iter()
                .filter(|(tx, _)| !after.sees(**tx))
                .flat_map(|(_, rows)| rows)
                .collect()
        });
        let found = if new.len() <= self.max_items {
            Found::Items(new.iter().map(|r| r.item(None)).collect())
        } else {
            let name = |tenant_id, host| Name {
                tenant_id,
                tenant_slug: None,
                host,
            };
            let names: BTreeSet<_> = new
                .iter()
                .flat_map(|r| [name(r.tenant_id, None), name(r.tenant_id, r.host.clone())])
                .collect();
            if new.len() > self.max_scan || names.len() > self.max_items {
                Found::TooMany
            } else {
                Found::Names(names.into_iter().collect())
            }
        };
        Ok(Look {
            now: st.now(),
            swept: st.swept.clone(),
            found,
        })
    }

    async fn sweep(&self, age: Duration, batch: u32) -> Result<u32> {
        let now = crate::now();
        let mut st = self.state();
        let Some((pending, at)) = st.pending.clone() else {
            st.pending = Some((st.now(), now));
            return Ok(0);
        };
        if at > now {
            st.pending = Some((pending, now));
            return Ok(0);
        }
        if now - at < age {
            return Ok(0);
        }
        let mut left = batch;
        st.committed.retain(|tx, rows| {
            if pending.sees(*tx) {
                let gone = rows.len().min(left as usize);
                rows.drain(..gone);
                left -= gone as u32;
            }
            !rows.is_empty()
        });
        if left > 0 {
            st.pending = Some((st.now(), now));
        }
        st.swept = Some(pending);
        Ok(batch - left)
    }
}
