//! The rows of the feed in memory, with the transactions of Postgres: tests can leave one open and
//! commit it late.

use super::{
    Found, GatewayInvalidationStore, InvalidationItem, Look, MAX_ITEMS, MAX_SCAN, Name,
    NewInvalidation, Place, Snapshot,
};
use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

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

/// The slug of a workspace, from the store of the apps.
type SlugOf = Box<dyn Fn(TenantId) -> Option<String> + Send + Sync>;
/// The custom domains of a workspace that work or can be activated, from their store.
type DomainsOf = Box<dyn Fn(TenantId) -> Vec<(NodeId, String)> + Send + Sync>;

pub struct MemoryGatewayInvalidations {
    /// This store ([`Place::origin`]).
    origin: String,
    state: Mutex<State>,
    slug_of: OnceLock<SlugOf>,
    domains_of: OnceLock<DomainsOf>,
    max_items: usize,
    max_scan: usize,
}

impl std::fmt::Debug for MemoryGatewayInvalidations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryGatewayInvalidations")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Default for MemoryGatewayInvalidations {
    fn default() -> Self {
        Self::with_limits(MAX_ITEMS, MAX_SCAN)
    }
}

impl MemoryGatewayInvalidations {
    pub(crate) fn with_limits(max_items: usize, max_scan: usize) -> Self {
        Self {
            origin: Uuid::now_v7().to_string(),
            state: Mutex::default(),
            slug_of: OnceLock::new(),
            domains_of: OnceLock::new(),
            max_items,
            max_scan,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where the slugs of the workspaces are. The function must not write to this store.
    pub(crate) fn set_slugs(&self, slug_of: SlugOf) {
        let _ = self.slug_of.set(slug_of);
    }

    /// Where the custom domains are. The function must not write to this store.
    pub(crate) fn set_domains(&self, domains_of: DomainsOf) {
        let _ = self.domains_of.set(domains_of);
    }

    fn slug(&self, tenant: TenantId) -> Option<String> {
        self.slug_of.get().and_then(|f| f(tenant))
    }

    /// Writes a row in a transaction of its own.
    pub fn record(&self, inv: NewInvalidation) {
        self.record_all([inv]);
    }

    /// Writes rows in one transaction.
    pub fn record_all(&self, rows: impl IntoIterator<Item = NewInvalidation>) {
        let tx = self.begin();
        for inv in rows {
            self.record_in(tx, inv);
        }
        self.commit(tx);
    }

    /// As `record_domains` in Postgres: something of the workspace is back from the trash.
    pub(crate) fn record_domains(&self, tenant: TenantId) {
        let Some(domains_of) = self.domains_of.get() else {
            return;
        };
        self.record_all(
            domains_of(tenant)
                .into_iter()
                .map(|(app, host)| NewInvalidation::domain_changed(tenant, Some(app), Some(&host))),
        );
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
        let (now, swept, new) = {
            let st = self.state();
            let new: Vec<NewInvalidation> = after.map_or_else(Vec::new, |after| {
                st.committed
                    .iter()
                    .filter(|(tx, _)| !after.sees(**tx))
                    .flat_map(|(_, rows)| rows)
                    .cloned()
                    .collect()
            });
            (st.now(), st.swept.clone(), new)
        };
        // Without the lock: the slugs are behind the lock of another store.
        let found = if new.len() <= self.max_items {
            Found::Items(new.iter().map(|r| r.item(self.slug(r.tenant_id))).collect())
        } else {
            let name = |tenant_id, host| Name {
                tenant_id,
                tenant_slug: self.slug(tenant_id),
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
            now: Place {
                origin: self.origin.clone(),
                seen: now,
            },
            swept,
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
