//! In-memory search, for unit tests and for running without Docker. It scans the live nodes of
//! the tenant and follows the rules of the Postgres search.

use super::*;
use crate::authz::{Authz, Role};
use crate::nodes::memory::MemoryNodeStore;
use crate::nodes::{NodeStore, rules as node_rules};
use crate::tags::memory::MemoryTagStore;
use std::collections::HashMap;
use std::sync::Arc;

/// The in-memory search over the in-memory node and tag stores.
pub struct MemorySearch {
    authz: Arc<dyn Authz>,
    nodes: Arc<MemoryNodeStore>,
    tags: Arc<MemoryTagStore>,
    cursor_key: std::sync::RwLock<[u8; 32]>,
    scan_page: std::sync::atomic::AtomicUsize,
}

impl std::fmt::Debug for MemorySearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemorySearch").finish_non_exhaustive()
    }
}

impl MemorySearch {
    pub fn new(
        authz: Arc<dyn Authz>,
        nodes: Arc<MemoryNodeStore>,
        tags: Arc<MemoryTagStore>,
    ) -> Self {
        Self {
            authz,
            nodes,
            tags,
            cursor_key: std::sync::RwLock::new(rand::random()),
            scan_page: std::sync::atomic::AtomicUsize::new(crate::paging::DEFAULT_SCAN_PAGE),
        }
    }

    /// Sets how many raw candidates one `by_name` call scans (at least 1; tests use a small page).
    pub fn set_scan_page(&self, n: usize) {
        self.scan_page
            .store(n.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    fn cursor_key(&self) -> [u8; 32] {
        *self.cursor_key.read().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl Search for MemorySearch {
    fn set_cursor_key(&self, key: [u8; 32]) {
        *self.cursor_key.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    async fn by_name(&self, ctx: &Context, query: SearchQuery) -> Result<Page<SearchHit>> {
        let f = filters(&query)?;
        let op = f.cursor_op(&query);
        let Filters { q, node_type } = f;
        let key = self.cursor_key();
        let after = query
            .page
            .cursor
            .as_ref()
            .map(|c| crate::paging::open_value::<u64>(&key, &op, ctx, c))
            .transpose()?;
        let limit = query.page.limit() as usize;
        if let Some(w) = query.within {
            let seen = self.nodes.live_node(ctx.tenant, w).is_some()
                && node_rules::caller_view(&*self.authz, &*self.nodes, ctx, &[w])
                    .await?
                    .first()
                    .is_some_and(|v| v.role.is_some());
            if !seen {
                return Ok(Page::empty());
            }
        }
        let tagged = query.tag.map(|t| self.tags.tagged(ctx.tenant, t));
        let mut candidates: Vec<Node> = Vec::new();
        for n in self.nodes.live_nodes(ctx.tenant) {
            if n.parent_id.is_none()
                || q.as_ref()
                    .is_some_and(|q| !n.name.to_lowercase().contains(q))
                || node_type
                    .as_ref()
                    .is_some_and(|t| !t.matches(n.node_type.as_deref()))
                || query.kind.is_some_and(|k| k != n.kind)
                || tagged.as_ref().is_some_and(|t| !t.contains(&n.id))
            {
                continue;
            }
            if let Some(w) = query.within
                && !self.nodes.ancestors(ctx, n.id).await?.contains(&w)
            {
                continue;
            }
            candidates.push(n);
        }
        match &q {
            Some(q) => candidates.sort_by_key(|a| (rank(&a.name, q), a.id)),
            None => candidates.sort_by_key(|a| (a.name.to_lowercase(), a.id)),
        }
        let budget = self.scan_page.load(std::sync::atomic::Ordering::Relaxed);
        let candidates_ref = &candidates;
        let (visible, next) = crate::paging::scan_page(
            limit,
            budget,
            after,
            |after: Option<u64>, take| async move {
                let start = usize::try_from(after.unwrap_or(0)).unwrap_or(usize::MAX);
                let chunk: Vec<(u64, Node)> = candidates_ref
                    .iter()
                    .skip(start)
                    .take(take)
                    .cloned()
                    .enumerate()
                    .map(|(i, n)| ((start + i + 1) as u64, n))
                    .collect();
                Ok(chunk)
            },
            |(pos, _): &(u64, Node)| *pos,
            |batch| async move {
                let positions: HashMap<NodeId, u64> =
                    batch.iter().map(|(pos, n)| (n.id, *pos)).collect();
                let nodes: Vec<Node> = batch.into_iter().map(|(_, n)| n).collect();
                let seen = self.nodes.present(ctx, nodes, Some(Role::View)).await?;
                Ok(seen
                    .into_iter()
                    .filter_map(|n| positions.get(&n.id).copied().map(|pos| (pos, n)))
                    .collect::<Vec<(u64, Node)>>())
            },
            |(pos, _): &(u64, Node)| *pos,
        )
        .await?;
        let mut hits = Vec::with_capacity(visible.len());
        for (_, node) in visible {
            let path = self.nodes.path_of(ctx, node.id).await?;
            hits.push(SearchHit { node, path });
        }
        Ok(Page {
            items: hits,
            next_cursor: next.map(|pos| crate::paging::seal_value(&key, &op, ctx, &pos)),
        })
    }
}
