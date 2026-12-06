//! Where the setups of `instantiateTemplate` live: `template_setups` (migration 0011). A
//! [`SetupStore`] has a memory implementation (unit tests, the in-memory server) and a Postgres
//! one; one conformance test runs on both (`super::tests`).
//!
//! A row is written when the setup starts (state `running`, every step `pending`), after each
//! step change ([`SetupStore::save`]), and once when it ends: the end state, `finished_at` and
//! the journal entry `template.instantiated` in one transaction. A row that is no longer
//! `running` never changes again: a late save of a runner whose setup the sweeper failed
//! changes nothing ([`SetupStore::save`] answers `false`).

use super::{SetupState, Step, StepState};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, PrincipalId, TenantId, UserId};
use crate::journal::{EventType, NewEntry};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use tokio::sync::Notify;
use uuid::Uuid;

/// One row of `template_setups`.
#[derive(Clone, Debug, PartialEq)]
pub struct SetupRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub template_id: String,
    pub template_version: String,
    pub project_node_id: NodeId,
    pub state: SetupState,
    pub steps: Vec<Step>,
    pub open_placeholders: Vec<String>,
    pub created_by: Actor,
    pub created_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
}

/// The end of a setup, written with its last steps.
#[derive(Clone, Debug)]
pub struct SetupEnd {
    pub state: SetupState,
    /// The data of the journal entry `template.instantiated` (on the project folder).
    pub entry: Option<Value>,
}

/// The rows of the setups.
#[async_trait]
pub trait SetupStore: Send + Sync {
    /// Writes a new row (state `running`).
    async fn insert(&self, row: &SetupRow) -> Result<()>;
    /// How many setups of the tenant are `running`.
    async fn count_running(&self, tenant: TenantId) -> Result<usize>;
    /// Writes a new row (state `running`) when the tenant has fewer than `max_running` running
    /// setups; `false` (nothing written) otherwise. The count and the write are one step
    /// (Postgres: a transaction lock of the tenant's setups), so two requests at once never pass
    /// the cap together.
    async fn insert_within(&self, row: &SetupRow, max_running: usize) -> Result<bool>;
    /// The row of the caller's tenant, or `None`.
    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<SetupRow>>;
    /// Writes the steps of a running setup, and with `end` its end state, `finished_at` and
    /// the journal entry (as `ctx`). `false` (nothing written) when the row is not running.
    async fn save(
        &self,
        ctx: &Context,
        id: Uuid,
        steps: &[Step],
        end: Option<SetupEnd>,
    ) -> Result<bool>;
    /// Fails every running setup of every tenant that started more than `older_than` ago, by
    /// the store's clock (Postgres: the database's `now()`, the same for every replica; the
    /// system; the sweeper of [`super::sweep_stale`]): a running step fails with `message`, the
    /// pending ones are skipped. Returns how many it failed.
    async fn fail_stale(&self, older_than: std::time::Duration, message: &str) -> Result<usize>;
    /// Woken after every write of this process (the long poll of `getTemplateSetup`; other
    /// processes are seen by the poll).
    fn changed(&self) -> &Notify;
}

/// The steps of a setup that ended without its runner: the running step fails with `message`,
/// pending steps are skipped.
pub fn failed_steps(steps: &[Step], message: &str) -> Vec<Step> {
    let mut out = steps.to_vec();
    let mut marked = false;
    for s in &mut out {
        match s.state {
            StepState::Running => {
                s.state = StepState::Failed;
                s.message = Some(message.to_string());
                marked = true;
            }
            StepState::Pending => s.state = StepState::Skipped,
            _ => {}
        }
    }
    if !marked && let Some(s) = out.iter_mut().find(|s| s.state == StepState::Skipped) {
        s.state = StepState::Failed;
        s.message = Some(message.to_string());
    }
    out
}

// ---------------------------------------------------------------------------- memory

/// The memory store. With a journal, the end of a setup writes its entry there.
#[derive(Default)]
pub struct MemorySetupStore {
    rows: Mutex<HashMap<(TenantId, Uuid), SetupRow>>,
    journal: Option<Arc<crate::journal::memory::MemoryJournal>>,
    changed: Notify,
}

impl MemorySetupStore {
    pub fn new(journal: Option<Arc<crate::journal::memory::MemoryJournal>>) -> Self {
        Self {
            rows: Mutex::default(),
            journal,
            changed: Notify::new(),
        }
    }

    /// Sets `created_at` of a row (the sweeper tests).
    #[cfg(test)]
    pub fn backdate(&self, tenant: TenantId, id: Uuid, at: OffsetDateTime) {
        if let Some(r) = self.rows.lock().expect("setups").get_mut(&(tenant, id)) {
            r.created_at = at;
        }
    }
}

#[async_trait]
impl SetupStore for MemorySetupStore {
    async fn insert(&self, row: &SetupRow) -> Result<()> {
        let mut rows = self.rows.lock().expect("setups");
        if rows.contains_key(&(row.tenant_id, row.id)) {
            return Err(Error::Internal("a setup with this ID exists".into()));
        }
        rows.insert((row.tenant_id, row.id), row.clone());
        drop(rows);
        self.changed.notify_waiters();
        Ok(())
    }

    async fn count_running(&self, tenant: TenantId) -> Result<usize> {
        Ok(self
            .rows
            .lock()
            .expect("setups")
            .values()
            .filter(|r| r.tenant_id == tenant && r.state == SetupState::Running)
            .count())
    }

    async fn insert_within(&self, row: &SetupRow, max_running: usize) -> Result<bool> {
        let mut rows = self.rows.lock().expect("setups");
        let running = rows
            .values()
            .filter(|r| r.tenant_id == row.tenant_id && r.state == SetupState::Running)
            .count();
        if running >= max_running {
            return Ok(false);
        }
        if rows.contains_key(&(row.tenant_id, row.id)) {
            return Err(Error::Internal("a setup with this ID exists".into()));
        }
        rows.insert((row.tenant_id, row.id), row.clone());
        drop(rows);
        self.changed.notify_waiters();
        Ok(true)
    }

    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<SetupRow>> {
        Ok(self
            .rows
            .lock()
            .expect("setups")
            .get(&(tenant, id))
            .cloned())
    }

    async fn save(
        &self,
        ctx: &Context,
        id: Uuid,
        steps: &[Step],
        end: Option<SetupEnd>,
    ) -> Result<bool> {
        let project = {
            let mut rows = self.rows.lock().expect("setups");
            let Some(r) = rows.get_mut(&(ctx.tenant, id)) else {
                return Ok(false);
            };
            if r.state != SetupState::Running {
                return Ok(false);
            }
            r.steps = steps.to_vec();
            if let Some(e) = &end {
                r.state = e.state;
                r.finished_at = Some(crate::now());
            }
            r.project_node_id
        };
        if let (
            Some(SetupEnd {
                entry: Some(data), ..
            }),
            Some(j),
        ) = (&end, &self.journal)
        {
            j.append(
                ctx,
                NewEntry {
                    node_id: Some(project),
                    revision: None,
                    event: EventType::TemplateInstantiated,
                    data: data.clone(),
                },
            )?;
        }
        self.changed.notify_waiters();
        Ok(true)
    }

    async fn fail_stale(&self, older_than: std::time::Duration, message: &str) -> Result<usize> {
        let before = crate::now() - time::Duration::seconds(older_than.as_secs() as i64);
        let mut n = 0;
        {
            let mut rows = self.rows.lock().expect("setups");
            for r in rows.values_mut() {
                if r.state == SetupState::Running && r.created_at < before {
                    r.steps = failed_steps(&r.steps, message);
                    r.state = SetupState::Failed;
                    r.finished_at = Some(crate::now());
                    n += 1;
                }
            }
        }
        if n > 0 {
            self.changed.notify_waiters();
        }
        Ok(n)
    }

    fn changed(&self) -> &Notify {
        &self.changed
    }
}

// ---------------------------------------------------------------------------- postgres

/// The Postgres store. Every statement filters by `tenant_id` and runs in a transaction of the
/// tenant (forced row-level security); only [`SetupStore::fail_stale`] reads every tenant, as
/// the system. A save locks its row (`for update`), so a runner and the sweeper take turns.
#[derive(Clone, Debug)]
pub struct PgSetupStore {
    pool: sqlx::PgPool,
    changed: Arc<Notify>,
}

impl PgSetupStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            changed: Arc::new(Notify::new()),
        }
    }
}

const COLUMNS: &str = "tenant_id, id, template_id, template_version, project_node_id, state, \
    steps, open_placeholders, created_kind, created_by, created_obo, created_at, finished_at";

fn state_text(s: SetupState) -> &'static str {
    match s {
        SetupState::Running => "running",
        SetupState::Done => "done",
        SetupState::Failed => "failed",
    }
}

fn state_of(s: &str) -> Result<SetupState> {
    match s {
        "running" => Ok(SetupState::Running),
        "done" => Ok(SetupState::Done),
        "failed" => Ok(SetupState::Failed),
        other => Err(Error::Internal(format!("unknown setup state {other}"))),
    }
}

fn steps_json(steps: &[Step]) -> Result<Value> {
    serde_json::to_value(steps).map_err(|e| Error::Internal(format!("setup steps: {e}")))
}

fn row_of(r: &sqlx::postgres::PgRow) -> Result<SetupRow> {
    use sqlx::Row;
    let state: String = r.try_get("state")?;
    let steps: Value = r.try_get("steps")?;
    let kind: PrincipalKind = r.try_get("created_kind")?;
    let by: Uuid = r.try_get("created_by")?;
    let obo: Option<Uuid> = r.try_get("created_obo")?;
    Ok(SetupRow {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        template_id: r.try_get("template_id")?,
        template_version: r.try_get("template_version")?,
        project_node_id: r.try_get("project_node_id")?,
        state: state_of(&state)?,
        steps: serde_json::from_value(steps)
            .map_err(|e| Error::Internal(format!("setup steps: {e}")))?,
        open_placeholders: r.try_get("open_placeholders")?,
        created_by: Actor {
            actor: PrincipalRef {
                kind,
                id: PrincipalId(by),
            },
            on_behalf_of: obo.map(UserId),
        },
        created_at: r.try_get("created_at")?,
        finished_at: r.try_get("finished_at")?,
    })
}

type TenantTx = sqlx::Transaction<'static, sqlx::Postgres>;

async fn insert_row(tx: &mut TenantTx, row: &SetupRow) -> Result<()> {
    sqlx::query(
        "insert into template_setups (tenant_id, id, template_id, template_version, \
         project_node_id, state, steps, open_placeholders, created_kind, created_by, \
         created_obo, created_at) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now())",
    )
    .bind(row.tenant_id.0)
    .bind(row.id)
    .bind(&row.template_id)
    .bind(&row.template_version)
    .bind(row.project_node_id.0)
    .bind(state_text(row.state))
    .bind(steps_json(&row.steps)?)
    .bind(&row.open_placeholders)
    .bind(row.created_by.actor.kind)
    .bind(row.created_by.actor.id.0)
    .bind(row.created_by.on_behalf_of.map(|u| u.0))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The tenant's running setups (the primary key `(tenant_id, id)` serves the filter).
async fn count_running_in(tx: &mut TenantTx, tenant: TenantId) -> Result<usize> {
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from template_setups where tenant_id = $1 and state = 'running'",
    )
    .bind(tenant.0)
    .fetch_one(&mut **tx)
    .await?;
    Ok(n.max(0) as usize)
}

#[async_trait]
impl SetupStore for PgSetupStore {
    async fn insert(&self, row: &SetupRow) -> Result<()> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, row.tenant_id).await?;
        insert_row(&mut tx, row).await?;
        tx.commit().await?;
        self.changed.notify_waiters();
        Ok(())
    }

    async fn count_running(&self, tenant: TenantId) -> Result<usize> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let n = count_running_in(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(n)
    }

    async fn insert_within(&self, row: &SetupRow, max_running: usize) -> Result<bool> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, row.tenant_id).await?;
        // One request of the tenant at a time from the count to the commit.
        sqlx::query(
            "select pg_advisory_xact_lock(hashtext('template_setups'), hashtext($1::text))",
        )
        .bind(row.tenant_id.0.to_string())
        .execute(&mut *tx)
        .await?;
        if count_running_in(&mut tx, row.tenant_id).await? >= max_running {
            return Ok(false);
        }
        insert_row(&mut tx, row).await?;
        tx.commit().await?;
        self.changed.notify_waiters();
        Ok(true)
    }

    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<SetupRow>> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from template_setups where tenant_id = $1 and id = $2"
        )))
        .bind(tenant.0)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(row_of).transpose()
    }

    async fn save(
        &self,
        ctx: &Context,
        id: Uuid,
        steps: &[Step],
        end: Option<SetupEnd>,
    ) -> Result<bool> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let current: Option<(String, Uuid)> = sqlx::query_as(
            "select state, project_node_id from template_setups \
             where tenant_id = $1 and id = $2 for update",
        )
        .bind(ctx.tenant.0)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((state, project)) = current else {
            return Ok(false);
        };
        if state_of(&state)? != SetupState::Running {
            return Ok(false);
        }
        let (new_state, finished) = match &end {
            Some(e) => (e.state, Some(crate::now())),
            None => (SetupState::Running, None),
        };
        sqlx::query(
            "update template_setups set steps = $3, state = $4, finished_at = $5 \
             where tenant_id = $1 and id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(id)
        .bind(steps_json(steps)?)
        .bind(state_text(new_state))
        .bind(finished)
        .execute(&mut *tx)
        .await?;
        if let Some(SetupEnd {
            entry: Some(data), ..
        }) = end
        {
            crate::journal::postgres::append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(NodeId(project)),
                    revision: None,
                    event: EventType::TemplateInstantiated,
                    data,
                },
            )
            .await?;
        }
        tx.commit().await?;
        self.changed.notify_waiters();
        Ok(true)
    }

    async fn fail_stale(&self, older_than: std::time::Duration, message: &str) -> Result<usize> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await?;
        // A bounded batch per call: the sweeper calls again on its next round.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from template_setups where state = 'running' \
             and created_at < now() - make_interval(secs => $1) \
             order by created_at limit 500 for update skip locked"
        )))
        .bind(older_than.as_secs() as f64)
        .fetch_all(&mut *tx)
        .await?;
        let mut n = 0;
        for r in &rows {
            let row = row_of(r)?;
            sqlx::query(
                "update template_setups set steps = $3, state = 'failed', finished_at = now() \
                 where tenant_id = $1 and id = $2",
            )
            .bind(row.tenant_id.0)
            .bind(row.id)
            .bind(steps_json(&failed_steps(&row.steps, message))?)
            .execute(&mut *tx)
            .await?;
            n += 1;
        }
        tx.commit().await?;
        if n > 0 {
            self.changed.notify_waiters();
        }
        Ok(n)
    }

    fn changed(&self) -> &Notify {
        &self.changed
    }
}
