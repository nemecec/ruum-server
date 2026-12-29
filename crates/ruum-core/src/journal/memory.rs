//! In-memory journal, for unit tests and for running without Docker.
//!
//! The in-memory stores share one `MemoryJournal` (in an `Arc`) and call
//! [`MemoryJournal::append`] for each change.

use super::anchors::{self, Change, Facts};
use super::{EventType, Journal, JournalEntry, NewEntry, check_cursor, encode_cursor};
use crate::actor::Context;
use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use crate::paging::Page;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Debug, Default)]
struct TenantJournal {
    /// The newest `seq` given out.
    last_seq: i64,
    /// The kept entries, oldest first.
    entries: Vec<JournalEntry>,
    /// What stays of the dropped entries, by node and slot ([`super::anchors`]).
    anchors: Facts,
    /// The addresses of email grantees, by grant ([`super::take_address`]).
    addresses: HashMap<uuid::Uuid, String>,
}

impl TenantJournal {
    fn anchor(&mut self, change: Change) {
        let Change::DropTree(root) = change else {
            return anchors::apply(&mut self.anchors, change);
        };
        let mut gone = vec![root];
        let mut i = 0;
        while i < gone.len() {
            let below: Vec<NodeId> = self
                .anchors
                .values()
                .filter(|a| a.parent == Some(gone[i]) && !gone.contains(&a.node))
                .map(|a| a.node)
                .collect();
            gone.extend(below);
            i += 1;
        }
        self.anchors.retain(|(n, _), _| !gone.contains(n));
    }
}

#[derive(Debug, Default)]
pub struct MemoryJournal {
    tenants: Mutex<HashMap<TenantId, TenantJournal>>,
    appended: Notify,
    invalidations: OnceLock<Arc<crate::gateway_invalidations::memory::MemoryGatewayInvalidations>>,
}

impl MemoryJournal {
    /// Attaches the in-memory gateway invalidation store (card GW-FEED) so journal appends and
    /// in-memory app/domain stores emit invalidations in one place.
    pub fn set_invalidations(
        &self,
        store: Arc<crate::gateway_invalidations::memory::MemoryGatewayInvalidations>,
    ) {
        let _ = self.invalidations.set(store);
    }

    pub(crate) fn invalidations(
        &self,
    ) -> Option<&Arc<crate::gateway_invalidations::memory::MemoryGatewayInvalidations>> {
        self.invalidations.get()
    }

    /// Records a gateway invalidation if an invalidation store is attached.
    pub(crate) fn record_invalidation(&self, inv: crate::gateway_invalidations::NewInvalidation) {
        if let Some(store) = self.invalidations.get() {
            store.record(inv);
        }
    }
    /// Appends one entry at once and returns it with its `seq`. The tenant and the actor come
    /// from `ctx`.
    pub fn append(&self, ctx: &Context, entry: NewEntry) -> Result<JournalEntry> {
        super::refuse_unknown(&entry)?;
        Ok(self.push(ctx, entry))
    }

    /// Appends an entry of a type by its wire name, as a newer release would write a type that
    /// this release does not know. Only for the tests of backlog P-57.
    #[cfg(test)]
    pub(crate) fn append_as_newer_release(
        &self,
        ctx: &Context,
        node_id: Option<NodeId>,
        type_name: &str,
        data: serde_json::Value,
    ) -> i64 {
        self.push(
            ctx,
            NewEntry {
                node_id,
                revision: node_id.map(|_| 1),
                event: EventType::from_wire(type_name),
                data,
            },
        )
        .seq
    }

    fn push(&self, ctx: &Context, mut entry: NewEntry) -> JournalEntry {
        let written = {
            let mut tenants = self.tenants.lock().expect("journal lock");
            let t = tenants.entry(ctx.tenant).or_default();
            t.last_seq += 1;
            if let Some((id, email)) = super::take_address(&mut entry.data) {
                t.addresses.insert(id, email);
            }
            let written = JournalEntry {
                tenant_id: ctx.tenant,
                seq: t.last_seq,
                node_id: entry.node_id,
                revision: entry.revision,
                event: entry.event,
                actor: ctx.actor,
                at: crate::now(),
                data: entry.data,
            };
            t.entries.push(written.clone());
            written
        };
        if let Some(inv) = crate::gateway_invalidations::from_journal_entry(
            written.tenant_id,
            written.node_id,
            written.event,
            &written.data,
        ) {
            self.record_invalidation(inv);
        }
        if written.event == EventType::NodeRestored
            && let Some(store) = self.invalidations.get()
        {
            store.record_domains(written.tenant_id);
        }
        self.appended.notify_waiters();
        written
    }

    /// Drops the entries of the tenant with a `seq` below `seq`, as the journal retention does.
    /// For tests: the running server keeps an in-memory journal for as long as it lives.
    pub fn prune_before(&self, tenant: TenantId, seq: i64) {
        let mut tenants = self.tenants.lock().expect("journal lock");
        if let Some(t) = tenants.get_mut(&tenant) {
            let kept = t.entries.iter().position(|e| e.seq >= seq);
            let gone: Vec<_> = t.entries.drain(..kept.unwrap_or(t.entries.len())).collect();
            for change in gone.iter().flat_map(anchors::changes) {
                t.anchor(change);
            }
        }
    }

    /// See [`Journal::grant_addresses`].
    pub fn addresses(
        &self,
        tenant: TenantId,
        grants: &[uuid::Uuid],
    ) -> HashMap<uuid::Uuid, String> {
        let tenants = self.tenants.lock().expect("journal lock");
        let Some(t) = tenants.get(&tenant) else {
            return HashMap::new();
        };
        grants
            .iter()
            .filter_map(|g| Some((*g, t.addresses.get(g)?.clone())))
            .collect()
    }

    /// All kept entries of the tenant, oldest first. For the in-memory audit log.
    pub fn entries(&self, tenant: TenantId) -> Vec<JournalEntry> {
        let tenants = self.tenants.lock().expect("journal lock");
        tenants
            .get(&tenant)
            .map(|t| t.entries.clone())
            .unwrap_or_default()
    }

    fn last_seq(&self, tenant: TenantId) -> i64 {
        let tenants = self.tenants.lock().expect("journal lock");
        tenants.get(&tenant).map_or(0, |t| t.last_seq)
    }
}

#[async_trait]
impl Journal for MemoryJournal {
    async fn read(
        &self,
        ctx: &Context,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Page<JournalEntry>> {
        let tenants = self.tenants.lock().expect("journal lock");
        let (latest, oldest, entries) = match tenants.get(&ctx.tenant) {
            Some(t) => (
                t.last_seq,
                t.entries.first().map_or(t.last_seq + 1, |e| e.seq),
                t.entries.as_slice(),
            ),
            None => (0, 1, &[][..]),
        };
        let after = check_cursor(after, oldest, latest)?;
        let items: Vec<JournalEntry> = entries
            .iter()
            .filter(|e| e.seq > after)
            .take(limit.max(1) as usize)
            .cloned()
            .map(JournalEntry::generic_if_unknown)
            .collect();
        let next_cursor = Some(encode_cursor(items.last().map_or(after, |e| e.seq)));
        Ok(Page { items, next_cursor })
    }

    async fn latest_seq(&self, ctx: &Context) -> Result<i64> {
        Ok(self.last_seq(ctx.tenant))
    }

    async fn node_entries(
        &self,
        ctx: &Context,
        node: NodeId,
        before: i64,
        events: &[EventType],
        limit: u32,
    ) -> Result<Vec<JournalEntry>> {
        let wanted = |e: &JournalEntry| {
            e.seq < before && e.node_id == Some(node) && events.contains(&e.event)
        };
        let tenants = self.tenants.lock().expect("journal lock");
        let Some(t) = tenants.get(&ctx.tenant) else {
            return Ok(Vec::new());
        };
        let mut anchored: Vec<(bool, JournalEntry)> = t
            .anchors
            .values()
            .map(|a| {
                (
                    !a.slot.starts_with(anchors::PARENT),
                    a.clone().into_entry(ctx.tenant),
                )
            })
            .filter(|(_, e)| wanted(e))
            .collect();
        anchored.sort_by_key(|(other, e)| (std::cmp::Reverse(e.seq), *other));
        Ok(t.entries
            .iter()
            .rev()
            .filter(|e| wanted(e))
            .cloned()
            .chain(anchored.into_iter().map(|(_, e)| e))
            .take(limit as usize)
            .map(JournalEntry::generic_if_unknown)
            .collect())
    }

    async fn grant_addresses(
        &self,
        ctx: &Context,
        grants: &[uuid::Uuid],
    ) -> Result<HashMap<uuid::Uuid, String>> {
        Ok(self.addresses(ctx.tenant, grants))
    }

    async fn wait_for(&self, ctx: &Context, after: i64, timeout: Duration) -> Result<bool> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Register before the check, so an append between the check and the wait is seen.
            let notified = self.appended.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.last_seq(ctx.tenant) > after {
                return Ok(true);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Ok(self.last_seq(ctx.tenant) > after);
            }
        }
    }
}
