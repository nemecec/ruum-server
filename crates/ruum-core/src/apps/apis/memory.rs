//! In-memory [`ApiKeyStore`]. One lock over all rows; every method filters by `tenant_id`.
//! Writes append their journal entries (`app.api_key_created`, `app.api_key_revoked`) to the
//! journal when one is given.

use super::*;
use crate::journal::{ChangeInfo, EventType, NewEntry, memory::MemoryJournal};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// The in-memory store of `app_api_keys`.
pub struct MemoryApiKeyStore {
    journal: Option<Arc<MemoryJournal>>,
    rows: Mutex<BTreeMap<(TenantId, Uuid), ApiKeyRow>>,
}

impl MemoryApiKeyStore {
    pub fn new(journal: Option<Arc<MemoryJournal>>) -> Self {
        Self {
            journal,
            rows: Mutex::new(BTreeMap::new()),
        }
    }

    fn rows(&self) -> std::sync::MutexGuard<'_, BTreeMap<(TenantId, Uuid), ApiKeyRow>> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(
        &self,
        ctx: &Context,
        app: NodeId,
        event: EventType,
        data: Value,
    ) -> Result<ChangeInfo> {
        match &self.journal {
            Some(j) => {
                let e = j.append(
                    ctx,
                    NewEntry {
                        node_id: Some(app),
                        revision: None,
                        event,
                        data,
                    },
                )?;
                Ok(ChangeInfo {
                    seq: Some(e.seq),
                    actor: ctx.actor,
                    at: e.at,
                })
            }
            None => Ok(ChangeInfo {
                seq: None,
                actor: ctx.actor,
                at: crate::now(),
            }),
        }
    }
}

#[async_trait]
impl ApiKeyStore for MemoryApiKeyStore {
    async fn insert(&self, ctx: &Context, key: NewApiKey) -> Result<Written<ApiKeyRow>> {
        let row = ApiKeyRow {
            tenant_id: ctx.tenant,
            id: key.id,
            app_id: key.app_id,
            name: key.name,
            prefix: key.prefix,
            key_hash: key.key_hash,
            api: key.api,
            scopes: key.scopes,
            rate_limit_per_minute: key.rate_limit_per_minute,
            expires_at: key.expires_at,
            last_used_at: None,
            created_by: key.created_by,
            created_at: key.created_at,
            revoked_at: None,
            revoked_by: None,
        };
        let mut rows = self.rows();
        let active = rows
            .values()
            .filter(|r| {
                r.tenant_id == ctx.tenant
                    && r.app_id == key.app_id
                    && r.revoked_at.is_none()
                    && r.expires_at > key.created_at
            })
            .count();
        if active >= MAX_ACTIVE_API_KEYS_PER_APP {
            return Err(active_key_limit_error());
        }
        if rows.contains_key(&(ctx.tenant, row.id))
            || rows.values().any(|r| r.key_hash == row.key_hash)
        {
            return Err(Error::api(
                ErrorCode::Conflict,
                "an API key with this hash already exists",
            ));
        }
        let change = self.change(
            ctx,
            row.app_id,
            EventType::AppApiKeyCreated,
            created_event_data(&row),
        )?;
        rows.insert((ctx.tenant, row.id), row.clone());
        Ok(Written { value: row, change })
    }

    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<ApiKeyRow>> {
        Ok(self.rows().get(&(tenant, id)).cloned())
    }

    async fn list(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<ApiKeyRow>> {
        let after = page.cursor.as_ref().map(parse_key_cursor).transpose()?;
        let limit = page.limit() as usize;
        let mut items: Vec<ApiKeyRow> = self
            .rows()
            .values()
            .filter(|k| k.tenant_id == tenant && k.app_id == app && after.is_none_or(|a| k.id > a))
            .cloned()
            .collect();
        items.sort_by_key(|k| k.id);
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|k| key_cursor(k.id))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn revoke(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<Option<Written<ApiKeyRow>>>> {
        let mut rows = self.rows();
        let Some(row) = rows.get_mut(&(ctx.tenant, id)) else {
            return Ok(None);
        };
        if row.app_id != app {
            return Ok(None);
        }
        if row.revoked_at.is_some() {
            return Ok(Some(None));
        }
        let mut updated = row.clone();
        updated.revoked_at = Some(crate::now());
        updated.revoked_by = Some(ctx.actor);
        let change = self.change(
            ctx,
            app,
            EventType::AppApiKeyRevoked,
            revoked_event_data(&updated),
        )?;
        *row = updated.clone();
        Ok(Some(Some(Written {
            value: updated,
            change,
        })))
    }

    async fn touch_last_used(
        &self,
        tenant: TenantId,
        id: Uuid,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let mut rows = self.rows();
        let Some(row) = rows.get_mut(&(tenant, id)) else {
            return Ok(false);
        };
        if row
            .last_used_at
            .is_some_and(|prev| at - prev < LAST_USED_MIN_INTERVAL)
        {
            return Ok(false);
        }
        row.last_used_at = Some(at);
        Ok(true)
    }

    async fn remove_app(&self, tenant: TenantId, app: NodeId) -> Result<usize> {
        let mut rows = self.rows();
        let before = rows.len();
        rows.retain(|_, r| !(r.tenant_id == tenant && r.app_id == app));
        Ok(before - rows.len())
    }
}
