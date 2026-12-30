//! Search by name in Postgres: `lower(name) like '%q%'` on the trigram index
//! `nodes_name_trgm_idx`, best match first, then the permission filter with bulk checks
//! ([`crate::nodes::rules::caller_view`]).

use super::*;
use crate::authz::{Authz, Role};
use crate::journal::postgres::begin_tenant;
use crate::nodes::postgres::{COLUMNS, like_escape, node_of};
use crate::nodes::{NodeStore, rules as node_rules};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;

/// The Postgres search.
pub struct PgSearch {
    pool: PgPool,
    authz: Arc<dyn Authz>,
    nodes: Arc<dyn NodeStore>,
    cursor_key: std::sync::RwLock<[u8; 32]>,
    scan_page: std::sync::atomic::AtomicUsize,
}

impl std::fmt::Debug for PgSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSearch").finish_non_exhaustive()
    }
}

impl PgSearch {
    pub fn new(pool: PgPool, authz: Arc<dyn Authz>, nodes: Arc<dyn NodeStore>) -> Self {
        Self {
            pool,
            authz,
            nodes,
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

    async fn candidates(
        &self,
        ctx: &Context,
        f: &Filters,
        query: &SearchQuery,
        offset: usize,
        n: usize,
    ) -> Result<Vec<Node>> {
        // Without a name text the order is by name (decision 0003-7).
        let order = if f.q.is_some() {
            "(lower(n.name) = $6) desc, (lower(n.name) like $2 || '%' escape '\\') desc, \
             similarity(lower(n.name), $6) desc, length(n.name), n.id"
        } else {
            "lower(n.name), n.id"
        };
        let (exact, prefix) = match &f.node_type {
            Some(TypeFilter::Exact(t)) => (Some(t.clone()), None),
            Some(TypeFilter::Prefix(p)) => (None, Some(like_escape(p))),
            None => (None, None),
        };
        let sql = format!(
            "with recursive sub(id, depth) as ( \
                 select id, 0 from nodes where tenant_id = $1 and parent_id = $5 \
                     and trashed_at is null \
                 union all \
                 select c.id, sub.depth + 1 from nodes c join sub on c.parent_id = sub.id \
                 where c.tenant_id = $1 and c.trashed_at is null and sub.depth < 10000) \
             select {COLUMNS} from nodes n \
             where n.tenant_id = $1 and n.trashed_at is null and n.parent_id is not null \
             and ($2::text is null or lower(n.name) like '%' || $2 || '%' escape '\\') \
             and ($6::text is null) = ($2::text is null) \
             and ($3::node_kind is null or n.kind = $3) \
             and ($9::text is null or lower(n.type) = $9) \
             and ($10::text is null or lower(n.type) like $10 || '%' escape '\\') \
             and ($4::uuid is null or exists (select 1 from node_tags nt \
                  where nt.tenant_id = $1 and nt.node_id = n.id and nt.tag_id = $4)) \
             and ($5::uuid is null or n.id in (select id from sub)) \
             order by {order} \
             offset $7 limit $8"
        );
        let mut c = begin_tenant(&self.pool, ctx.tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .bind(f.q.as_deref().map(like_escape))
            .bind(query.kind)
            .bind(query.tag.map(|t| t.0))
            .bind(query.within.map(|w| w.0))
            .bind(f.q.as_deref())
            .bind(offset as i64)
            .bind(n as i64)
            .bind(exact)
            .bind(prefix)
            .fetch_all(&mut *c)
            .await?;
        c.commit().await?;
        rows.iter().map(|r| Ok(node_of(r)?.node)).collect()
    }
}

#[async_trait]
impl Search for PgSearch {
    fn set_cursor_key(&self, key: [u8; 32]) {
        *self.cursor_key.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    async fn by_name(&self, ctx: &Context, query: SearchQuery) -> Result<Page<SearchHit>> {
        let f = filters(&query)?;
        let op = f.cursor_op(&query);
        let key = self.cursor_key();
        let after = query
            .page
            .cursor
            .as_ref()
            .map(|c| crate::paging::open_value::<u64>(&key, &op, ctx, c))
            .transpose()?;
        let limit = query.page.limit() as usize;
        if let Some(w) = query.within {
            let seen = match self.nodes.get(ctx, w).await {
                Ok(n) => n.trashed_at.is_none() && n.my_role.is_some(),
                Err(e) if matches!(&e, crate::error::Error::Api(_)) => false,
                Err(e) => return Err(e),
            };
            if !seen {
                return Ok(Page::empty());
            }
        }
        let budget = self.scan_page.load(std::sync::atomic::Ordering::Relaxed);
        let f_ref = &f;
        let query_ref = &query;
        let (visible, next) = crate::paging::scan_page(
            limit,
            budget,
            after,
            |after: Option<u64>, take| async move {
                let start = usize::try_from(after.unwrap_or(0)).unwrap_or(usize::MAX);
                let batch = self.candidates(ctx, f_ref, query_ref, start, take).await?;
                Ok(batch
                    .into_iter()
                    .enumerate()
                    .map(|(i, n)| ((start + i + 1) as u64, n))
                    .collect::<Vec<(u64, Node)>>())
            },
            |(pos, _): &(u64, Node)| *pos,
            |batch| async move {
                let positions: HashMap<NodeId, u64> =
                    batch.iter().map(|(pos, n)| (n.id, *pos)).collect();
                let nodes: Vec<Node> = batch.into_iter().map(|(_, n)| n).collect();
                let seen =
                    node_rules::visible(&*self.authz, &*self.nodes, ctx, nodes, Role::View).await?;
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
