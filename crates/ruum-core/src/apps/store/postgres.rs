//! The Postgres [`AppStore`] (tables `tenant_app_settings`, `apps`, `retired_app_slugs`,
//! `app_deployments` and, for releases, `versions` of migrations 0001 and 0011). Every statement
//! filters by `tenant_id` and runs in a transaction of the tenant (forced row-level security).
//! The tenant slug indexes span tenants; a clash there is a unique violation, never a read of
//! another tenant's row.

use super::*;
use crate::apps::limits::{AlwaysOnPlaces, AlwaysOnStanding};
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{EventType, NewEntry};
use sqlx::Row;
use sqlx::postgres::PgRow;

/// The sandbox slot of a deployment, read in the tenant's transaction `tx` (card I6-15).
async fn read_slot(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant: TenantId,
    deployment: Uuid,
    environment: Environment,
) -> Result<Option<SandboxSlot>> {
    let row = sqlx::query(
        "select instance_id, pending_id, coalesce(lease_until > now(), false) as lease_live, \
         secrets_rev, retired_ids, \
         case when active_until > now() then (extract(epoch from active_until) * 1000000)::bigint \
         end as activity \
         from sandbox_slots where tenant_id = $1 and deployment_id = $2 \
         and environment = $3::text::app_environment",
    )
    .bind(tenant)
    .bind(deployment)
    .bind(environment.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|r| -> Result<SandboxSlot> {
        Ok(SandboxSlot {
            instance: r.try_get("instance_id")?,
            pending: r.try_get("pending_id")?,
            lease_live: r.try_get("lease_live")?,
            secrets_rev: r.try_get("secrets_rev")?,
            retired: r.try_get("retired_ids")?,
            activity: r.try_get("activity")?,
        })
    })
    .transpose()
}

/// The Postgres store.
#[derive(Clone, Debug)]
pub struct PgAppStore {
    pool: sqlx::PgPool,
    /// The pool of the live-switch locks, apart from `pool` (Kimi W-2s run 11, 3): a holder
    /// keeps one of these connections while it does its release work on `pool`, so the locks
    /// never use up the connections that the holders (or other tenants) need. Made on first
    /// use, with the connect options of `pool`.
    locks: std::sync::Arc<std::sync::OnceLock<sqlx::PgPool>>,
    /// The pool of the held release records (card PUBLISH-2), apart from `locks`: a release holds
    /// its record while it holds its live switch, so on one pool a few releases at the same time
    /// would leave no connection for any of their records.
    run_holds: std::sync::Arc<std::sync::OnceLock<sqlx::PgPool>>,
    /// The pool of the site locks (backlog W2S-1), apart from `pool` and `locks` for the same
    /// reason: a publish holds its live switch while it takes the site lock.
    site_locks: std::sync::Arc<std::sync::OnceLock<sqlx::PgPool>>,
    /// Applies the tuple deletions of publications closed by a revoked approval right after the
    /// commit ([`AppStore::set_publication_cleanup`], T-199); the outbox worker otherwise.
    authz: std::sync::Arc<AuthzSlot>,
    /// The places of always-on apps are on ([`AppStore::set_always_on`]).
    always_on: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The engine handed over by [`AppStore::set_publication_cleanup`] (set once).
#[derive(Default)]
struct AuthzSlot(std::sync::OnceLock<std::sync::Arc<dyn crate::authz::Authz>>);

impl std::fmt::Debug for AuthzSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "AuthzSlot(set)"
        } else {
            "AuthzSlot(unset)"
        })
    }
}

/// At most this many site locks are held at the same time in one process (the deployments
/// that write a site, the publishes that copy an index, the garbage collection).
pub(crate) const SITE_LOCK_CONNECTIONS: u32 = 8;

/// At most this many live switches run at the same time in one process (each holds one
/// connection of the lock pool); more wait, up to the wait of the switch, then get
/// `live_switch_busy`.
pub(crate) const LIVE_SWITCH_CONNECTIONS: u32 = 4;

/// At most this many release records are held at the same time in one process. Never fewer than
/// [`LIVE_SWITCH_CONNECTIONS`]: a release holds at most one record at a time, under its live
/// switch, so then none waits for a connection.
pub(crate) const RUN_HOLD_CONNECTIONS: u32 = 4;
const _: () = assert!(RUN_HOLD_CONNECTIONS >= LIVE_SWITCH_CONNECTIONS);

impl PgAppStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            locks: std::sync::Arc::default(),
            run_holds: std::sync::Arc::default(),
            site_locks: std::sync::Arc::default(),
            authz: std::sync::Arc::default(),
            always_on: std::sync::Arc::default(),
        }
    }

    fn always_on(&self) -> bool {
        self.always_on.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Applies the outbox row of publications closed by a revoked approval, after the commit.
    async fn apply_closed_publications(&self, tenant: TenantId, outbox_id: Option<i64>) {
        if let (Some(id), Some(authz)) = (outbox_id, self.authz.0.get()) {
            crate::authz::outbox::apply_after_commit(&self.pool, authz.as_ref(), tenant, &[id])
                .await;
        }
    }

    fn site_lock_pool(&self) -> &sqlx::PgPool {
        self.site_locks.get_or_init(|| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(SITE_LOCK_CONNECTIONS)
                .min_connections(0)
                .idle_timeout(std::time::Duration::from_secs(60))
                .connect_lazy_with(crate::db_pool::holder_options(&self.pool))
        })
    }

    fn run_hold_pool(&self) -> &sqlx::PgPool {
        self.run_holds.get_or_init(|| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(RUN_HOLD_CONNECTIONS)
                .min_connections(0)
                .idle_timeout(std::time::Duration::from_secs(60))
                .connect_lazy_with(crate::db_pool::holder_options(&self.pool))
        })
    }

    fn lock_pool(&self) -> &sqlx::PgPool {
        self.locks.get_or_init(|| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(LIVE_SWITCH_CONNECTIONS)
                .min_connections(0)
                .idle_timeout(std::time::Duration::from_secs(60))
                .connect_lazy_with(crate::db_pool::holder_options(&self.pool))
        })
    }
}

/// The name of the unique constraint that a statement broke, if it broke one.
fn unique_violation(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("23505") => {
            Some(d.constraint().unwrap_or_default().to_string())
        }
        _ => None,
    }
}

const APP_COLUMNS: &str = "tenant_id, node_id, slug, settings, live_deployment_id, \
    slug_fixed_at, created_at, updated_at";

fn app_row(r: &PgRow) -> Result<AppRow> {
    let settings: Value = r.try_get("settings")?;
    Ok(AppRow {
        tenant_id: r.try_get("tenant_id")?,
        node_id: r.try_get("node_id")?,
        slug: r.try_get("slug")?,
        settings: AppSettings::from_stored(&settings),
        live_deployment_id: r.try_get("live_deployment_id")?,
        slug_fixed_at: r.try_get("slug_fixed_at")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

/// The start of a query over the releases of `$1`, the tenant (of the app `$2`, when it is not null):
/// `releases` has each one with its `content`, which makes two releases the same version. It is the
/// archive of a static release, or the image. A rebuild gives a version a new image, and a release that
/// commits at that moment, or a server of the release before, can leave another release of the version
/// at the lost one: so all images that rebuilds of the app connect are one content (`links`, both ways),
/// and the smallest digest names it.
macro_rules! release_contents {
    () => {
        "with recursive links as ( \
          select app_node_id, old_digest as a, coalesce(moved_to, new_digest) as b \
          from app_image_heals where tenant_id = $1 and coalesce(moved_to, new_digest) is not null \
          and ($2::uuid is null or app_node_id = $2) \
          union select app_node_id, coalesce(moved_to, new_digest), old_digest \
          from app_image_heals where tenant_id = $1 and coalesce(moved_to, new_digest) is not null \
          and ($2::uuid is null or app_node_id = $2)), \
         reach as ( \
          select app_node_id, image_digest as digest, image_digest as other \
          from app_deployments where tenant_id = $1 and environment = 'live' \
          and version_id is not null and image_digest is not null \
          and ($2::uuid is null or app_node_id = $2) \
          union select r.app_node_id, r.digest, l.b from reach r join links l \
          on l.app_node_id = r.app_node_id and l.a = r.other), \
         images as (select app_node_id, digest, min(other) as content from reach \
          group by app_node_id, digest), \
         releases as (select d.app_node_id, d.id, d.created_at, \
           coalesce(i.content, encode(d.archive_hash, 'hex')) as content \
          from app_deployments d left join images i \
          on i.app_node_id = d.app_node_id and i.digest = d.image_digest \
          where d.tenant_id = $1 and d.environment = 'live' and d.version_id is not null \
          and ($2::uuid is null or d.app_node_id = $2))"
    };
}

/// The start of a query that names the releases that stay ([`KEPT_RELEASES`]) `retained`: `$1` the
/// tenant, `$2` an app or null, `$3` [`kept_contents`]. The place of a content (`release_contents`) is
/// the place of its newest release (the live one has the first).
///
/// The order of `created_at` is the order in which the releases went live, also when the clocks of the
/// servers differ: the trigger `ruum_release_comes_last` (migration 0091) keeps it.
///
/// A request keeps its version until `kept_until`, which the database's clock wrote, or until
/// `expires_at`, whichever is later (a server of the release before writes `expires_at` only).
const RETAINED_RELEASES: &str = concat!(
    release_contents!(),
    ", newest as (select distinct on (app_node_id, content) app_node_id, content, created_at, id \
      from releases order by app_node_id, content, created_at desc, id desc), \
     places as (select app_node_id, content, row_number() over ( \
       partition by app_node_id order by created_at desc, id desc) as place from newest), \
     retained as (select r.id from releases r join places p \
       on p.app_node_id = r.app_node_id and p.content = r.content where p.place <= $3 \
      union select r.id from releases r where (r.app_node_id, r.content) in ( \
       select q.app_node_id, q.content from releases q join app_approvals a \
       on a.tenant_id = $1 and a.deployment_id = q.id \
       where a.status in ('pending', 'approved') \
       and greatest(a.expires_at, a.kept_until) > now()))"
);

/// Refuses an approval request that names a release a sweep gave up, and holds the release's row until
/// the transaction ends: no sweep gives it up while the request is written, and the next one sees the
/// request (`mark_versions_reclaimed`).
async fn refuse_reclaimed(
    tx: &mut sqlx::PgConnection,
    tenant: TenantId,
    deployment: Uuid,
) -> Result<()> {
    let gone: Option<bool> = sqlx::query_scalar(
        "select artifacts_reclaimed_at is not null from app_deployments \
         where tenant_id = $1 and id = $2 for share",
    )
    .bind(tenant)
    .bind(deployment)
    .fetch_optional(&mut *tx)
    .await?;
    if gone == Some(true) {
        return Err(crate::apps::image_gc::version_reclaimed(deployment));
    }
    Ok(())
}

/// The live content and the [`KEPT_RELEASES`] before it.
fn kept_contents() -> i64 {
    KEPT_RELEASES as i64 + 1
}

const DEPLOYMENT_COLUMNS: &str = "tenant_id, id, app_node_id, environment::text as environment, \
    state::text as state, short_id, version_id, label, draft, source_kind, source_node_id, \
    source_version_id, source_files, archive_hash, archive_size, archive_chunks, manifest, stages, \
    migrations, check_result, published_from, approval_id, created_kind, created_by, created_obo, created_at, \
    published_at, expires_at, image_digest, artifacts_reclaimed_at";

fn deployment_row(r: &PgRow) -> Result<DeploymentRow> {
    let env: String = r.try_get("environment")?;
    let state: String = r.try_get("state")?;
    let hash: Vec<u8> = r.try_get("archive_hash")?;
    let files: Option<Value> = r.try_get("source_files")?;
    Ok(DeploymentRow {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_node_id: r.try_get("app_node_id")?,
        environment: Environment::parse(&env)
            .ok_or_else(|| Error::Internal(format!("unknown environment {env}")))?,
        state: DeploymentState::parse(&state)
            .ok_or_else(|| Error::Internal(format!("unknown deployment state {state}")))?,
        short_id: r.try_get("short_id")?,
        version_id: r.try_get("version_id")?,
        label: r.try_get("label")?,
        draft: r.try_get("draft")?,
        source: DeploymentSource {
            kind: r.try_get("source_kind")?,
            node_id: r.try_get("source_node_id")?,
            version_id: r.try_get("source_version_id")?,
            files: files
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| Error::Internal(format!("source_files: {e}")))?,
        },
        archive: Archive {
            content_hash: hash
                .try_into()
                .map_err(|_| Error::Internal("an archive hash is not 32 bytes".into()))?,
            size: r.try_get("archive_size")?,
            chunks: r.try_get("archive_chunks")?,
        },
        manifest: r.try_get("manifest")?,
        stages: r.try_get("stages")?,
        migrations: r.try_get("migrations")?,
        check_result: r.try_get("check_result")?,
        published_from: r.try_get("published_from")?,
        approval_id: r.try_get("approval_id")?,
        created_by: Actor {
            actor: crate::actor::PrincipalRef {
                kind: r.try_get("created_kind")?,
                id: crate::ids::PrincipalId(r.try_get("created_by")?),
            },
            on_behalf_of: r
                .try_get::<Option<Uuid>, _>("created_obo")?
                .map(crate::ids::UserId),
        },
        created_at: r.try_get("created_at")?,
        published_at: r.try_get("published_at")?,
        expires_at: r.try_get("expires_at")?,
        image_digest: r.try_get("image_digest")?,
        artifacts_reclaimed_at: r.try_get("artifacts_reclaimed_at")?,
    })
}

/// The rule of [`AppStore::stale_previews`]; `$1` is the age in seconds after which a preview
/// without a lease counts, or null: such a preview never counts then.
const STALE_PREVIEW: &str = "environment = 'preview' and state in ('pending', 'running') \
     and (run_lease_until < now() \
      or (run_lease_until is not null and expires_at <= now()) \
      or (run_lease_until is null and created_at < now() - make_interval(secs => $1::float8)))";

const RELEASE_RUN_COLUMNS: &str = "tenant_id, app_node_id, deployment_id, actor_kind, actor_id, actor_obo, \
     regrant_live_id, migrations, targets, owner_id, trash_seq, started_at";

/// Bounds the wait for a release record that is held ([`AppStore::hold_release_run`]) in this
/// transaction.
async fn wait_for_held_runs(conn: &mut sqlx::PgConnection) -> Result<()> {
    sqlx::query("select set_config('lock_timeout', $1, true)")
        .bind(format!("{}ms", super::RUN_HELD_WAIT.as_millis()))
        .execute(conn)
        .await?;
    Ok(())
}

/// Writes the record `run` with its `owner`; when its deployment has one, that one gets the owner.
async fn insert_release_run(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    run: NewReleaseRun,
    owner: Uuid,
) -> Result<()> {
    let migrations = serde_json::to_value(&run.migrations)
        .map_err(|e| Error::Internal(format!("app_release_runs.migrations: {e}")))?;
    let targets = serde_json::to_value(&run.targets)
        .map_err(|e| Error::Internal(format!("app_release_runs.targets: {e}")))?;
    sqlx::query(
        "insert into app_release_runs \
         (tenant_id, deployment_id, app_node_id, actor_kind, actor_id, actor_obo, \
          regrant_live_id, migrations, targets, owner_id, trash_seq) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         on conflict (tenant_id, deployment_id) do update set owner_id = excluded.owner_id",
    )
    .bind(ctx.tenant)
    .bind(run.deployment_id)
    .bind(run.app_node_id)
    .bind(ctx.actor.actor.kind)
    .bind(ctx.actor.actor.id.0)
    .bind(ctx.actor.on_behalf_of.map(|u| u.0))
    .bind(run.regrant_live)
    .bind(migrations)
    .bind(targets)
    .bind(owner)
    .bind(run.trash_seq)
    .execute(conn)
    .await
    .map(|_| ())
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("23503") => Error::not_found("app"),
        e => e.into(),
    })
}

/// [`hold_fence`] for a write to the live side in this transaction. It locks the app's node first
/// (shared), so a trash of the app comes wholly before this write, which then sees it, or wholly
/// after it, and then its hook sees what this wrote (Kimi r14).
pub(super) async fn hold_fence_and_app(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    fence: Option<RunFence>,
) -> Result<()> {
    let Some(f) = fence else {
        return Ok(());
    };
    sqlx::query(
        "select 1 from nodes n where n.tenant_id = $1 and n.id = \
         (select r.app_node_id from app_release_runs r \
          where r.tenant_id = $1 and r.deployment_id = $2) for share of n",
    )
    .bind(tenant)
    .bind(f.deployment)
    .execute(&mut *conn)
    .await?;
    hold_fence(conn, tenant, fence).await
}

/// Checks `fence` in the transaction of the write that it guards ([`RunFence`]). The record stays
/// locked (shared) until that write commits, so a sweep or the trash that takes or ends the record
/// comes wholly before the write or wholly after it. A trash of the app since the release was asked
/// for ends the fence as well: a server of the release before runs the trash hook too, and does not know
/// the record.
pub(super) async fn hold_fence(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    fence: Option<RunFence>,
) -> Result<()> {
    let Some(f) = fence else {
        return Ok(());
    };
    let held: Option<i32> = sqlx::query_scalar(
        "select 1 from app_release_runs r \
         where r.tenant_id = $1 and r.deployment_id = $2 and r.owner_id = $3 \
         and not exists (select 1 from provider_deliveries d \
          where d.tenant_id = $1 and d.node_id = r.app_node_id and d.hook = 'trashed' \
          and d.seq > r.trash_seq) for share of r",
    )
    .bind(tenant)
    .bind(f.deployment)
    .bind(f.owner)
    .fetch_optional(conn)
    .await?;
    held.map(|_| ()).ok_or_else(super::release_run_lost)
}

fn release_run_row(r: &PgRow) -> Result<ReleaseRun> {
    Ok(ReleaseRun {
        tenant_id: r.try_get("tenant_id")?,
        app_node_id: r.try_get("app_node_id")?,
        deployment_id: r.try_get("deployment_id")?,
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: r.try_get("actor_kind")?,
                id: crate::ids::PrincipalId(r.try_get("actor_id")?),
            },
            on_behalf_of: r
                .try_get::<Option<Uuid>, _>("actor_obo")?
                .map(crate::ids::UserId),
        },
        regrant_live: r.try_get("regrant_live_id")?,
        migrations: serde_json::from_value(r.try_get("migrations")?)
            .map_err(|e| Error::Internal(format!("app_release_runs.migrations: {e}")))?,
        targets: serde_json::from_value(r.try_get("targets")?)
            .map_err(|e| Error::Internal(format!("app_release_runs.targets: {e}")))?,
        owner: r.try_get("owner_id")?,
        trash_seq: r.try_get("trash_seq")?,
        started_at: r.try_get("started_at")?,
    })
}

/// The columns of [`tenant_row`].
const TENANT_COLUMNS: &str = "tenant_id, slug, \
    public_apps_approved_at is not null as public_apps, \
    custom_domains_approved_at is not null as custom_domains";

fn tenant_row(r: &PgRow) -> Result<TenantAppSettings> {
    Ok(TenantAppSettings {
        tenant_id: r.try_get("tenant_id")?,
        slug: r.try_get("slug")?,
        public_apps_approved: r.try_get("public_apps")?,
        custom_domains_approved: r.try_get("custom_domains")?,
    })
}

async fn read_tenant(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
) -> Result<Option<TenantAppSettings>> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {TENANT_COLUMNS} from tenant_app_settings where tenant_id = $1"
    )))
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(tenant_row).transpose()
}

/// The time of a release: this server's clock, but never ahead of the database's. A release comes
/// after the newest one of its app (migration 0091), so one server whose clock runs ahead would move
/// the times of all later releases, and with them the next runs of scheduled jobs (backlog T-569).
/// The caller holds the lock of the app's row.
async fn release_time(conn: &mut sqlx::PgConnection) -> Result<OffsetDateTime> {
    not_ahead(conn, crate::now()).await
}

/// `at`, or the database's time when that is earlier.
pub(super) async fn not_ahead(
    conn: &mut sqlx::PgConnection,
    at: OffsetDateTime,
) -> Result<OffsetDateTime> {
    let earlier = sqlx::query_scalar("select least($1::timestamptz, clock_timestamp())");
    Ok(earlier.bind(at).fetch_one(&mut *conn).await?)
}

/// Inserts the row of a deployment (in the caller's transaction).
async fn insert_row(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    d: &NewDeployment,
    version: Option<VersionId>,
    now: OffsetDateTime,
) -> Result<DeploymentRow> {
    crate::blobs::postgres::record_chunks(&mut *conn, ctx.tenant, &d.new_chunks).await?;
    let files = d
        .source
        .files
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| Error::Internal(format!("source_files: {e}")))?;
    let release = d.is_release();
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "insert into app_deployments (tenant_id, id, app_node_id, environment, state, \
         short_id, version_id, label, draft, source_kind, source_node_id, source_version_id, \
         source_files, archive_hash, archive_size, archive_chunks, manifest, stages, migrations, \
         published_from, created_kind, created_by, created_obo, created_at, published_at, \
         expires_at, image_digest, run_lease_until) values ($1, $2, $3, $4::text::app_environment, \
         $5::text::app_deployment_state, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
         $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, \
         clock_timestamp() + make_interval(secs => $28::float8)) returning {DEPLOYMENT_COLUMNS}"
    )))
    .bind(ctx.tenant)
    .bind(d.id)
    .bind(d.app_node_id)
    .bind(d.environment.as_str())
    .bind(d.state.as_str())
    .bind(&d.short_id)
    .bind(version)
    .bind(d.label.as_deref())
    .bind(d.draft.as_deref())
    .bind(&d.source.kind)
    .bind(d.source.node_id)
    .bind(d.source.version_id)
    .bind(files)
    .bind(d.archive.content_hash.to_vec())
    .bind(d.archive.size)
    .bind(&d.archive.chunks)
    .bind(&d.manifest)
    .bind(&d.stages)
    .bind(&d.migrations)
    .bind(d.published_from)
    .bind(ctx.actor.actor.kind)
    .bind(ctx.actor.actor.id.0)
    .bind(ctx.actor.on_behalf_of.map(|u| u.0))
    .bind(now)
    .bind(release.then_some(now))
    .bind(d.expires_at)
    .bind(d.image_digest.as_deref())
    // The stages of a new preview start now (card PUBLISH-2).
    .bind(
        (d.environment == Environment::Preview && d.state.is_moving())
            .then(|| interval_secs(PREVIEW_LEASE)),
    )
    .fetch_one(&mut *conn)
    .await;
    match row {
        Ok(r) => deployment_row(&r),
        Err(e) if unique_violation(&e).is_some() => Err(Error::api(
            crate::error::ErrorCode::Conflict,
            "the deployment exists",
        )),
        Err(e) => Err(e.into()),
    }
}

/// Inserts a release version (encoding `app_release_v1`) in the caller's transaction.
async fn insert_version(conn: &mut sqlx::PgConnection, v: &Version, bytes: &[u8]) -> Result<()> {
    sqlx::query(
        "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
         content_hash, content_type, restored_from, label, actor_kind, actor, on_behalf_of, \
         created_at, updated_at) values ($1, $2, $3, $4, 'app_release_v1', $5, $6, $7, $8, $9, \
         $10, $11, $12, $13, $13)",
    )
    .bind(v.id)
    .bind(v.tenant_id)
    .bind(v.node_id)
    .bind(bytes)
    .bind(v.size_bytes)
    .bind(v.content_hash.0.to_vec())
    .bind(v.content_type.as_deref())
    .bind(v.restored_from)
    .bind(v.label.as_deref())
    .bind(v.actor.actor.kind)
    .bind(v.actor.actor.id.0)
    .bind(v.actor.on_behalf_of.map(|u| u.0))
    .bind(v.created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Makes `id` the live deployment of `app` (the old one `superseded` or `rolled_back`) and
/// fixes the slug.
async fn switch_live(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    app: NodeId,
    id: Uuid,
    previous: Option<Uuid>,
    replaced_state: DeploymentState,
    now: OffsetDateTime,
) -> Result<()> {
    if let Some(old) = previous {
        sqlx::query(
            "update app_deployments set state = $3::app_deployment_state \
             where tenant_id = $1 and id = $2",
        )
        .bind(tenant)
        .bind(old)
        .bind(replaced_state.as_str())
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(
        "update apps set live_deployment_id = $3, slug_fixed_at = coalesce(slug_fixed_at, $4), \
         updated_at = $4 where tenant_id = $1 and node_id = $2",
    )
    .bind(tenant)
    .bind(app)
    .bind(id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A version row of `versions` (the columns of [`VERSION_COLUMNS`]).
const VERSION_COLUMNS: &str = "id, size_bytes, content_hash, content_type, restored_from, label, \
    actor_kind, actor, on_behalf_of, created_at";

fn version_row(tenant: TenantId, node: NodeId, r: &PgRow) -> Result<Version> {
    let hash: Vec<u8> = r.try_get("content_hash")?;
    let hash: [u8; 32] = hash
        .try_into()
        .map_err(|_| Error::Internal("a stored hash is not 32 bytes".into()))?;
    Ok(Version {
        id: r.try_get("id")?,
        tenant_id: tenant,
        node_id: node,
        size_bytes: r.try_get("size_bytes")?,
        content_hash: crate::blobs::Hash(hash),
        content_type: r.try_get("content_type")?,
        restored_from: r.try_get("restored_from")?,
        label: r.try_get("label")?,
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: r.try_get("actor_kind")?,
                id: crate::ids::PrincipalId(r.try_get("actor")?),
            },
            on_behalf_of: r
                .try_get::<Option<Uuid>, _>("on_behalf_of")?
                .map(crate::ids::UserId),
        },
        created_at: r.try_get("created_at")?,
    })
}

const APPROVAL_COLUMNS: &str = "tenant_id, id, app_node_id, deployment_id, status::text as status, \
    changes, bound_archive_hash, bound_manifest_hash, bound_bindings, requested_kind, \
    requested_by, requested_obo, decided_by, decided_at, comment, expires_at, used_at, \
    telemetry_fields, classes, trash_seq, created_at";

fn approval_row(r: &PgRow) -> Result<ApprovalRow> {
    let h32 = |v: Vec<u8>| -> Result<[u8; 32]> {
        v.try_into()
            .map_err(|_| Error::Internal("a stored hash is not 32 bytes".into()))
    };
    Ok(ApprovalRow {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_node_id: r.try_get("app_node_id")?,
        deployment_id: r.try_get("deployment_id")?,
        status: r.try_get("status")?,
        changes: r.try_get("changes")?,
        bound_archive_hash: h32(r.try_get("bound_archive_hash")?)?,
        bound_manifest_hash: h32(r.try_get("bound_manifest_hash")?)?,
        bound_bindings: r.try_get("bound_bindings")?,
        requested_by: Actor {
            actor: crate::actor::PrincipalRef {
                kind: r.try_get("requested_kind")?,
                id: crate::ids::PrincipalId(r.try_get("requested_by")?),
            },
            on_behalf_of: r
                .try_get::<Option<Uuid>, _>("requested_obo")?
                .map(crate::ids::UserId),
        },
        decided_by: r.try_get("decided_by")?,
        decided_at: r.try_get("decided_at")?,
        comment: r.try_get("comment")?,
        expires_at: r.try_get("expires_at")?,
        used_at: r.try_get("used_at")?,
        telemetry_fields: r.try_get("telemetry_fields")?,
        classes: r.try_get("classes")?,
        trash_seq: r.try_get::<Option<i64>, _>("trash_seq")?.unwrap_or(0),
        created_at: r.try_get("created_at")?,
    })
}

async fn begin_system(pool: &sqlx::PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Appends the entries in the caller's transaction; the change of the first.
async fn append_all(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    node: NodeId,
    entries: Vec<(EventType, Value)>,
    at: OffsetDateTime,
) -> Result<ChangeInfo> {
    let mut first = None;
    for (event, data) in entries {
        let e = append(
            conn,
            ctx,
            NewEntry {
                node_id: Some(node),
                revision: None,
                event,
                data,
            },
        )
        .await?;
        first.get_or_insert(ChangeInfo {
            seq: Some(e.seq),
            actor: ctx.actor,
            at: e.at,
        });
    }
    Ok(first.unwrap_or(ChangeInfo {
        seq: None,
        actor: ctx.actor,
        at,
    }))
}

/// The settings row of the tenant, made with the first free candidate when missing. Each try
/// runs under a savepoint, so a clash with another tenant's slug (a unique violation on the
/// global indexes) leaves the transaction usable.
async fn ensure_in(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    candidates: &[String],
) -> Result<TenantAppSettings> {
    if let Some(t) = read_tenant(conn, tenant).await? {
        return Ok(t);
    }
    for slug in candidates {
        sqlx::query("savepoint ruum_tenant_slug")
            .execute(&mut *conn)
            .await?;
        let tried = async {
            sqlx::query("insert into tenant_app_settings (tenant_id, slug) values ($1, $2)")
                .bind(tenant)
                .bind(slug)
                .execute(&mut *conn)
                .await?;
            sqlx::query(
                "insert into retired_app_slugs (tenant_id, kind, slug) values ($1, 'tenant', $2)",
            )
            .bind(tenant)
            .bind(slug)
            .execute(&mut *conn)
            .await?;
            Ok::<(), sqlx::Error>(())
        }
        .await;
        match tried {
            Ok(()) => {
                sqlx::query("release savepoint ruum_tenant_slug")
                    .execute(&mut *conn)
                    .await?;
                return read_tenant(conn, tenant)
                    .await?
                    .ok_or_else(|| Error::Internal("tenant_app_settings row is missing".into()));
            }
            Err(e) => match unique_violation(&e) {
                Some(constraint) => {
                    sqlx::query("rollback to savepoint ruum_tenant_slug")
                        .execute(&mut *conn)
                        .await?;
                    if constraint == "tenant_app_settings_pkey" {
                        // Another request made the row first.
                        if let Some(t) = read_tenant(conn, tenant).await? {
                            return Ok(t);
                        }
                    }
                }
                None => return Err(e.into()),
            },
        }
    }
    Err(no_free_slug())
}

/// The advisory lock key of the site lock of a tenant: 8 bytes of a keyed hash of the tenant
/// (a clash only makes two tenants wait for each other).
fn site_lock_key(tenant: TenantId) -> i64 {
    let mut h = blake3::Hasher::new();
    h.update(b"ruum.apps.static_sites.v1");
    h.update(tenant.0.as_bytes());
    let b = h.finalize();
    let mut k = [0u8; 8];
    k.copy_from_slice(&b.as_bytes()[..8]);
    i64::from_be_bytes(k)
}

/// The advisory lock key of a workspace limit of a tenant (card LIM-1): 8 bytes of a BLAKE3 hash
/// of a fixed prefix, the limit's name and the tenant (a clash only makes two tenants wait).
pub(crate) fn workspace_limit_key(limit: &str, tenant: TenantId) -> i64 {
    let mut h = blake3::Hasher::new();
    h.update(b"ruum.apps.workspace_limit.v1");
    h.update(limit.as_bytes());
    h.update(tenant.0.as_bytes());
    let b = h.finalize();
    let mut k = [0u8; 8];
    k.copy_from_slice(&b.as_bytes()[..8]);
    i64::from_be_bytes(k)
}

/// Each wait for a lock in `tx` ends after `wait` from here on, with an error ([`lock_wait_ended`]).
async fn wait_for_locks(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    wait: std::time::Duration,
) -> Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "set local lock_timeout = '{}ms'",
        wait.as_millis()
    )))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `409 conflict` that can be repeated, when `e` is the end of a wait for a lock.
fn lock_wait_ended(e: Error) -> Error {
    match &e {
        Error::Database(sqlx::Error::Database(d)) if d.code().as_deref() == Some("55P03") => {
            crate::apps::limits::space_busy()
        }
        _ => e,
    }
}

/// Takes the advisory lock of a workspace limit (card LIM-1) in `tx`, waiting at most
/// [`LIMIT_LOCK_WAIT`]: a longer wait is an error, and the caller fails closed. The database's
/// time after the wait.
async fn lock_workspace_limit(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    limit: &str,
    tenant: TenantId,
) -> Result<OffsetDateTime> {
    wait_for_locks(tx, LIMIT_LOCK_WAIT).await?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(workspace_limit_key(limit, tenant))
        .execute(&mut **tx)
        .await?;
    // Back to the setting without this transaction's `set local` (review of LIM-1, nit).
    sqlx::query("set local lock_timeout to default")
        .execute(&mut **tx)
        .await?;
    // One time for every statement after the wait: a bound value is an index bound, which the
    // volatile `clock_timestamp()` in a predicate is not (Kimi re-check 2 of LIM-1).
    Ok(sqlx::query_scalar("select clock_timestamp()")
        .fetch_one(&mut **tx)
        .await?)
}

/// The claim of a sandbox slot ([`AppStore::claim_sandbox_slot`]): true when it won. The
/// conflicting row is locked also when the condition fails, so a read after it sees the slot
/// that won. `admitted`: the time read after the workspace's lock and the running time of the
/// admission (card LIM-1); the lease and the conditions use that time, and the slot counts as
/// running until the running time (never earlier than it did).
async fn write_claim(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant: TenantId,
    deployment: Uuid,
    environment: Environment,
    claim: &SlotClaim,
    admitted: Option<(OffsetDateTime, OffsetDateTime)>,
) -> Result<bool> {
    let (at, active_until) = admitted.unzip();
    Ok(sqlx::query(
        "insert into sandbox_slots (tenant_id, deployment_id, environment, pending_id, \
         lease_token, lease_until, active_until) values ($1, $2, $3::text::app_environment, $4, \
         $5, coalesce($11::timestamptz, now()) + make_interval(secs => $6), $10::timestamptz) \
         on conflict (tenant_id, deployment_id, environment) do update set \
         instance_id = null, pending_id = excluded.pending_id, \
         lease_token = excluded.lease_token, lease_until = excluded.lease_until, \
         secrets_rev = null, updated_at = now(), \
         active_until = case when $10::timestamptz is null then sandbox_slots.active_until \
         else greatest(coalesce(sandbox_slots.active_until, $10::timestamptz), $10::timestamptz) end, \
         retired_ids = (sandbox_slots.retired_ids || array_remove( \
         array[sandbox_slots.pending_id, sandbox_slots.instance_id], null)) \
         [greatest(1, cardinality(sandbox_slots.retired_ids || array_remove( \
         array[sandbox_slots.pending_id, sandbox_slots.instance_id], null)) - $9 + 1) :] \
         where (sandbox_slots.instance_id is null or sandbox_slots.instance_id = $7::uuid) \
         and (sandbox_slots.pending_id is null or (sandbox_slots.pending_id = $8::uuid \
         and (sandbox_slots.lease_until is null \
         or sandbox_slots.lease_until <= coalesce($11::timestamptz, now()))))",
    )
    .bind(tenant)
    .bind(deployment)
    .bind(environment.as_str())
    .bind(claim.pending)
    .bind(claim.token)
    .bind(claim.lease.as_secs_f64())
    .bind(claim.replaces)
    .bind(claim.abandoned)
    .bind(SLOT_RETIRED_KEPT as i32)
    .bind(active_until)
    .bind(at)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}

/// The apps of `tenant` that ask to be always on ([`crate::apps::limits::AlwaysOnPlaces`], card LR-5b).
/// For a count, under the workspace's lock. The condition is the one of [`always_on_apps_sql`].
async fn always_on_places_in(
    tx: &mut sqlx::PgConnection,
    tenant: TenantId,
) -> Result<AlwaysOnPlaces> {
    let plan: Option<crate::tenants::Plan> =
        sqlx::query_scalar("select plan from tenants where id = $1")
            .bind(tenant)
            .fetch_optional(&mut *tx)
            .await?;
    let sql = format!(
        "select d.app_node_id, (n.id is null or n.trashed_at is not null) as trashed, \
         t.state::text as state, t.state_reason from app_deployments d \
         join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
          and a.live_deployment_id = d.id \
         left join nodes n on n.tenant_id = d.tenant_id and n.id = d.app_node_id \
         left join typed_nodes t on t.tenant_id = d.tenant_id and t.node_id = d.app_node_id \
         where d.tenant_id = $1 and {ASKS_ALWAYS_ON} \
         order by d.always_on_waits_since nulls first, d.app_node_id"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;
    let apps = rows
        .iter()
        .map(|r| {
            let state: Option<String> = r.try_get("state")?;
            let standing = AppStanding {
                trashed: r.try_get("trashed")?,
                state: match state {
                    Some(s) => Some((
                        crate::providers::store::parse_state(&s)?,
                        r.try_get("state_reason")?,
                    )),
                    None => None,
                },
            };
            Ok((
                r.try_get("app_node_id")?,
                crate::apps::run_gate::may_run(&standing),
            ))
        })
        .collect::<Result<Vec<(NodeId, bool)>>>()?;
    Ok(AlwaysOnPlaces {
        allowed: plan.is_some_and(|p| crate::apps::plan::AppPlanLimits::of(p).always_on),
        apps,
    })
}

/// The count of a sandbox admission (card LIM-1), under the workspace's lock taken at `at`:
/// whether the deployment exists in the tenant, the tenant's limit, its other slots that run,
/// and whether this slot runs already. Times that ran out are cleared first, so the count reads
/// only the slots that may run (the partial indexes of migrations 0027 and 0028) and never the
/// whole history of the tenant (Kimi review of LIM-1, finding 4).
///
/// With `always_on`, each kept app ([`AlwaysOnPlaces::kept`]) other than the asking one counts as one of
/// the others, whether it runs or not, and the slots of its live version and of one old version do not
/// count on their own ([`crate::apps::limits::old_versions_that_count`]). For the live slot of a kept app the
/// others are only the rest: its place is its own.
async fn sandbox_count(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    tenant: TenantId,
    deployment: Uuid,
    environment: Environment,
    default_limit: u32,
    at: OffsetDateTime,
    always_on: bool,
) -> Result<(bool, u32, i64, bool)> {
    let kept = if always_on {
        always_on_places_in(&mut *tx, tenant).await?.kept()
    } else {
        Vec::new()
    };
    let kept: Vec<Uuid> = kept.into_iter().map(|app| app.0).collect();
    sqlx::query(
        "update sandbox_slots set active_until = null \
         where tenant_id = $1 and active_until is not null \
         and active_until <= $2",
    )
    .bind(tenant)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    // Two range reads: slots whose time runs, and starts whose lease runs (without a running
    // time). Neither reads ended history.
    let (app, limit, others, own): (Option<Uuid>, i64, i64, bool) = sqlx::query_as(
        "select (select app_node_id from app_deployments where tenant_id = $1 and id = $2), \
         coalesce((select max_sandboxes from tenants where id = $1), $4)::bigint, \
         (select count(*) from sandbox_slots where tenant_id = $1 \
          and active_until > $5 \
          and not (environment = 'live' and exists (select 1 from app_deployments d \
           where d.tenant_id = $1 and d.id = deployment_id and d.app_node_id = any($6))) \
          and not (deployment_id = $2 and environment = $3::text::app_environment)) \
         + (select count(*) from sandbox_slots where tenant_id = $1 \
          and pending_id is not null and lease_until > $5 \
          and (active_until is null or active_until <= $5) \
          and not (environment = 'live' and exists (select 1 from app_deployments d \
           where d.tenant_id = $1 and d.id = deployment_id and d.app_node_id = any($6))) \
          and not (deployment_id = $2 and environment = $3::text::app_environment)), \
         exists (select 1 from sandbox_slots where tenant_id = $1 and deployment_id = $2 \
          and environment = $3::text::app_environment \
          and (active_until > $5 \
           or (pending_id is not null and lease_until > $5)))",
    )
    .bind(tenant)
    .bind(deployment)
    .bind(environment.as_str())
    .bind(i64::from(default_limit))
    .bind(at)
    .bind(&kept)
    .fetch_one(&mut **tx)
    .await?;
    let places = kept
        .iter()
        .filter(|k| environment != Environment::Live || app != Some(**k))
        .count();
    // The old versions of the kept apps that run, and this slot when it is one. Two range reads, as above.
    let old: Vec<i64> = if kept.is_empty() {
        Vec::new()
    } else {
        sqlx::query_scalar(
            "select count(*) from (\
              select deployment_id from sandbox_slots where tenant_id = $1 \
               and active_until > $4 and environment = 'live' \
              union select deployment_id from sandbox_slots where tenant_id = $1 \
               and pending_id is not null and lease_until > $4 and environment = 'live' \
              union select $2::uuid where $3::boolean) s \
             join app_deployments d on d.tenant_id = $1 and d.id = s.deployment_id \
             join apps a on a.tenant_id = $1 and a.node_id = d.app_node_id \
             where d.app_node_id = any($5) and a.live_deployment_id is distinct from d.id \
             group by d.app_node_id",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment == Environment::Live)
        .bind(at)
        .bind(&kept)
        .fetch_all(&mut **tx)
        .await?
    };
    let places = places
        + old
            .into_iter()
            .map(|n| crate::apps::limits::old_versions_that_count(usize::try_from(n).unwrap_or(0)))
            .sum::<usize>();
    Ok((
        app.is_some(),
        u32::try_from(limit).unwrap_or(default_limit),
        others.saturating_add(i64::try_from(places).unwrap_or(i64::MAX)),
        own,
    ))
}

/// The longest wait for the lock of a workspace limit.
const LIMIT_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The longest wait of a release that is counted (card ALWAYSON2) for the lock of the workspace, and then
/// for each row that it locks before it decides. Short: an automatic rollback holds its migration locks
/// meanwhile, and then the apps of the workspace wait for this release.
const RELEASE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The longest wait of each write of such a release. It holds the lock of the workspace, so every admission
/// waits for it, at most [`LIMIT_LOCK_WAIT`].
const RELEASE_WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The advisory lock key of the live switch of one app: 8 bytes of a keyed hash of the tenant
/// and the app (a clash only makes two apps wait for each other).
fn live_switch_key(tenant: TenantId, app: NodeId) -> i64 {
    let mut h = blake3::Hasher::new();
    h.update(b"ruum.apps.live_switch.v1");
    h.update(tenant.0.as_bytes());
    h.update(app.0.as_bytes());
    let b = h.finalize();
    let mut k = [0u8; 8];
    k.copy_from_slice(&b.as_bytes()[..8]);
    i64::from_be_bytes(k)
}

/// The statement of one keyset page of an app's deployment IDs: the first page, or the page
/// after the cursor `$3` (`after`). The cursor has no `$3 is null or` form: in a generic plan
/// of a prepared statement Postgres cannot use such a predicate as an index bound, so it scans
/// every row before the cursor and filters it out, and a late page of a big app reads the
/// whole history (Kimi run 13, W2S-4).
pub(crate) fn deployment_ids_sql(after: bool) -> &'static str {
    if after {
        "select id from app_deployments where tenant_id = $1 and app_node_id = $2 \
         and id > $3 order by id limit $4"
    } else {
        "select id from app_deployments where tenant_id = $1 and app_node_id = $2 \
         order by id limit $3"
    }
}

/// The statement of one page of [`AppStore::list_open_previews`]: `$1` tenant, `$2` app node,
/// `$3` now, `$4` ready only, `$5` limit and, `after`, the cursor `$6` (`created_at`) and `$7`
/// (`id`). The predicate of `app_deployments_open_previews_idx` (migration 0024) is repeated
/// word for word, without casts, so the planner uses that partial index and never walks past
/// ended previews; the cursor has its own statement, so it is an index bound also in a generic
/// plan (Kimi review sec2k of SEC-2, finding 2).
pub(crate) fn open_previews_sql(after: bool) -> String {
    open_previews_sql_of(DEPLOYMENT_COLUMNS, after)
}

/// [`open_previews_sql`] with other columns (card LIM-1: the `secrets` of the manifests only).
pub(crate) fn open_previews_sql_of(columns: &str, after: bool) -> String {
    let cursor = if after {
        "and (created_at, id) < ($6, $7) "
    } else {
        ""
    };
    format!(
        "select {columns} from app_deployments \
         where tenant_id = $1 and app_node_id = $2 \
         and environment = 'preview' and state in ('pending', 'running', 'ready') \
         {cursor}\
         and (not $4 or state = 'ready') \
         and (expires_at is null or expires_at > $3) \
         order by created_at desc, id desc limit $5"
    )
}

/// The statement of one page of [`AppStore::retired_sandbox_slots`] (card LR-4): `$1` now, `$2`
/// limit and, `after`, the cursor `$3` (tenant) and `$4` (deployment). The predicate of
/// `sandbox_slots_instance_idx` (migration 0103) is repeated word for word, and the cursor has its
/// own statement, as in [`open_previews_sql`]. The environment is not in the cursor: a deployment
/// has one, and under row security Postgres takes no comparison of an enum as an index bound.
pub(crate) fn retired_sandbox_slots_sql(after: bool) -> String {
    let cursor = if after {
        "and (s.tenant_id, s.deployment_id) > ($3, $4) "
    } else {
        ""
    };
    format!(
        "select s.tenant_id, d.app_node_id, s.deployment_id, s.environment::text as environment, \
         coalesce(s.instance_id, s.pending_id) as instance_id, s.instance_id is null as pending, \
         s.secrets_rev from sandbox_slots s \
         join app_deployments d on d.tenant_id = s.tenant_id and d.id = s.deployment_id \
         join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
         join nodes n on n.tenant_id = d.tenant_id and n.id = d.app_node_id \
         where (s.instance_id is not null or s.pending_id is not null) {cursor}\
         and (s.instance_id is not null or s.lease_until is null or s.lease_until <= now()) \
         and not (n.trashed_at is null and s.environment = d.environment and case d.environment \
          when 'live' then d.state = 'live' and a.live_deployment_id is not distinct from d.id \
          else d.state in ('pending', 'running', 'ready') \
           and (d.expires_at is null or d.expires_at > $1) end) \
         order by s.tenant_id, s.deployment_id limit $2"
    )
}

/// Whether the live deployment `d` asks to be always on
/// ([`crate::apps::keeper::asks_always_on`]): the predicate of `app_deployments_always_on_idx`
/// (migration 0106), word for word.
const ASKS_ALWAYS_ON: &str = "d.environment = 'live' \
     and d.state = 'live' and d.manifest->>'runtime' <> 'static' \
     and d.manifest#>'{resources,min_instances}' > '0'::jsonb \
     and jsonb_typeof(d.manifest#>'{resources,min_instances}') = 'number'";

/// The statement of one page of [`AppStore::always_on_apps`] (card LR-5a): `$1` limit and, `after`,
/// the cursor `$2` (tenant) and `$3` (app). The cursor has its own statement, as in
/// [`open_previews_sql`].
pub(crate) fn always_on_apps_sql(after: bool) -> String {
    let cursor = if after {
        "and (d.tenant_id, d.app_node_id) > ($2, $3) "
    } else {
        ""
    };
    format!(
        "select d.tenant_id, d.app_node_id, d.id from app_deployments d \
         join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
          and a.live_deployment_id = d.id \
         where {ASKS_ALWAYS_ON} {cursor}\
         order by d.tenant_id, d.app_node_id limit $1"
    )
}

/// Changes the platform admin's approvals of `tenant` in the caller's transaction and reads the
/// settings back ([`AppStore::set_approval`]).
async fn approval_in(
    tx: &mut sqlx::PgConnection,
    tenant: TenantId,
    candidates: &[String],
    change: &ApprovalChange,
) -> Result<TenantAppSettings> {
    ensure_in(&mut *tx, tenant, candidates).await?;
    if let Some(p) = change.public_apps {
        sqlx::query(
                "update tenant_app_settings set \
                 public_apps_approved_at = case when $2 then coalesce(public_apps_approved_at, now()) end, \
                 public_apps_approved_by = case when $2 then $3 end, updated_at = now() \
                 where tenant_id = $1",
            )
            .bind(tenant)
            .bind(p)
            .bind(&change.by)
            .execute(&mut *tx)
            .await?;
        crate::gateway_invalidations::postgres::record_in(
            &mut *tx,
            &crate::gateway_invalidations::NewInvalidation::tenant_apps_changed(tenant),
        )
        .await?;
    }
    if let Some(d) = change.custom_domains {
        sqlx::query(
                "update tenant_app_settings set \
                 custom_domains_approved_at = case when $2 then coalesce(custom_domains_approved_at, now()) end, \
                 custom_domains_approved_by = case when $2 then $3 end, updated_at = now() \
                 where tenant_id = $1",
            )
            .bind(tenant)
            .bind(d)
            .bind(&change.by)
            .execute(&mut *tx)
            .await?;
    }
    read_tenant(&mut *tx, tenant)
        .await?
        .ok_or_else(|| Error::Internal("tenant_app_settings row is missing".into()))
}

/// Closes the project publications of `tenant` in the caller's transaction when `change` turns
/// the public-apps approval off (card V-1a, T-199). Returns the outbox row of the tuple deletions.
async fn close_publications_in(
    tx: &mut sqlx::PgConnection,
    tenant: TenantId,
    change: &ApprovalChange,
) -> Result<Option<i64>> {
    if change.public_apps != Some(false) {
        return Ok(None);
    }
    crate::publication::postgres::close_after_approval_revoked(tx, tenant).await
}

impl PgAppStore {
    /// The insert of a deployment. With `check_source`, `None` when a version of its source is
    /// gone (see [`AppStore::insert_deployment_of_source`]).
    async fn insert_new(
        &self,
        ctx: &Context,
        d: NewDeployment,
        check_source: bool,
    ) -> Result<Option<DeploymentRow>> {
        let tenant = ctx.tenant;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        if check_source {
            let wanted: std::collections::BTreeSet<Uuid> = d
                .source
                .version_id
                .iter()
                .map(|v| v.0)
                .chain(d.source.files.iter().flatten().map(|f| f.version_id.0))
                .collect();
            // Key share: maintenance cannot delete them until this commits, and it reads the
            // rows that name them after it holds its own locks (`PgContentStore::prune`). A row
            // it holds now is about to go: skipped, never waited for (no deadlock with a pass
            // over many files).
            let kept = sqlx::query_scalar::<_, Uuid>(
                "select id from versions where tenant_id = $1 and id = any($2) \
                 for key share skip locked",
            )
            .bind(tenant)
            .bind(wanted.iter().copied().collect::<Vec<_>>())
            .fetch_all(&mut *tx)
            .await?;
            if kept.len() != wanted.len() {
                return Ok(None);
            }
        }
        let previous: Option<Option<Uuid>> = sqlx::query_scalar(
            "select live_deployment_id from apps where tenant_id = $1 and node_id = $2 for update",
        )
        .bind(tenant)
        .bind(d.app_node_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(previous) = previous else {
            return Err(Error::not_found("app"));
        };
        let now = if d.is_release() {
            release_time(&mut tx).await?
        } else {
            crate::now()
        };
        let release = d.is_release().then(|| release_version(ctx, &d, None, now));
        if let Some((v, bytes)) = &release {
            insert_version(&mut tx, v, bytes).await?;
        }
        let row = insert_row(&mut tx, ctx, &d, release.as_ref().map(|(v, _)| v.id), now).await?;
        if release.is_some() {
            switch_live(
                &mut tx,
                tenant,
                d.app_node_id,
                d.id,
                previous,
                DeploymentState::Superseded,
                now,
            )
            .await?;
        }
        if release.is_some() || row.state == DeploymentState::Ready {
            crate::gateway_invalidations::postgres::record_in(
                &mut tx,
                &crate::gateway_invalidations::NewInvalidation::app_changed(tenant, d.app_node_id),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(Some(row))
    }
}

#[async_trait]
impl AppStore for PgAppStore {
    async fn tenant_settings(&self, tenant: TenantId) -> Result<Option<TenantAppSettings>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let t = read_tenant(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(t)
    }

    async fn settings_of_tenants(
        &self,
        tenants: &[TenantId],
    ) -> Result<HashMap<TenantId, TenantAppSettings>> {
        if tenants.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<Uuid> = tenants.iter().map(|t| t.0).collect();
        // Spans tenants (the system flag), so the filter below is the only one: the tenants that
        // the caller named, nothing else (backlog T-565).
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {TENANT_COLUMNS} from tenant_app_settings where tenant_id = any($1)"
        )))
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| tenant_row(r).map(|s| (s.tenant_id, s)))
            .collect()
    }

    async fn ensure_tenant_settings(
        &self,
        tenant: TenantId,
        candidates: &[String],
    ) -> Result<TenantAppSettings> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let t = ensure_in(&mut tx, tenant, candidates).await?;
        tx.commit().await?;
        Ok(t)
    }

    async fn set_approval(
        &self,
        tenant: TenantId,
        candidates: &[String],
        change: ApprovalChange,
    ) -> Result<TenantAppSettings> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let t = approval_in(&mut tx, tenant, candidates, &change).await?;
        let closed = close_publications_in(&mut tx, tenant, &change).await?;
        tx.commit().await?;
        self.apply_closed_publications(tenant, closed).await;
        Ok(t)
    }

    async fn set_approval_audited(
        &self,
        candidates: &[String],
        change: ApprovalChange,
        ctx: &Context,
        entry: crate::audit::NewAuditEntry,
        _audit: &dyn crate::audit::AuditLog,
    ) -> Result<TenantAppSettings> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // The row is made when missing, then locked: a concurrent change waits, so `before` is
        // the state this change replaces (Kimi review of ADMIN-1, finding 3).
        ensure_in(&mut tx, ctx.tenant, candidates).await?;
        sqlx::query("select 1 from tenant_app_settings where tenant_id = $1 for update")
            .bind(ctx.tenant)
            .execute(&mut *tx)
            .await?;
        let before = read_tenant(&mut tx, ctx.tenant).await?;
        let t = approval_in(&mut tx, ctx.tenant, candidates, &change).await?;
        let closed = close_publications_in(&mut tx, ctx.tenant, &change).await?;
        let entry = with_approval_states(entry, before.as_ref(), &t);
        crate::audit::postgres::record_in(&mut tx, ctx, entry).await?;
        tx.commit().await?;
        self.apply_closed_publications(ctx.tenant, closed).await;
        Ok(t)
    }

    fn set_publication_cleanup(
        &self,
        _cleanup: Option<std::sync::Arc<dyn crate::publication::PublicationCleanup>>,
        authz: std::sync::Arc<dyn crate::authz::Authz>,
    ) {
        let _ = self.authz.0.set(authz);
    }

    async fn app_host_known(
        &self,
        tenant_slug: &str,
        app_slug: &str,
        short_id: Option<&str>,
    ) -> Result<bool> {
        // Spans tenants (the system flag, for this transaction only); it reads one bit. The
        // preview is found by the unique index (tenant_id, short_id).
        let mut tx = begin_system(&self.pool).await?;
        let known: bool = sqlx::query_scalar(
            "select exists (select 1 from tenant_app_settings s \
             join apps a on a.tenant_id = s.tenant_id and a.slug = $2 \
             join nodes n on n.tenant_id = a.tenant_id and n.id = a.node_id \
                 and n.trashed_at is null \
             where s.slug = $1 and case when $3::text is null \
                 then a.live_deployment_id is not null \
                 else exists (select 1 from app_deployments d \
                     where d.tenant_id = a.tenant_id and d.short_id = $3 \
                     and d.app_node_id = a.node_id and d.environment = 'preview' \
                     and d.state in ('pending', 'running', 'ready') \
                     and (d.expires_at is null or d.expires_at > now())) end)",
        )
        .bind(tenant_slug)
        .bind(app_slug)
        .bind(short_id)
        .fetch_one(&mut *tx)
        .await?;
        // A former address with a "moved" page serves that page (card ADDR-1): the rule of
        // `ruum_app_moved_lookup` (migration 0029), so it gets its certificate too.
        let moved = if known || short_id.is_some() {
            false
        } else {
            sqlx::query_scalar(
                "select exists (select 1 from tenant_app_settings s \
                 join retired_app_slugs r on r.tenant_id = s.tenant_id and r.kind = 'app' \
                     and r.slug = $2 and r.moved_to_app_node_id is not null \
                 join apps t on t.tenant_id = s.tenant_id and t.node_id = r.moved_to_app_node_id \
                 join nodes n on n.tenant_id = t.tenant_id and n.id = t.node_id \
                     and n.trashed_at is null \
                 where s.slug = $1 and t.slug <> $2 and not exists (select 1 from apps h \
                     where h.tenant_id = s.tenant_id and h.slug = $2))",
            )
            .bind(tenant_slug)
            .bind(app_slug)
            .fetch_one(&mut *tx)
            .await?
        };
        tx.commit().await?;
        Ok(known || moved)
    }

    async fn slug_state(&self, tenant: TenantId, slug: &str, node: NodeId) -> Result<SlugState> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // `gone`: the app's node is a purge tombstone (in the trash with the tenant root as
        // its trash root, until the provider takes `purged`) or no longer exists. Its row still
        // holds the slug, but the slug is retired at once (review W-2s, 1).
        let holder: Option<(NodeId, bool)> = sqlx::query_as(
            "select a.node_id, not exists (select 1 from nodes n where n.tenant_id = $1 \
             and n.id = a.node_id and not exists (select 1 from nodes r where r.tenant_id = $1 \
             and r.id = n.trash_root and r.parent_id is null)) \
             from apps a where a.tenant_id = $1 and a.slug = $2 and a.node_id <> $3",
        )
        .bind(tenant)
        .bind(slug)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?;
        let used_by: Option<Option<NodeId>> = sqlx::query_scalar(
            "select app_node_id from retired_app_slugs \
             where tenant_id = $1 and kind = 'app' and slug = $2",
        )
        .bind(tenant)
        .bind(slug)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match (holder, used_by.flatten()) {
            (Some((_, true)), _) => SlugState::Retired,
            (Some((n, false)), _) => SlugState::InUse(n),
            (None, Some(n)) if n != node => SlugState::Retired,
            _ => SlugState::Free,
        })
    }

    async fn insert_app(&self, ctx: &Context, app: NewApp) -> Result<Option<AppRow>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let settings = serde_json::to_value(&app.settings)
            .map_err(|e| Error::Internal(format!("settings: {e}")))?;
        let now = crate::now();
        let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into apps (tenant_id, node_id, slug, settings, access, created_at, updated_at) \
             values ($1, $2, $3, $4, $5, $6, $6) returning {APP_COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(app.node_id)
        .bind(&app.slug)
        .bind(&settings)
        .bind(app.settings.access.as_str())
        .bind(now)
        .fetch_one(&mut *tx)
        .await;
        let row = match inserted {
            Ok(r) => app_row(&r)?,
            Err(e) => {
                return match unique_violation(&e).as_deref() {
                    Some("apps_tenant_id_slug_key") => Ok(None),
                    Some(_) => Err(Error::api(
                        crate::error::ErrorCode::Conflict,
                        "the app row exists",
                    )),
                    None => Err(e.into()),
                };
            }
        };
        sqlx::query(
            "insert into retired_app_slugs (tenant_id, kind, slug, app_node_id) \
             values ($1, 'app', $2, $3) \
             on conflict (tenant_id, slug) where kind = 'app' do nothing",
        )
        .bind(ctx.tenant)
        .bind(&app.slug)
        .bind(app.node_id)
        .execute(&mut *tx)
        .await?;
        let owner: Option<NodeId> = sqlx::query_scalar(
            "select app_node_id from retired_app_slugs \
             where tenant_id = $1 and kind = 'app' and slug = $2",
        )
        .bind(ctx.tenant)
        .bind(&app.slug)
        .fetch_one(&mut *tx)
        .await?;
        if owner != Some(app.node_id) {
            // Another app had this slug: never given again (the transaction rolls back).
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(row))
    }

    async fn insert_app_reusing(
        &self,
        ctx: &Context,
        app: NewApp,
        _audit: &dyn crate::audit::AuditLog,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Option<AppRow>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // The retired row is locked first: a concurrent reuse of the same slug waits, then
        // finds the slug held (the unique index of `apps`).
        let used: Option<Option<NodeId>> = sqlx::query_scalar(
            "select app_node_id from retired_app_slugs \
             where tenant_id = $1 and kind = 'app' and slug = $2 for update",
        )
        .bind(ctx.tenant)
        .bind(&app.slug)
        .fetch_optional(&mut *tx)
        .await?;
        if used.is_none() {
            return Ok(None);
        }
        let settings = serde_json::to_value(&app.settings)
            .map_err(|e| Error::Internal(format!("settings: {e}")))?;
        let now = crate::now();
        let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into apps (tenant_id, node_id, slug, settings, access, created_at, updated_at) \
             values ($1, $2, $3, $4, $5, $6, $6) returning {APP_COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(app.node_id)
        .bind(&app.slug)
        .bind(&settings)
        .bind(app.settings.access.as_str())
        .bind(now)
        .fetch_one(&mut *tx)
        .await;
        let row = match inserted {
            Ok(r) => app_row(&r)?,
            Err(e) => {
                return match unique_violation(&e).as_deref() {
                    Some("apps_tenant_id_slug_key") => Ok(None),
                    Some(_) => Err(Error::api(
                        crate::error::ErrorCode::Conflict,
                        "the app row exists",
                    )),
                    None => Err(e.into()),
                };
            }
        };
        sqlx::query(
            "update retired_app_slugs set app_node_id = $3, app_name = null, \
             moved_to_app_node_id = null, moved_at = null, moved_by = null \
             where tenant_id = $1 and kind = 'app' and slug = $2",
        )
        .bind(ctx.tenant)
        .bind(&app.slug)
        .bind(app.node_id)
        .execute(&mut *tx)
        .await?;
        // The audit entry of the reuse commits with it, or nothing does.
        crate::audit::postgres::record_in(&mut tx, ctx, entry).await?;
        crate::gateway_invalidations::postgres::record_in(
            &mut tx,
            &crate::gateway_invalidations::NewInvalidation::moved_changed(ctx.tenant),
        )
        .await?;
        tx.commit().await?;
        Ok(Some(row))
    }

    async fn note_app_name(
        &self,
        tenant: TenantId,
        slug: &str,
        node: NodeId,
        name: &str,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update retired_app_slugs set app_name = $4 \
             where tenant_id = $1 and kind = 'app' and slug = $2 and app_node_id = $3",
        )
        .bind(tenant)
        .bind(slug)
        .bind(node)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn retired_slug(&self, tenant: TenantId, slug: &str) -> Result<Option<RetiredSlug>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row: Option<(String, Option<String>, Option<Uuid>)> = sqlx::query_as(
            "select r.slug, r.app_name, t.node_id from retired_app_slugs r \
             left join apps t on t.tenant_id = r.tenant_id and t.node_id = r.moved_to_app_node_id \
             where r.tenant_id = $1 and r.kind = 'app' and r.slug = $2 \
             and not exists (select 1 from apps a where a.tenant_id = $1 and a.slug = r.slug)",
        )
        .bind(tenant)
        .bind(slug)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.map(retired_row))
    }

    async fn list_retired_slugs(
        &self,
        tenant: TenantId,
        page: PageRequest,
    ) -> Result<Page<RetiredSlug>> {
        let limit = page.limit();
        let after = page.cursor.map(|c| c.0);
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // `retired_app_slugs_app_idx` (tenant_id, slug) gives the order.
        let rows: Vec<(String, Option<String>, Option<Uuid>)> = sqlx::query_as(
            "select r.slug, r.app_name, t.node_id from retired_app_slugs r \
             left join apps t on t.tenant_id = r.tenant_id and t.node_id = r.moved_to_app_node_id \
             where r.tenant_id = $1 and r.kind = 'app' and ($2::text is null or r.slug > $2) \
             and not exists (select 1 from apps a where a.tenant_id = $1 and a.slug = r.slug) \
             order by r.slug limit $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(i64::from(limit) + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut items: Vec<RetiredSlug> = rows.into_iter().map(retired_row).collect();
        let more = items.len() > limit as usize;
        items.truncate(limit as usize);
        let next_cursor = if more {
            items.last().map(|r| Cursor(r.slug.clone()))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn set_moved_from(
        &self,
        ctx: &Context,
        target: NodeId,
        change: &MovedChange,
        _audit: &dyn crate::audit::AuditLog,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Vec<String>> {
        let tenant = ctx.tenant;
        let by = ctx.actor.actor.id.0;
        let (add, remove) = change.checked()?;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The target's row is locked: a purge of the target (which clears its pages) and other
        // changes of its pages wait.
        let exists: Option<i32> = sqlx::query_scalar(
            "select 1 from apps where tenant_id = $1 and node_id = $2 for update",
        )
        .bind(tenant)
        .bind(target)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            return Err(Error::not_found("app"));
        }
        // Locked in slug order, so two requests never wait for each other's rows (Kimi review
        // of ADDR-1, finding 3); the hint names the caller's index.
        let mut new = 0usize;
        for s in &add {
            // A link to an app that is gone counts as none (a purge by the previous release
            // leaves it; Kimi re-check 5 of ADDR-1).
            let row: Option<Option<Uuid>> = sqlx::query_scalar(
                "select case when exists (select 1 from apps t where t.tenant_id = $1 \
                     and t.node_id = r.moved_to_app_node_id) then r.moved_to_app_node_id end \
                 from retired_app_slugs r \
                 where r.tenant_id = $1 and r.kind = 'app' and r.slug = $2 \
                 and not exists (select 1 from apps a where a.tenant_id = $1 and a.slug = r.slug) \
                 for update of r",
            )
            .bind(tenant)
            .bind(s)
            .fetch_optional(&mut *tx)
            .await?;
            match row {
                None => return Err(not_a_former_address(change.add_index(s))),
                Some(Some(m)) if m != target.0 => return Err(moved_elsewhere(s)),
                Some(Some(_)) => {}
                Some(None) => new += 1,
            }
        }
        let kept: i64 = sqlx::query_scalar(
            "select count(*) from retired_app_slugs where tenant_id = $1 and kind = 'app' \
             and moved_to_app_node_id = $2 and not (slug = any ($3))",
        )
        .bind(tenant)
        .bind(target)
        .bind(&remove)
        .fetch_one(&mut *tx)
        .await?;
        if kept.max(0) as usize + new > MAX_MOVED_FROM {
            return Err(too_many_moved());
        }
        sqlx::query(
            "update retired_app_slugs set moved_to_app_node_id = null, moved_at = null, \
             moved_by = null where tenant_id = $1 and kind = 'app' \
             and moved_to_app_node_id = $2 and slug = any ($3)",
        )
        .bind(tenant)
        .bind(target)
        .bind(&remove)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update retired_app_slugs set moved_to_app_node_id = $2, moved_at = $4, moved_by = $5 \
             where tenant_id = $1 and kind = 'app' and slug = any ($3) \
             and (moved_to_app_node_id is null or not exists (select 1 from apps t \
                 where t.tenant_id = $1 and t.node_id = retired_app_slugs.moved_to_app_node_id)) \
             and not exists (select 1 from apps a where a.tenant_id = $1 \
                 and a.slug = retired_app_slugs.slug)",
        )
        .bind(tenant)
        .bind(target)
        .bind(&add)
        .bind(crate::now())
        .bind(by)
        .execute(&mut *tx)
        .await?;
        let list: Vec<String> = sqlx::query_scalar(
            "select slug from retired_app_slugs where tenant_id = $1 and kind = 'app' \
             and moved_to_app_node_id = $2 order by slug",
        )
        .bind(tenant)
        .bind(target)
        .fetch_all(&mut *tx)
        .await?;
        crate::audit::postgres::record_in(&mut tx, ctx, entry).await?;
        crate::gateway_invalidations::postgres::record_in(
            &mut tx,
            &crate::gateway_invalidations::NewInvalidation::moved_changed(tenant),
        )
        .await?;
        tx.commit().await?;
        Ok(list)
    }

    async fn get_app(&self, tenant: TenantId, node: NodeId) -> Result<Option<AppRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {APP_COLUMNS} from apps where tenant_id = $1 and node_id = $2"
        )))
        .bind(tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(app_row).transpose()
    }

    async fn count_apps(&self, tenant: TenantId) -> Result<u32> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let n: i64 = sqlx::query_scalar("select count(*) from apps where tenant_id = $1")
            .bind(tenant)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(n.max(0) as u32)
    }

    async fn list_app_ids(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "select node_id from apps where tenant_id = $1 \
             and ($2::uuid is null or node_id > $2) order by node_id limit $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ids.into_iter().map(NodeId).collect())
    }

    async fn live_job_apps(
        &self,
        after: Option<(TenantId, NodeId)>,
        limit: u32,
    ) -> Result<Vec<LiveJobs>> {
        let mut tx = begin_system(&self.pool).await?;
        sqlx::query("set local statement_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        // The partial index of migration 0053 has exactly these rows.
        let rows = sqlx::query(
            "select d.tenant_id, d.app_node_id, d.id \
             from app_deployments d \
             join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
                  and a.live_deployment_id = d.id \
             join nodes n on n.tenant_id = d.tenant_id and n.id = d.app_node_id \
                  and n.trashed_at is null \
             where d.environment = 'live' and d.state = 'live' and d.manifest ? 'jobs' \
               and d.manifest->'jobs' <> '{}'::jsonb \
               and ($1::uuid is null or (d.tenant_id, d.app_node_id) > ($1, $2)) \
             order by d.tenant_id, d.app_node_id limit $3",
        )
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(LiveJobs {
                    tenant_id: r.try_get("tenant_id")?,
                    app_id: r.try_get("app_node_id")?,
                    deployment_id: r.try_get("id")?,
                })
            })
            .collect()
    }

    async fn always_on_apps(
        &self,
        after: Option<(TenantId, NodeId)>,
        limit: u32,
    ) -> Result<Vec<AlwaysOn>> {
        let mut tx = begin_system(&self.pool).await?;
        sqlx::query("set local statement_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        let sql = always_on_apps_sql(after.is_some());
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(i64::from(limit));
        if let Some((tenant, app)) = after {
            q = q.bind(tenant).bind(app);
        }
        let rows = q.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(AlwaysOn {
                    tenant_id: r.try_get("tenant_id")?,
                    app_id: r.try_get("app_node_id")?,
                    deployment_id: r.try_get("id")?,
                })
            })
            .collect()
    }

    fn set_always_on(&self, plans: Option<crate::apps::keeper::PlanAllows>) {
        self.always_on
            .store(plans.is_some(), std::sync::atomic::Ordering::SeqCst);
    }

    async fn always_on_places(&self, tenant: TenantId) -> Result<Option<AlwaysOnPlaces>> {
        if !self.always_on() {
            return Ok(None);
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let places = always_on_places_in(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(Some(places))
    }

    async fn always_on_standing(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        default_limit: u32,
    ) -> Result<Option<AlwaysOnStanding>> {
        if !self.always_on() {
            return Ok(None);
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let places = always_on_places_in(&mut tx, tenant).await?;
        // A look, not a count under the lock: nothing is decided by it.
        let row = sqlx::query(
            "select coalesce(max_sandboxes, $4)::bigint as max, \
             (select count(*) from sandbox_slots s where s.tenant_id = $1 \
              and (s.active_until > now() or (s.pending_id is not null and s.lease_until > now())) \
              and not (s.environment = 'live' and exists (select 1 from app_deployments d \
               where d.tenant_id = $1 and d.id = s.deployment_id and d.app_node_id = $3))) as others, \
             (select count(*) from sandbox_slots s join app_deployments d on d.tenant_id = $1 \
               and d.id = s.deployment_id and d.app_node_id = $3 and d.id <> $2 \
              where s.tenant_id = $1 and s.environment = 'live' and (s.active_until > now() \
               or (s.pending_id is not null and s.lease_until > now()))) as old, \
             exists (select 1 from sandbox_slots s where s.tenant_id = $1 and s.deployment_id = $2 \
              and s.environment = 'live' and (s.active_until > now() \
               or (s.pending_id is not null and s.lease_until > now()))) as up, \
             r.restart_count, \
             (extract(epoch from now() - r.restarted_at) * 1000)::bigint as since_ms \
             from tenants t left join sandbox_slots r on r.tenant_id = t.id \
              and r.deployment_id = $2 and r.environment = 'live' where t.id = $1",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(app)
        .bind(i64::from(default_limit))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("tenant"))?;
        tx.commit().await?;
        let count: Option<i32> = row.try_get("restart_count")?;
        let since_ms: Option<i64> = row.try_get("since_ms")?;
        let old = usize::try_from(row.try_get::<i64, _>("old")?).unwrap_or(0);
        let others = row.try_get::<i64, _>("others")?
            + crate::apps::limits::old_versions_that_count(old) as i64;
        Ok(Some(AlwaysOnStanding {
            allowed: places.allowed,
            kept: places.kept().contains(&app),
            up: row.try_get("up")?,
            full: others >= row.try_get::<i64, _>("max")?,
            last_restart: since_ms.map(|ms| {
                (
                    count.and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
                    std::time::Duration::from_millis(u64::try_from(ms).unwrap_or(0)),
                )
            }),
        }))
    }

    async fn update_settings(
        &self,
        ctx: &Context,
        node: NodeId,
        expected: &AppSettings,
        settings: &AppSettings,
        data: Value,
    ) -> Result<Option<(AppRow, ChangeInfo)>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // Lock the row and compare: a write based on an old copy writes nothing.
        let current: Value = sqlx::query_scalar(
            "select settings from apps where tenant_id = $1 and node_id = $2 for update",
        )
        .bind(ctx.tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("app"))?;
        if AppSettings::from_stored(&current) != *expected {
            tx.rollback().await?;
            return Ok(None);
        }
        let stored = serde_json::to_value(settings)
            .map_err(|e| Error::Internal(format!("settings: {e}")))?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update apps set settings = $3, access = $4, updated_at = now() \
             where tenant_id = $1 and node_id = $2 returning {APP_COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(node)
        .bind(&stored)
        .bind(settings.access.as_str())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("app"))?;
        let row = app_row(&row)?;
        let e = append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(node),
                revision: None,
                event: EventType::AppSettingsChanged,
                data,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Some((
            row,
            ChangeInfo {
                seq: Some(e.seq),
                actor: ctx.actor,
                at: e.at,
            },
        )))
    }

    async fn remove_app(&self, tenant: TenantId, node: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        for stmt in [
            // The proof that this app was purged (backlog T-301), only for an app that may have
            // images: before its rows go, and not again when the purge is delivered twice.
            "insert into app_image_purge_tombstones (tenant_id, app_node_id) \
             select a.tenant_id, a.node_id from apps a where a.tenant_id = $1 and a.node_id = $2 \
             and exists (select 1 from app_deployments d where d.tenant_id = $1 \
              and d.app_node_id = $2 \
              and (d.image_digest is not null or d.manifest->>'runtime' = 'node22')) \
             on conflict (tenant_id, app_node_id) do update set purged_at = now()",
            "update apps set live_deployment_id = null where tenant_id = $1 and node_id = $2",
            // An approval names its deployment (no cascade): it goes first, or a pending
            // approval of an agent would block the purge for ever (review W-2s, Kimi 2).
            "delete from app_approvals where tenant_id = $1 and app_node_id = $2",
            "delete from app_deployments where tenant_id = $1 and app_node_id = $2",
            "delete from apps where tenant_id = $1 and node_id = $2",
            "delete from app_purge_progress where tenant_id = $1 and app_node_id = $2",
            // The "moved" pages that linked to the app end (card ADDR-1).
            "update retired_app_slugs set moved_to_app_node_id = null, moved_at = null, \
             moved_by = null where tenant_id = $1 and kind = 'app' \
             and moved_to_app_node_id = $2",
        ] {
            sqlx::query(stmt)
                .bind(tenant)
                .bind(node)
                .execute(&mut *tx)
                .await?;
        }
        crate::gateway_invalidations::postgres::record_in(
            &mut tx,
            &crate::gateway_invalidations::NewInvalidation::app_changed(tenant, node),
        )
        .await?;
        crate::gateway_invalidations::postgres::record_in(
            &mut tx,
            &crate::gateway_invalidations::NewInvalidation::moved_changed(tenant),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn insert_deployment(&self, ctx: &Context, d: NewDeployment) -> Result<DeploymentRow> {
        self.insert_new(ctx, d, false)
            .await?
            .ok_or_else(|| Error::Internal("an unchecked insert was refused".into()))
    }

    async fn insert_deployment_of_source(
        &self,
        ctx: &Context,
        d: NewDeployment,
    ) -> Result<Option<DeploymentRow>> {
        self.insert_new(ctx, d, true).await
    }

    async fn mark_chunks(&self, tenant: TenantId, chunks: &[crate::blobs::Hash]) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        crate::blobs::postgres::mark_chunks(&mut tx, tenant, chunks).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn get_deployment(
        &self,
        tenant: TenantId,
        node: NodeId,
        id: Uuid,
    ) -> Result<Option<DeploymentRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {DEPLOYMENT_COLUMNS} from app_deployments \
             where tenant_id = $1 and app_node_id = $2 and id = $3"
        )))
        .bind(tenant)
        .bind(node)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(deployment_row).transpose()
    }

    async fn previous_release(&self, dep: &DeploymentRow) -> Result<Option<Uuid>> {
        let mut tx = begin_tenant(&self.pool, dep.tenant_id).await?;
        let previous: Option<Option<Uuid>> = sqlx::query_scalar(
            "select (data->>'previous_deployment_id')::uuid from journal
             where tenant_id=$1 and node_id=$2 and type='app.deployed'
               and data->>'deployment_id'=$3 order by seq desc limit 1",
        )
        .bind(dep.tenant_id)
        .bind(dep.app_node_id)
        .bind(dep.id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(previous.flatten())
    }

    async fn list_deployments(
        &self,
        tenant: TenantId,
        node: NodeId,
        environment: Option<Environment>,
        page: PageRequest,
    ) -> Result<Page<DeploymentRow>> {
        let after = page
            .cursor
            .as_ref()
            .map(decode_deployment_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {DEPLOYMENT_COLUMNS} from app_deployments \
             where tenant_id = $1 and app_node_id = $2 \
             and ($3::text is null or environment::text = $3) \
             and ($4::timestamptz is null or (created_at, id) < ($4, $5)) \
             order by created_at desc, id desc limit $6"
        )))
        .bind(tenant)
        .bind(node)
        .bind(environment.map(Environment::as_str))
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let items = rows
            .iter()
            .map(deployment_row)
            .collect::<Result<Vec<_>>>()?;
        Ok(page_of(items, limit))
    }

    async fn list_open_previews(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
        ready_only: bool,
        page: PageRequest,
    ) -> Result<Page<DeploymentRow>> {
        let after = page
            .cursor
            .as_ref()
            .map(decode_deployment_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        // A range scan of `app_deployments_open_previews_idx` (migration 0024). Two statements,
        // so the cursor is always an index bound (as `app_deployment_ids_after`).
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let sql = open_previews_sql(after.is_some());
        let query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(tenant)
            .bind(node)
            .bind(now)
            .bind(ready_only)
            .bind(limit as i64 + 1);
        let query = match after {
            Some((at, id)) => query.bind(at).bind(id),
            None => query,
        };
        let rows = query.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let items = rows
            .iter()
            .map(deployment_row)
            .collect::<Result<Vec<_>>>()?;
        Ok(page_of(items, limit))
    }

    async fn open_preview_secrets(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
        page: PageRequest,
    ) -> Result<Page<Option<Value>>> {
        let after = page
            .cursor
            .as_ref()
            .map(decode_deployment_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        // The statement of `list_open_previews` (the same index range), with three columns.
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let sql = open_previews_sql_of(
            "created_at, id, manifest -> 'secrets' as secrets",
            after.is_some(),
        );
        let query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(tenant)
            .bind(node)
            .bind(now)
            .bind(false)
            .bind(limit as i64 + 1);
        let query = match after {
            Some((at, id)) => query.bind(at).bind(id),
            None => query,
        };
        let rows = query.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        let mut next_cursor = None;
        for (i, r) in rows.iter().enumerate() {
            if i == limit {
                break;
            }
            let at: OffsetDateTime = r.try_get("created_at")?;
            let id: Uuid = r.try_get("id")?;
            let secrets: Option<Value> = r.try_get("secrets")?;
            items.push(secrets.filter(|v| !v.is_null()));
            if rows.len() > limit && i + 1 == limit {
                next_cursor = Some(open_preview_cursor(at, id));
            }
        }
        Ok(Page { items, next_cursor })
    }

    async fn set_deployment_state(
        &self,
        tenant: TenantId,
        id: Uuid,
        state: DeploymentState,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let app: Option<NodeId> = sqlx::query_scalar(
            "update app_deployments set state = $3::text::app_deployment_state \
             where tenant_id = $1 and id = $2 returning app_node_id",
        )
        .bind(tenant)
        .bind(id)
        .bind(state.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(app) = app {
            crate::gateway_invalidations::postgres::record_in(
                &mut tx,
                &crate::gateway_invalidations::NewInvalidation::app_changed(tenant, app),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(app.is_some())
    }

    async fn update_stages(&self, tenant: TenantId, id: Uuid, stages: &Value) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_deployments set state = 'running', stages = $3 \
             where tenant_id = $1 and id = $2 and state in ('pending', 'running')",
        )
        .bind(tenant)
        .bind(id)
        .bind(stages)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn set_image_digest(&self, tenant: TenantId, id: Uuid, digest: &str) -> Result<bool> {
        super::check_image_digest(digest)?;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_deployments set image_digest = $3 where tenant_id = $1 and id = $2 \
             and state in ('pending', 'running') and image_digest is null",
        )
        .bind(tenant)
        .bind(id)
        .bind(digest)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn sandbox_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
    ) -> Result<Option<SandboxSlot>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let slot = read_slot(&mut tx, tenant, deployment, environment).await?;
        tx.commit().await?;
        Ok(slot)
    }

    async fn claim_sandbox_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        claim: SlotClaim,
    ) -> Result<Option<SandboxSlot>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The conflicting row is locked also when the condition fails, so the read below sees
        // the slot that won.
        let won = write_claim(&mut tx, tenant, deployment, environment, &claim, None).await?;
        let lost = if won {
            None
        } else {
            read_slot(&mut tx, tenant, deployment, environment).await?
        };
        tx.commit().await?;
        Ok(if won {
            None
        } else {
            // The row exists (the insert conflicted); a slot removed in between reads as free.
            Some(lost.unwrap_or(SandboxSlot {
                instance: None,
                pending: None,
                lease_live: false,
                secrets_rev: None,
                retired: Vec::new(),
                activity: None,
            }))
        })
    }

    async fn claim_sandbox_slot_within(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        claim: SlotClaim,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<SlotClaimed> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // Under the workspace's lock, as an admission (card LIM-1): the count, then the claim,
        // in one transaction, so no write comes between the two (Kimi review of LIM-1, run 24,
        // finding 1).
        let at = lock_workspace_limit(&mut tx, "sandboxes", tenant).await?;
        let (found, limit, others, own) = sandbox_count(
            &mut tx,
            tenant,
            deployment,
            environment,
            default_limit,
            at,
            self.always_on(),
        )
        .await?;
        if !found {
            tx.rollback().await?;
            return Err(Error::not_found("deployment"));
        }
        let until = at + time::Duration::try_from(active_for).unwrap_or(time::Duration::ZERO);
        let won = write_claim(
            &mut tx,
            tenant,
            deployment,
            environment,
            &claim,
            Some((at, until)),
        )
        .await?;
        if !won {
            // A claim that loses takes no place: the slot as it is.
            let lost = read_slot(&mut tx, tenant, deployment, environment).await?;
            tx.commit().await?;
            return Ok(SlotClaimed::Lost(lost.unwrap_or(SandboxSlot {
                instance: None,
                pending: None,
                lease_live: false,
                secrets_rev: None,
                retired: Vec::new(),
                activity: None,
            })));
        }
        // A slot that counts already takes no new place (also over a lowered limit). At the
        // limit, the claim is undone with the transaction.
        if !own && others >= i64::from(limit) {
            tx.rollback().await?;
            return Ok(SlotClaimed::Full { limit });
        }
        tx.commit().await?;
        Ok(SlotClaimed::Claimed)
    }

    async fn end_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
        instance: Option<Uuid>,
        secrets_rev: Option<i64>,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update sandbox_slots set instance_id = $5, pending_id = null, lease_token = null, \
             lease_until = null, secrets_rev = case when $5::uuid is null then null else $6 end, \
             active_until = case when $5::uuid is null then null else active_until end, \
             updated_at = now() \
             where tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment and lease_token = $4",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(token)
        .bind(instance)
        .bind(secrets_rev)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn renew_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update sandbox_slots set \
             lease_until = clock_timestamp() + make_interval(secs => $5), updated_at = now() \
             where tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment and lease_token = $4 \
             and lease_until > clock_timestamp()",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(token)
        .bind(lease.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn abandon_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update sandbox_slots set lease_until = null, updated_at = now() \
             where tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment and lease_token = $4",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(token)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn put_sandbox_instance(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        secrets_rev: Option<i64>,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "insert into sandbox_slots (tenant_id, deployment_id, environment, instance_id, \
             secrets_rev) values ($1, $2, $3::text::app_environment, $4, $5) \
             on conflict (tenant_id, deployment_id, environment) do update set \
             instance_id = excluded.instance_id, pending_id = null, lease_token = null, \
             lease_until = null, secrets_rev = excluded.secrets_rev, updated_at = now()",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(instance)
        .bind(secrets_rev)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn clear_sandbox_instance(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update sandbox_slots set instance_id = null, secrets_rev = null, active_until = null, \
             updated_at = now() \
             where tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment and instance_id = $4",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(instance)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn retired_sandbox_slots(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<RetiredSandboxSlot>> {
        let mut tx = begin_system(&self.pool).await?;
        sqlx::query("set local statement_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        let sql = retired_sandbox_slots_sql(after.is_some());
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(now)
            .bind(i64::from(limit));
        if let Some((tenant, deployment)) = after {
            q = q.bind(tenant).bind(deployment);
        }
        let rows = q.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                let env: String = r.try_get("environment")?;
                Ok(RetiredSandboxSlot {
                    tenant_id: r.try_get("tenant_id")?,
                    app_node_id: r.try_get("app_node_id")?,
                    deployment_id: r.try_get("deployment_id")?,
                    environment: Environment::parse(&env)
                        .ok_or_else(|| Error::Internal(format!("unknown environment {env}")))?,
                    instance_id: r.try_get("instance_id")?,
                    pending: r.try_get("pending")?,
                    secrets_rev: r.try_get("secrets_rev")?,
                })
            })
            .collect()
    }

    async fn standing(&self, tenant: TenantId, app: NodeId) -> Result<AppStanding> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(
            "select n.trashed_at is not null as trashed, t.state::text as state, t.state_reason \
             from nodes n left join typed_nodes t \
              on t.tenant_id = n.tenant_id and t.node_id = n.id \
             where n.tenant_id = $1 and n.id = $2",
        )
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(AppStanding {
                trashed: true,
                state: None,
            });
        };
        let state: Option<String> = row.try_get("state")?;
        let reason: Option<String> = row.try_get("state_reason")?;
        Ok(AppStanding {
            trashed: row.try_get("trashed")?,
            state: match state {
                Some(s) => Some((crate::providers::store::parse_state(&s)?, reason)),
                None => None,
            },
        })
    }

    async fn app_sandboxes(&self, tenant: TenantId, app: NodeId) -> Result<Vec<AppSandbox>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(
            "select d.id, coalesce(s.environment, d.environment)::text as environment, \
             s.instance_id, s.pending_id, false as release_start, \
             coalesce(s.pending_id is not null and s.lease_until > now(), false) as lease_live \
             from app_deployments d \
             join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
             left join sandbox_slots s on s.tenant_id = d.tenant_id and s.deployment_id = d.id \
             where d.tenant_id = $1 and d.app_node_id = $2 \
             and (s.instance_id is not null or s.pending_id is not null \
              or (d.manifest->>'runtime' <> 'static' \
               and (d.id = a.live_deployment_id or (d.environment = 'preview' \
                and d.state in ('pending', 'running', 'ready'))))) \
             union all \
             select r.deployment_id, 'live', null, null, true, \
             r.expires_at + make_interval(secs => $3) > now() \
             from app_release_starts r where r.tenant_id = $1 and r.app_node_id = $2 \
             and not exists (select 1 from app_deployments d \
              where d.tenant_id = r.tenant_id and d.id = r.deployment_id) \
             order by 1",
        )
        .bind(tenant)
        .bind(app)
        .bind(crate::apps::sandboxes::SLOT_LEASE.as_secs_f64())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                let env: String = r.try_get("environment")?;
                Ok(AppSandbox {
                    deployment_id: r.try_get("id")?,
                    environment: Environment::parse(&env)
                        .ok_or_else(|| Error::Internal(format!("unknown environment {env}")))?,
                    instance: r.try_get("instance_id")?,
                    pending: r.try_get("pending_id")?,
                    lease_live: r.try_get("lease_live")?,
                    release_start: r.try_get("release_start")?,
                })
            })
            .collect()
    }

    async fn admit_sandbox_restart(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        ended: Uuid,
        crash: bool,
        policy: RestartPolicy,
    ) -> Result<bool> {
        // Read first, without a lock (most requests of a backoff end here), then a compare and
        // set on what was read: of two replicas one records the restart, the other reads again
        // and finds its instance recorded.
        for _ in 0..3 {
            let mut tx = begin_tenant(&self.pool, tenant).await?;
            let row = sqlx::query(
                "select instance_id, restart_count, restarted_at, restarted_instance, \
                 (extract(epoch from now() - restarted_at) * 1000)::bigint as since_ms \
                 from sandbox_slots where tenant_id = $1 and deployment_id = $2 \
                 and environment = $3::text::app_environment",
            )
            .bind(tenant)
            .bind(deployment)
            .bind(environment.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else {
                tx.commit().await?;
                return Ok(true);
            };
            let instance: Option<Uuid> = row.try_get("instance_id")?;
            let replaced: Option<Uuid> = row.try_get("restarted_instance")?;
            if instance != Some(ended) || replaced == Some(ended) {
                tx.commit().await?;
                return Ok(true);
            }
            let count: i32 = row.try_get("restart_count")?;
            let at: Option<OffsetDateTime> = row.try_get("restarted_at")?;
            let since_ms: Option<i64> = row.try_get("since_ms")?;
            let last = since_ms.map(|ms| {
                (
                    u32::try_from(count).unwrap_or(0),
                    std::time::Duration::from_millis(u64::try_from(ms).unwrap_or(0)),
                )
            });
            let Some(next) = policy.step(last, crash) else {
                tx.commit().await?;
                return Ok(false);
            };
            let done = sqlx::query(
                "update sandbox_slots set restart_count = $5, restarted_at = now(), \
                 restarted_instance = $4, \
                 crashed_instance = case when $6 then $4 else crashed_instance end, \
                 crashed_at = case when $6 then now() else crashed_at end, updated_at = now() \
                 where tenant_id = $1 and deployment_id = $2 \
                 and environment = $3::text::app_environment and instance_id = $4 \
                 and restart_count = $7 and restarted_at is not distinct from $8",
            )
            .bind(tenant)
            .bind(deployment)
            .bind(environment.as_str())
            .bind(ended)
            .bind(i32::try_from(next).unwrap_or(i32::MAX))
            .bind(crash)
            .bind(count)
            .bind(at)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            if done.rows_affected() == 1 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn last_sandbox_crash(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
    ) -> Result<Option<(Uuid, OffsetDateTime)>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row: Option<(Uuid, OffsetDateTime)> = sqlx::query_as(
            "select crashed_instance, crashed_at from sandbox_slots \
             where tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment \
             and crashed_instance is not null and crashed_at is not null",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn admit_sandbox(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<Admission> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // Admissions of one tenant take turns until the end of the transaction, so two replicas
        // never both count the same free place (card LIM-1). The wait is bounded, and every
        // time below is read after it (`clock_timestamp()`, not the transaction's `now()`), so
        // a long wait never writes a time that ran out already (Kimi re-check of LIM-1).
        let at = lock_workspace_limit(&mut tx, "sandboxes", tenant).await?;
        let (found, limit, others, own) = sandbox_count(
            &mut tx,
            tenant,
            deployment,
            environment,
            default_limit,
            at,
            self.always_on(),
        )
        .await?;
        if !found {
            tx.commit().await?;
            return Err(Error::not_found("deployment"));
        }
        // A slot that counts already takes no new place (also over a lowered limit).
        if !own && others >= i64::from(limit) {
            tx.commit().await?;
            return Ok(Admission::Full { limit });
        }
        let done = sqlx::query(
            "insert into sandbox_slots (tenant_id, deployment_id, environment, active_until) \
             select $1, $2, $3::text::app_environment, \
             $5 + make_interval(secs => $4) \
             where exists (select 1 from app_deployments where tenant_id = $1 and id = $2) \
             on conflict (tenant_id, deployment_id, environment) do update set \
             active_until = greatest(coalesce(sandbox_slots.active_until, excluded.active_until), \
             excluded.active_until), updated_at = now()",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(active_for.as_secs_f64())
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if done.rows_affected() != 1 {
            return Err(Error::not_found("deployment"));
        }
        Ok(Admission::Admitted)
    }

    async fn mark_sandbox_active(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<Option<Admission>> {
        // Its time still runs: no lock of the workspace and no count. The clearing of ended times
        // in `sandbox_count` and this update wait for each other on the row, so a time that an
        // admission no longer counted is not moved on here.
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let held = sqlx::query(
            "update sandbox_slots set active_until = greatest(active_until, \
             now() + make_interval(secs => $4)), updated_at = now() \
             where active_until > now() and tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment and instance_id = $5",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(active_for.as_secs_f64())
        .bind(instance)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        let named: bool = held
            || sqlx::query_scalar(
                "select exists (select 1 from sandbox_slots where tenant_id = $1 \
                 and deployment_id = $2 and environment = $3::text::app_environment \
                 and instance_id = $4)",
            )
            .bind(tenant)
            .bind(deployment)
            .bind(environment.as_str())
            .bind(instance)
            .fetch_one(&mut *tx)
            .await?;
        // Committed before the wait below: a row lock held here could block the admission that
        // holds the workspace's lock.
        tx.commit().await?;
        if held {
            return Ok(Some(Admission::Admitted));
        }
        if !named {
            return Ok(None);
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let at = lock_workspace_limit(&mut tx, "sandboxes", tenant).await?;
        let (_, limit, others, own) = sandbox_count(
            &mut tx,
            tenant,
            deployment,
            environment,
            default_limit,
            at,
            self.always_on(),
        )
        .await?;
        if !own && others >= i64::from(limit) {
            tx.commit().await?;
            return Ok(Some(Admission::Full { limit }));
        }
        let done = sqlx::query(
            "update sandbox_slots set active_until = greatest(coalesce(active_until, \
             $6::timestamptz), $6::timestamptz + make_interval(secs => $4)), updated_at = now() \
             where tenant_id = $1 and deployment_id = $2 and instance_id = $5 \
             and environment = $3::text::app_environment",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(active_for.as_secs_f64())
        .bind(instance)
        .bind(at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok((done == 1).then_some(Admission::Admitted))
    }

    async fn mark_sandbox_idle(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        seen: i64,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update sandbox_slots set active_until = null, updated_at = now() \
             where tenant_id = $1 and deployment_id = $2 \
             and environment = $3::text::app_environment and instance_id = $4 \
             and (extract(epoch from active_until) * 1000000)::bigint = $5",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(environment.as_str())
        .bind(instance)
        .bind(seen)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn claim_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
        lease: std::time::Duration,
        default_limit: u32,
    ) -> Result<Admission> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // Claims of one tenant take turns until the end of the transaction (card LIM-1); the
        // times below are read after the wait.
        let at = lock_workspace_limit(&mut tx, "builds", tenant).await?;
        // Leases that ran out (a crashed replica) go, so the count reads live slots only.
        sqlx::query(
            "delete from build_slots where tenant_id = $1 and lease_until <= $3 \
             and deployment_id <> $2",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        let (found, limit, others, own_held): (bool, i64, i64, bool) = sqlx::query_as(
            "select exists (select 1 from app_deployments where tenant_id = $1 and id = $2), \
             coalesce((select max_builds from tenants where id = $1), $4)::bigint, \
             (select count(*) from build_slots where tenant_id = $1 and deployment_id <> $2 \
              and lease_until > $5), \
             exists (select 1 from build_slots where tenant_id = $1 and deployment_id = $2 \
              and lease_token <> $3 and lease_until > $5)",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(token)
        .bind(i64::from(default_limit))
        .bind(at)
        .fetch_one(&mut *tx)
        .await?;
        if !found {
            tx.commit().await?;
            return Err(Error::not_found("deployment"));
        }
        let limit = u32::try_from(limit).unwrap_or(default_limit);
        if own_held || others >= i64::from(limit) {
            tx.commit().await?;
            return Ok(Admission::Full { limit });
        }
        let done = sqlx::query(
            "insert into build_slots (tenant_id, deployment_id, lease_token, lease_until) \
             select $1, $2, $3, $5 + make_interval(secs => $4) \
             where exists (select 1 from app_deployments where tenant_id = $1 and id = $2) \
             on conflict (tenant_id, deployment_id) do update set \
             lease_token = excluded.lease_token, lease_until = excluded.lease_until",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(token)
        .bind(lease.as_secs_f64())
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if done.rows_affected() != 1 {
            return Err(Error::not_found("deployment"));
        }
        Ok(Admission::Admitted)
    }

    async fn renew_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update build_slots set lease_until = clock_timestamp() + make_interval(secs => $4) \
             where tenant_id = $1 and deployment_id = $2 and lease_token = $3 \
             and lease_until > clock_timestamp()",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(token)
        .bind(lease.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn release_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "delete from build_slots where tenant_id = $1 and deployment_id = $2 \
             and lease_token = $3",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(token)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn finish_preview(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        check: Option<&Value>,
    ) -> Result<DeploymentState> {
        let tenant = ctx.tenant;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let me = sqlx::query(
            "select app_node_id, draft, created_at from app_deployments where tenant_id = $1 \
             and id = $2 and environment = 'preview' and state in ('pending', 'running') \
             for update",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("deployment"))?;
        let app: NodeId = me.try_get("app_node_id")?;
        let draft: Option<String> = me.try_get("draft")?;
        let created: OffsetDateTime = me.try_get("created_at")?;
        // The app row orders the finishes of one app (two previews of one draft).
        sqlx::query("select 1 from apps where tenant_id = $1 and node_id = $2 for update")
            .bind(tenant)
            .bind(app)
            .execute(&mut *tx)
            .await?;
        let mut state = DeploymentState::Ready;
        if let Some(draft) = &draft {
            let newer: bool = sqlx::query_scalar(
                "select exists (select 1 from app_deployments where tenant_id = $1 \
                 and app_node_id = $2 and environment = 'preview' and state = 'ready' \
                 and draft = $3 and id <> $4 and (created_at, id) > ($5, $4))",
            )
            .bind(tenant)
            .bind(app)
            .bind(draft)
            .bind(id)
            .bind(created)
            .fetch_one(&mut *tx)
            .await?;
            if newer {
                state = DeploymentState::Superseded;
            }
            sqlx::query(
                "update app_deployments set state = 'superseded' where tenant_id = $1 \
                 and app_node_id = $2 and environment = 'preview' and state = 'ready' \
                 and draft = $3 and id <> $4 and (created_at, id) < ($5, $4)",
            )
            .bind(tenant)
            .bind(app)
            .bind(draft)
            .bind(id)
            .bind(created)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "update app_deployments set state = $3::text::app_deployment_state, stages = $4, \
             check_result = $5 where tenant_id = $1 and id = $2",
        )
        .bind(tenant)
        .bind(id)
        .bind(state.as_str())
        .bind(stages)
        .bind(check)
        .execute(&mut *tx)
        .await?;
        if state == DeploymentState::Ready {
            append_all(
                &mut tx,
                ctx,
                app,
                vec![(EventType::AppDeployed, preview_deployed_data(id))],
                crate::now(),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(state)
    }

    async fn fail_deployment(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        check: Option<&Value>,
        stage: &str,
        reason: &str,
    ) -> Result<()> {
        let tenant = ctx.tenant;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(
            "update app_deployments set state = 'failed', stages = $3, check_result = $4 \
             where state in ('pending', 'running') and tenant_id = $1 and id = $2 \
             returning app_node_id, environment::text as env",
        )
        .bind(tenant)
        .bind(id)
        .bind(stages)
        .bind(check)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("deployment"))?;
        let app: NodeId = row.try_get("app_node_id")?;
        let env: String = row.try_get("env")?;
        let env = Environment::parse(&env).unwrap_or(Environment::Preview);
        append_all(
            &mut tx,
            ctx,
            app,
            vec![(
                EventType::AppDeploymentFailed,
                deployment_failed_data(id, env, stage, reason),
            )],
            crate::now(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn release_with_locks(
        &self,
        ctx: &Context,
        d: NewDeployment,
        r: Release,
        fence: Option<RunFence>,
        locks: crate::databases::migrations::RollbackLocks,
    ) -> Result<Released> {
        if !d.is_release() {
            return Err(Error::Internal(
                "release() of a deployment that is not live".into(),
            ));
        }
        let counted = crate::apps::keeper::asks_always_on(d.manifest.as_ref());
        let released = async move {
            let tenant = ctx.tenant;
            let mut tx = match locks.transaction {
                Some(held) => held,
                None => begin_tenant(&self.pool, tenant).await?,
            };
            // The limit of always-on apps: of two releases at the same time the second one counts the first
            // (card LR-5b). The order of the locks (card ALWAYSON2): the workspace's lock comes before every row.
            // So does each admission of a sandbox. Nobody waits for it with a row lock, so no circle can go
            // through it: with the app's row first, `finish_preview` (its deployment, then the app's row) and
            // the first slot of that deployment (the workspace's lock, then its deployment) could close one.
            // Only the migration locks of an automatic rollback, and the live switch, come earlier. Who
            // holds the workspace's lock never waits for these. A server without the setting counts too: it
            // refuses nothing, but a rollback there must not take the place that another server keeps.
            if counted {
                wait_for_locks(&mut tx, RELEASE_LOCK_WAIT).await?;
                sqlx::query("select pg_advisory_xact_lock($1)")
                    .bind(workspace_limit_key("sandboxes", tenant))
                    .execute(&mut *tx)
                    .await?;
            }
            let locked: Option<(Option<Uuid>, Value)> = sqlx::query_as(
                "select live_deployment_id, settings from apps \
             where tenant_id = $1 and node_id = $2 for update",
            )
            .bind(tenant)
            .bind(d.app_node_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((live, settings)) = locked else {
                return Err(Error::not_found("app"));
            };
            if live != r.expected_live {
                return Err(live_changed());
            }
            hold_fence_and_app(&mut tx, tenant, fence).await?;
            // The setting is read again under the app row's lock, which `update_settings` takes
            // too: a person who turned the automatic rollback off before this point wins (card
            // W-3c, Kimi finding 1).
            if r.rollback.is_some_and(|rb| rb.reason.is_automatic())
                && !AppSettings::from_stored(&settings).auto_rollback.enabled
            {
                return Err(auto_rollback_disabled());
            }
            // An automatic rollback goes through only while the watch of the live deployment still
            // watches and the tick that decided still holds its claim. The row stays locked until
            // the switch marks it, so another tick can neither resolve it nor take it meanwhile
            // (Kimi round 5).
            if let Some(rb) = r.rollback.filter(|rb| rb.reason.is_automatic()) {
                let held: Option<i32> = sqlx::query_scalar(
                    "select 1 from app_rollback_watches \
                 where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
                   and claim_token is not distinct from $3 \
                 for update",
                )
                .bind(tenant)
                .bind(live)
                .bind(rb.claim)
                .fetch_optional(&mut *tx)
                .await?;
                if held.is_none() {
                    return Err(auto_rollback_claim_lost());
                }
            }
            let mut waits_behind = false;
            if counted {
                wait_for_locks(&mut tx, RELEASE_WRITE_WAIT).await?;
                let places = always_on_places_in(&mut tx, tenant).await?;
                if self.always_on() {
                    places.admit_release(d.app_node_id, r.kind)?;
                }
                waits_behind = places.waits_behind(d.app_node_id);
            }
            let previous = match live {
                Some(p) => {
                    let v: Option<Option<Uuid>> = sqlx::query_scalar(
                        "select version_id from app_deployments where tenant_id = $1 and id = $2",
                    )
                    .bind(tenant)
                    .bind(p)
                    .fetch_optional(&mut *tx)
                    .await?;
                    Some((p, v.flatten().map(VersionId)))
                }
                None => None,
            };
            let now = release_time(&mut tx).await?;
            let (version, bytes) = release_version(ctx, &d, r.restored_from, now);
            insert_version(&mut tx, &version, &bytes).await?;
            let mut row = insert_row(&mut tx, ctx, &d, Some(version.id), now).await?;
            // The approval an agent's publish used (card W-3b).
            if let Some(approval) = r.approval_id {
                sqlx::query(
                    "update app_deployments set approval_id = $3 where tenant_id = $1 and id = $2",
                )
                .bind(tenant)
                .bind(d.id)
                .bind(approval)
                .execute(&mut *tx)
                .await?;
                row.approval_id = Some(approval);
            }
            if waits_behind {
                sqlx::query(
                    "update app_deployments set always_on_waits_since = coalesce((select \
                 always_on_waits_since from app_deployments where tenant_id = $1 and id = $3), $4) \
                 where tenant_id = $1 and id = $2",
                )
                .bind(tenant)
                .bind(d.id)
                .bind(live)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            let auto_rb = r.rollback.filter(|rb| rb.reason.is_automatic());
            let replaced_state = if auto_rb.is_some() {
                DeploymentState::RolledBack
            } else {
                DeploymentState::Superseded
            };
            switch_live(
                &mut tx,
                tenant,
                d.app_node_id,
                d.id,
                live,
                replaced_state,
                now,
            )
            .await?;
            // Update post-publish rollback watches atomically with the live switch (card W-3c).
            if let Some(rb) = auto_rb
                && let Some(old) = live
            {
                sqlx::query(
                    "update app_rollback_watches \
                 set state = 'rolled_back', resolved_at = $3, reason = $4, rolled_back_to_id = $5 \
                 where tenant_id = $1 and deployment_id = $2 and state = 'watching'",
                )
                .bind(tenant)
                .bind(old)
                .bind(now)
                .bind(rb.reason.as_str())
                .bind(d.id)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "update app_rollback_watches set state = 'superseded', resolved_at = $3 \
             where tenant_id = $1 and app_node_id = $2 and state = 'watching'",
            )
            .bind(tenant)
            .bind(d.app_node_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if r.kind == ReleaseKind::Publish
                && let Some(prev_id) = live
            {
                sqlx::query(
                    "insert into app_rollback_watches ( \
                     tenant_id, app_node_id, deployment_id, previous_deployment_id, \
                     published_at, watch_until, migrations_applied, state \
                 ) values ($1, $2, $3, $4, $5, $6, $7, 'watching')",
                )
                .bind(tenant)
                .bind(d.app_node_id)
                .bind(d.id)
                .bind(prev_id)
                .bind(now)
                .bind(now + ROLLBACK_WATCH_WINDOW)
                .bind(i32::try_from(r.migrations_applied).unwrap_or(i32::MAX))
                .execute(&mut *tx)
                .await?;
            }
            let entries = release_entries(&d, &version, previous, &r);
            let change = append_all(&mut tx, ctx, d.app_node_id, entries, now).await?;
            tx.commit().await?;
            Ok(Released {
                deployment: row,
                version,
                change,
            })
        };
        // Nothing is committed when a wait ends, so the answer is true for each of them.
        released
            .await
            .map_err(|e| if counted { lock_wait_ended(e) } else { e })
    }

    async fn lock_live_switch(
        &self,
        tenant: TenantId,
        app: NodeId,
        wait: std::time::Duration,
    ) -> Result<LiveSwitchLock> {
        // A transaction-level advisory lock, held by a transaction that stays open until the
        // guard drops (a dropped transaction rolls back and frees the lock). The transaction is
        // on the lock pool, not on the store pool, so a holder never waits for a store
        // connection that another holder keeps. `try` in a loop: a waiting switch holds no
        // connection. The whole acquisition (the connection and the lock) is inside `wait`.
        let key = live_switch_key(tenant, app);
        let deadline = tokio::time::Instant::now() + wait;
        let busy = crate::apps::deployments::live_switch_busy;
        loop {
            let mut tx = tokio::time::timeout_at(deadline, self.lock_pool().begin())
                .await
                .map_err(|_| busy())??;
            let got: bool = tokio::time::timeout_at(
                deadline,
                sqlx::query_scalar("select pg_try_advisory_xact_lock($1)")
                    .bind(key)
                    .fetch_one(&mut *tx),
            )
            .await
            .map_err(|_| busy())??;
            if got {
                return Ok(LiveSwitchLock::held(Box::new(tx)));
            }
            tokio::time::timeout_at(deadline, tx.rollback())
                .await
                .map_err(|_| busy())??;
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(busy());
            }
            tokio::time::sleep_until(deadline.min(now + std::time::Duration::from_millis(50)))
                .await;
        }
    }

    async fn insert_approval(&self, ctx: &Context, a: NewApproval) -> Result<ApprovalRow> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into app_approvals (tenant_id, id, app_node_id, deployment_id, changes, \
             bound_archive_hash, bound_manifest_hash, bound_bindings, requested_kind, \
             requested_by, requested_obo, expires_at) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             returning {APPROVAL_COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(a.id)
        .bind(a.app_node_id)
        .bind(a.deployment_id)
        .bind(&a.changes)
        .bind(a.bound_archive_hash.to_vec())
        .bind(a.bound_manifest_hash.to_vec())
        .bind(&a.bound_bindings)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(a.expires_at)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        approval_row(&row)
    }

    async fn request_app_approval(
        &self,
        ctx: &Context,
        a: NewApproval,
        max_pending: usize,
        at: OffsetDateTime,
    ) -> Result<(ApprovalRow, bool)> {
        let tenant = ctx.tenant;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // Requests of one app take turns until the end of the transaction (a hash clash of two
        // apps only serializes more).
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("app_approvals {tenant} {}", a.app_node_id))
            .execute(&mut *tx)
            .await?;
        // Before the look for an equal request: that one may have run out by the database's clock.
        refuse_reclaimed(&mut tx, tenant, a.deployment_id).await?;
        // At most `max_pending` rows; `changes` are compared as the use compares them.
        let same = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {APPROVAL_COLUMNS} from app_approvals where tenant_id = $1 \
             and app_node_id = $2 and deployment_id = $3 and status = 'pending' \
             and expires_at > $4 and requested_kind = $5 and requested_by = $6 \
             and requested_obo is not distinct from $7 and bound_archive_hash = $8 \
             and bound_manifest_hash = $9 and bound_bindings = $10 \
             order by id desc"
        )))
        .bind(tenant)
        .bind(a.app_node_id)
        .bind(a.deployment_id)
        .bind(at)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(a.bound_archive_hash.to_vec())
        .bind(a.bound_manifest_hash.to_vec())
        .bind(&a.bound_bindings)
        .fetch_all(&mut *tx)
        .await?;
        for row in &same {
            let row = approval_row(row)?;
            if crate::apps::approvals::same_changes(&row.changes, &a.changes) {
                tx.commit().await?;
                return Ok((row, false));
            }
        }
        let pending: i64 = sqlx::query_scalar(
            "select count(*) from app_approvals where tenant_id = $1 and app_node_id = $2 \
             and status = 'pending' and expires_at > $3",
        )
        .bind(tenant)
        .bind(a.app_node_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await?;
        if pending >= max_pending as i64 {
            return Err(crate::apps::approvals::too_many_pending());
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into app_approvals (tenant_id, id, app_node_id, deployment_id, changes, \
             bound_archive_hash, bound_manifest_hash, bound_bindings, requested_kind, \
             requested_by, requested_obo, expires_at, kept_until) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, \
              clock_timestamp() + make_interval(secs => $13)) \
             returning {APPROVAL_COLUMNS}"
        )))
        .bind(tenant)
        .bind(a.id)
        .bind(a.app_node_id)
        .bind(a.deployment_id)
        .bind(&a.changes)
        .bind(a.bound_archive_hash.to_vec())
        .bind(a.bound_manifest_hash.to_vec())
        .bind(&a.bound_bindings)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(a.expires_at)
        .bind((a.expires_at - at).as_seconds_f64())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((approval_row(&row)?, true))
    }

    async fn get_approval(
        &self,
        tenant: TenantId,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<ApprovalRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {APPROVAL_COLUMNS} from app_approvals \
             where tenant_id = $1 and app_node_id = $2 and id = $3"
        )))
        .bind(tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(approval_row).transpose()
    }

    async fn list_approvals(
        &self,
        tenant: TenantId,
        app: NodeId,
        q: ApprovalQuery,
        page: PageRequest,
        at: OffsetDateTime,
    ) -> Result<Page<ApprovalRow>> {
        let after = crate::apps::approvals::parse_cursor(&page)?;
        let limit = page.limit() as usize;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The status at `at`, as `approvals::status_at` reads it.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {APPROVAL_COLUMNS} from app_approvals where tenant_id = $1 \
             and app_node_id = $2 \
             and ($3::uuid is null or (requested_kind = 'agent' and requested_by = $3)) \
             and ($4::uuid is null or id < $4) \
             and ($5::text is null \
                  or ($5 in ('pending', 'approved') and status::text = $5 and expires_at > $6) \
                  or ($5 = 'expired' and (status = 'expired' \
                      or (status in ('pending', 'approved') and expires_at <= $6))) \
                  or ($5 in ('denied', 'used') and status::text = $5)) \
             order by id desc limit $7"
        )))
        .bind(tenant)
        .bind(app)
        .bind(q.requested_by.map(|p| p.0))
        .bind(after)
        .bind(q.status)
        .bind(at)
        .bind((limit + 1) as i64)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let items = rows.iter().map(approval_row).collect::<Result<Vec<_>>>()?;
        Ok(crate::apps::approvals::page_of(items, limit))
    }

    async fn decide_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        d: ApprovalDecision,
        at: OffsetDateTime,
    ) -> Result<crate::journal::Written<ApprovalRow>> {
        let user = ctx
            .actor
            .effective_user()
            .ok_or_else(Error::user_required)?;
        let tenant = ctx.tenant;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {APPROVAL_COLUMNS} from app_approvals where tenant_id = $1 \
             and app_node_id = $2 and id = $3 for update"
        )))
        .bind(tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(crate::apps::approvals::approval_not_found)?;
        let a = approval_row(&row)?;
        if crate::apps::approvals::status_at(&a, at) != "pending" {
            return Err(crate::apps::approvals::not_pending());
        }
        if d.approve {
            // The request may have run out by the database's clock, and a sweep gave its version up:
            // a yes would open it again.
            refuse_reclaimed(&mut tx, tenant, a.deployment_id).await?;
        }
        let a = crate::apps::approvals::decided(a, user, &d, at);
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_approvals set status = $3::text::approval_status, decided_by = $4, \
             decided_at = $5, comment = $6, telemetry_fields = $7, classes = $8, \
             expires_at = $9, trash_seq = $10, bound_manifest_hash = $11, \
             kept_until = clock_timestamp() + make_interval(secs => $12) \
             where tenant_id = $1 and id = $2 returning {APPROVAL_COLUMNS}"
        )))
        .bind(tenant)
        .bind(id)
        .bind(a.status.as_str())
        .bind(user.0)
        .bind(a.decided_at)
        .bind(a.comment.as_deref())
        .bind(&a.telemetry_fields)
        .bind(&a.classes)
        .bind(a.expires_at)
        .bind(a.trash_seq)
        .bind(a.bound_manifest_hash.to_vec())
        .bind((a.expires_at - at).as_seconds_f64())
        .fetch_one(&mut *tx)
        .await?;
        let a = approval_row(&row)?;
        let e = append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(app),
                revision: None,
                event: EventType::AppApprovalDecided,
                data: d.event,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(crate::journal::Written {
            value: a,
            change: ChangeInfo {
                seq: Some(e.seq),
                actor: e.actor,
                at: e.at,
            },
        })
    }

    async fn take_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        deployment: Uuid,
        at: OffsetDateTime,
    ) -> Result<Option<ApprovalRow>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // One statement: a second take of the same row waits for the first, then reads the row
        // again (`status` is `used` by then) and changes nothing.
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_approvals set status = 'used', used_at = $5 \
             where tenant_id = $1 and app_node_id = $2 and id = $3 and deployment_id = $4 \
             and status = 'approved' and used_at is null and expires_at > $5 \
             and requested_kind = $6 and requested_by = $7 \
             and requested_obo is not distinct from $8 \
             returning {APPROVAL_COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(app)
        .bind(id)
        .bind(deployment)
        .bind(at)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(approval_row).transpose()
    }

    async fn list_versions(
        &self,
        tenant: TenantId,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        let after = page
            .cursor
            .as_ref()
            .map(crate::blobs::logic::decode_version_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {VERSION_COLUMNS} from versions \
             where tenant_id = $1 and node_id = $2 and encoding = 'app_release_v1' \
             and ($3::principal_kind is null or actor_kind = $3) \
             and ($4::boolean is null or (label is not null) = $4) \
             and ($5::timestamptz is null or (created_at, id) < ($5, $6)) \
             order by created_at desc, id desc limit $7"
        )))
        .bind(tenant)
        .bind(node)
        .bind(filter.actor_kind)
        .bind(filter.labeled)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut items = rows
            .iter()
            .map(|r| version_row(tenant, node, r))
            .collect::<Result<Vec<_>>>()?;
        Ok(version_page(&mut items, limit))
    }

    async fn release_of(
        &self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Option<(Version, Uuid)>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {VERSION_COLUMNS}, (select d.id from app_deployments d \
             where d.tenant_id = v.tenant_id and d.version_id = v.id) as deployment_id \
             from versions v where v.tenant_id = $1 and v.node_id = $2 and v.id = $3 \
             and v.encoding = 'app_release_v1'"
        )))
        .bind(tenant)
        .bind(node)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let deployment: Option<Uuid> = r.try_get("deployment_id")?;
        match deployment {
            Some(d) => Ok(Some((version_row(tenant, node, &r)?, d))),
            None => Ok(None),
        }
    }

    async fn expire_previews(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ExpiredPreview>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(
            "update app_deployments d set state = 'expired' from ( \
               select tenant_id, id from app_deployments \
               where environment = 'preview' and state = 'ready' and expires_at <= $1 \
               order by expires_at limit $2 for update skip locked) e \
             where d.tenant_id = e.tenant_id and d.id = e.id \
             returning d.tenant_id, d.app_node_id, d.id",
        )
        .bind(now)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        let expired: Vec<ExpiredPreview> = rows
            .iter()
            .map(|r| {
                Ok(ExpiredPreview {
                    tenant_id: r.try_get("tenant_id")?,
                    app_node_id: r.try_get("app_node_id")?,
                    id: r.try_get("id")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut apps = std::collections::BTreeSet::new();
        for e in &expired {
            apps.insert((e.tenant_id, e.app_node_id));
        }
        for (tenant, app) in apps {
            crate::gateway_invalidations::postgres::record_in(
                &mut tx,
                &crate::gateway_invalidations::NewInvalidation::app_changed(tenant, app),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(expired)
    }

    async fn renew_preview_run(
        &self,
        tenant: TenantId,
        id: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_deployments \
             set run_lease_until = clock_timestamp() + make_interval(secs => $3) \
             where tenant_id = $1 and id = $2 and environment = 'preview' \
             and state in ('pending', 'running')",
        )
        .bind(tenant)
        .bind(id)
        .bind(interval_secs(lease))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn stale_previews(
        &self,
        unleased: Option<std::time::Duration>,
        limit: u32,
    ) -> Result<Vec<StalePreview>> {
        // Reads the partial index of the open previews (migration 0024). The clock is the
        // database's, as for the leases.
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select tenant_id, app_node_id, id, stages from app_deployments \
             where {STALE_PREVIEW} order by created_at limit $2"
        )))
        .bind(unleased.map(interval_secs))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(StalePreview {
                    tenant_id: r.try_get("tenant_id")?,
                    app_node_id: r.try_get("app_node_id")?,
                    id: r.try_get("id")?,
                    stages: r.try_get("stages")?,
                })
            })
            .collect()
    }

    async fn interrupt_preview(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        stage: &str,
        unleased: Option<std::time::Duration>,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let app: Option<NodeId> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "update app_deployments set state = 'failed', stages = $4 \
             where tenant_id = $2 and id = $3 and {STALE_PREVIEW} returning app_node_id"
        )))
        .bind(unleased.map(interval_secs))
        .bind(ctx.tenant)
        .bind(id)
        .bind(stages)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(app) = app else {
            return Ok(false);
        };
        append_all(
            &mut tx,
            ctx,
            app,
            vec![(
                EventType::AppDeploymentFailed,
                deployment_failed_data(id, Environment::Preview, stage, super::INTERRUPTED),
            )],
            crate::now(),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn count_unleased_previews(&self, unleased: std::time::Duration) -> Result<u64> {
        let mut tx = begin_system(&self.pool).await?;
        let n: i64 = sqlx::query_scalar(
            "select count(*) from app_deployments \
             where environment = 'preview' and state in ('pending', 'running') \
             and run_lease_until is null and created_at < now() - make_interval(secs => $1)",
        )
        .bind(interval_secs(unleased))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(n.max(0) as u64)
    }

    async fn begin_release_run(&self, ctx: &Context, run: NewReleaseRun) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        wait_for_held_runs(&mut tx).await?;
        // The app's row first, as a release does, so the two never wait for each other.
        sqlx::query("select 1 from apps where tenant_id = $1 and node_id = $2 for key share")
            .bind(ctx.tenant)
            .bind(run.app_node_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "update app_release_runs set owner_id = gen_random_uuid() \
             where tenant_id = $1 and app_node_id = $2",
        )
        .bind(ctx.tenant)
        .bind(run.app_node_id)
        .execute(&mut *tx)
        .await?;
        let owner = run.deployment_id;
        insert_release_run(&mut tx, ctx, run, owner).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn request_release_repair(&self, ctx: &Context, run: NewReleaseRun) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        insert_release_run(&mut tx, ctx, run, Uuid::now_v7()).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn disown_release_runs(
        &self,
        tenant: TenantId,
        app: NodeId,
        trash_seq: i64,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        wait_for_held_runs(&mut tx).await?;
        sqlx::query(
            "update app_release_runs set owner_id = gen_random_uuid() \
             where tenant_id = $1 and app_node_id = $2 and trash_seq < $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(trash_seq)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn hold_release_run(
        &self,
        tenant: TenantId,
        run: RunFence,
    ) -> Result<Option<LiveSwitchLock>> {
        // On a pool of its own: the restore that follows needs store connections, and the live
        // switches of the releases can take all of the lock pool.
        let mut tx = tokio::time::timeout(
            super::RUN_HELD_WAIT,
            begin_tenant(self.run_hold_pool(), tenant),
        )
        .await
        .map_err(|_| Error::Internal("no connection to hold a release record".into()))??;
        wait_for_held_runs(&mut tx).await?;
        match hold_fence(&mut tx, tenant, Some(run)).await {
            Ok(()) => Ok(Some(LiveSwitchLock::held(Box::new(tx)))),
            Err(Error::Api(a)) if a.code == ErrorCode::Conflict => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn end_release_run(
        &self,
        tenant: TenantId,
        app: NodeId,
        run: Option<RunFence>,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        wait_for_held_runs(&mut tx).await?;
        let done = sqlx::query(
            "delete from app_release_runs where tenant_id = $1 and app_node_id = $2 \
             and ($3::uuid is null or (deployment_id = $3 and owner_id = $4))",
        )
        .bind(tenant)
        .bind(app)
        .bind(run.map(|r| r.deployment))
        .bind(run.map(|r| r.owner))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }

    async fn take_release_run(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<ReleaseRun>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        wait_for_held_runs(&mut tx).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_release_runs set owner_id = $3, taken_at = now() \
             where tenant_id = $1 and deployment_id = $2 returning {RELEASE_RUN_COLUMNS}"
        )))
        .bind(tenant)
        .bind(deployment)
        .bind(Uuid::now_v7())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(release_run_row).transpose()
    }

    async fn release_run(&self, tenant: TenantId, deployment: Uuid) -> Result<Option<ReleaseRun>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {RELEASE_RUN_COLUMNS} from app_release_runs \
             where tenant_id = $1 and deployment_id = $2"
        )))
        .bind(tenant)
        .bind(deployment)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(release_run_row).transpose()
    }

    async fn release_runs(&self, limit: u32) -> Result<Vec<ReleaseRun>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {RELEASE_RUN_COLUMNS} from app_release_runs \
             order by coalesce(taken_at, started_at), deployment_id limit $1"
        )))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(release_run_row).collect()
    }

    async fn static_deployments(&self, tenant: TenantId) -> Result<Vec<StaticDeployment>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RETAINED_RELEASES} \
             select id, app_node_id, environment::text as environment, state::text as state, \
              created_at, version_id is not null as published, \
              (image_digest is not null or coalesce(manifest->>'runtime', '') = 'node22') as server, \
              id in (select id from retained) as retained, \
              artifacts_reclaimed_at is not null as reclaimed \
             from app_deployments where tenant_id = $1"
        )))
        .bind(tenant)
        .bind(None::<Uuid>)
        .bind(kept_contents())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                let (env, state): (String, String) =
                    (r.try_get("environment")?, r.try_get("state")?);
                Ok(StaticDeployment::of(
                    (
                        r.try_get("id")?,
                        r.try_get("app_node_id")?,
                        Environment::parse(&env)
                            .ok_or_else(|| Error::Internal(format!("unknown environment {env}")))?,
                        DeploymentState::parse(&state).ok_or_else(|| {
                            Error::Internal(format!("unknown deployment state {state}"))
                        })?,
                        r.try_get("created_at")?,
                    ),
                    r.try_get("published")?,
                    r.try_get("server")?,
                    r.try_get("retained")?,
                    r.try_get("reclaimed")?,
                ))
            })
            .collect()
    }

    async fn image_deployments(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        clock: ImageClock,
    ) -> Result<Vec<ImageDeployment>> {
        // Card REG-CAP. One read of the tenant's rows (`app_deployments` by its primary key's
        // tenant prefix; only `app`'s, when it is set) with the slot of each row (primary key of
        // `sandbox_slots`). The database clock decides whether a slot still runs (as for the
        // workspace limit), whether the grace time passed and whether a build may still be in
        // flight. Which releases stay: `RETAINED_RELEASES`.
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RETAINED_RELEASES} \
             select id, app_node_id, image_digest, keep, image_swept_at is not null as swept, \
              image_unkept_at is not null as unkept, \
              coalesce(image_unkept_at < now() - make_interval(secs => $4), false) as ripe, \
              (starts and created_at > now() - make_interval(secs => $5)) as in_flight, \
              release, state = 'live' as live, old_release, reclaimed, \
              image_delete_failed_at is not null as delete_failed, created_at \
             from (select o.*, not old_release \
               and (release or starts or state = 'ready' or slot) as keep \
              from (select r.*, (release and not starts and state <> 'live' \
                and (reclaimed or id not in (select id from retained)) \
                and not slot and not healing) as old_release \
               from (select d.id, d.app_node_id, d.image_digest, d.image_swept_at, \
                d.image_unkept_at, d.image_delete_failed_at, d.state, d.created_at, \
                (d.environment = 'live' and d.version_id is not null) as release, \
                d.state in ('pending', 'running') as starts, \
                d.artifacts_reclaimed_at is not null as reclaimed, \
                exists (select 1 from sandbox_slots s where s.tenant_id = d.tenant_id \
                  and s.deployment_id = d.id and (s.active_until > now() \
                  or (s.pending_id is not null and s.lease_until > now()))) as slot, \
                exists (select 1 from app_image_heals h where h.tenant_id = d.tenant_id \
                  and h.deployment_id = d.id and h.state = 'running' \
                  and h.claimed_until > now()) as healing \
                from app_deployments d where d.tenant_id = $1 \
                and ($2::uuid is null or d.app_node_id = $2) \
                and (d.image_digest is not null or d.manifest->>'runtime' = 'node22')) r) o) k \
             where keep or image_swept_at is null"
        )))
        .bind(tenant)
        .bind(app)
        .bind(kept_contents())
        .bind(interval_secs(clock.grace))
        .bind(interval_secs(clock.drain))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(ImageDeployment {
                    id: r.try_get("id")?,
                    app_node_id: r.try_get("app_node_id")?,
                    image_digest: r.try_get("image_digest")?,
                    keep: r.try_get("keep")?,
                    swept: r.try_get("swept")?,
                    unkept: r.try_get("unkept")?,
                    ripe: r.try_get("ripe")?,
                    in_flight: r.try_get("in_flight")?,
                    release: r.try_get("release")?,
                    live: r.try_get("live")?,
                    old_release: r.try_get("old_release")?,
                    reclaimed: r.try_get("reclaimed")?,
                    delete_failed: r.try_get("delete_failed")?,
                    created_at: r.try_get("created_at")?,
                })
            })
            .collect()
    }

    async fn mark_images_swept(&self, tenant: TenantId, ids: &[Uuid]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_deployments set image_swept_at = now() \
             where tenant_id = $1 and id = any($2) and image_swept_at is null",
        )
        .bind(tenant)
        .bind(ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn mark_images_unkept(&self, tenant: TenantId, ids: &[Uuid], unkept: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let sql = if unkept {
            "update app_deployments set image_unkept_at = now() \
             where tenant_id = $1 and id = any($2) and image_unkept_at is null"
        } else {
            "update app_deployments set image_unkept_at = null \
             where tenant_id = $1 and id = any($2) and image_unkept_at is not null"
        };
        sqlx::query(sql)
            .bind(tenant)
            .bind(ids)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn mark_versions_reclaimed(&self, tenant: TenantId, ids: &[Uuid]) -> Result<Vec<Uuid>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // All releases of these versions stay or go together, also when a rebuild left them at
        // different images.
        let versions: Vec<Uuid> = sqlx::query_scalar(concat!(
            release_contents!(),
            " select id from releases where (app_node_id, content) in ( \
              select app_node_id, content from releases where id = any($3))"
        ))
        .bind(tenant)
        .bind(None::<Uuid>)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        // A request for one of them holds its row (`request_app_approval`): wait for it, and look
        // for requests in the next statement, which sees what it wrote.
        sqlx::query(
            "select id from app_deployments where tenant_id = $1 and id = any($2) \
             order by id for update",
        )
        .bind(tenant)
        .bind(&versions)
        .execute(&mut *tx)
        .await?;
        // A version stays when one of its releases is live, is asked for, or came after the lock.
        let marked: Vec<Uuid> = sqlx::query_scalar(concat!(
            release_contents!(),
            ", kept as (select q.app_node_id, q.content from releases q \
              join app_deployments l on l.tenant_id = $1 and l.id = q.id \
              where l.state = 'live' or q.id <> all($3) or exists (select 1 from app_approvals a \
               where a.tenant_id = $1 and a.deployment_id = q.id \
               and a.status in ('pending', 'approved') \
               and greatest(a.expires_at, a.kept_until) > now())) \
             update app_deployments d set artifacts_reclaimed_at = now() from releases r \
             where d.tenant_id = $1 and d.id = any($3) and r.id = d.id \
             and d.artifacts_reclaimed_at is null \
             and not exists (select 1 from kept k \
              where k.app_node_id = r.app_node_id and k.content = r.content) \
             returning d.id"
        ))
        .bind(tenant)
        .bind(None::<Uuid>)
        .bind(&versions)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(marked)
    }

    async fn mark_images_delete_failed(&self, tenant: TenantId, ids: &[Uuid]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_deployments set image_delete_failed_at = now() \
             where tenant_id = $1 and id = any($2)",
        )
        .bind(tenant)
        .bind(ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn claim_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = begin_system(&self.pool).await?;
        let secs = interval_secs(lease);
        let won: Option<Uuid> = sqlx::query_scalar(
            "insert into app_sweep_leases (kind, holder, claimed_until, next_run_at, updated_at) \
             values ($1, $2, clock_timestamp() + make_interval(secs => $3), \
                     clock_timestamp() + make_interval(secs => $3), clock_timestamp()) \
             on conflict (kind) do update \
             set holder = excluded.holder, \
                 claimed_until = excluded.claimed_until, \
                 next_run_at = excluded.next_run_at, \
                 updated_at = excluded.updated_at \
             where app_sweep_leases.claimed_until <= clock_timestamp() \
               and app_sweep_leases.next_run_at <= clock_timestamp() \
             returning holder",
        )
        .bind(kind.as_str())
        .bind(holder)
        .bind(secs)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(won.is_some())
    }

    async fn renew_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = begin_system(&self.pool).await?;
        let secs = interval_secs(lease);
        let done = sqlx::query(
            "update app_sweep_leases \
             set claimed_until = clock_timestamp() + make_interval(secs => $3), \
                 next_run_at = greatest(next_run_at, clock_timestamp() + make_interval(secs => $3)), \
                 updated_at = clock_timestamp() \
             where kind = $1 and holder = $2 and claimed_until > clock_timestamp()",
        )
        .bind(kind.as_str())
        .bind(holder)
        .bind(secs)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn finish_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        cooldown: std::time::Duration,
    ) -> Result<()> {
        let mut tx = begin_system(&self.pool).await?;
        let secs = interval_secs(cooldown);
        sqlx::query(
            "update app_sweep_leases \
             set claimed_until = clock_timestamp(), \
                 next_run_at = clock_timestamp() + make_interval(secs => $3), \
                 updated_at = clock_timestamp() \
             where kind = $1 and holder = $2",
        )
        .bind(kind.as_str())
        .bind(holder)
        .bind(secs)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn purge_tombstone(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<OffsetDateTime>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let at: Option<OffsetDateTime> = sqlx::query_scalar(
            "select purged_at from app_image_purge_tombstones \
             where tenant_id = $1 and app_node_id = $2",
        )
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(at)
    }

    async fn purged_apps(&self, tenant: TenantId) -> Result<Vec<NodeId>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let apps: Vec<Uuid> = sqlx::query_scalar(
            "select app_node_id from app_image_purge_tombstones \
             where tenant_id = $1 order by app_node_id",
        )
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(apps.into_iter().map(NodeId).collect())
    }

    async fn old_purge_tombstones(
        &self,
        age: std::time::Duration,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId)>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "select tenant_id, app_node_id from app_image_purge_tombstones \
             where purged_at < now() - make_interval(secs => $1) order by purged_at limit $2",
        )
        .bind(interval_secs(age))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(|(t, a)| (TenantId(t), NodeId(a)))
            .collect())
    }

    async fn clear_purge_tombstone(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "delete from app_image_purge_tombstones \
             where tenant_id = $1 and app_node_id = $2",
        )
        .bind(tenant)
        .bind(app)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn app_deployment_ids_after(
        &self,
        tenant: TenantId,
        app: NodeId,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>> {
        // A range scan of `app_deployments_app_id_idx` (migration 0015). Two statements, so
        // the cursor is always an index bound (Kimi run 13, W2S-4).
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let query = sqlx::query_scalar(deployment_ids_sql(after.is_some()))
            .bind(tenant)
            .bind(app);
        let query = match after {
            Some(after) => query.bind(after),
            None => query,
        };
        let ids: Vec<Uuid> = query.bind(i64::from(limit)).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(ids)
    }

    async fn static_purge_cursor(&self, tenant: TenantId, app: NodeId) -> Result<Option<Uuid>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let after: Option<Uuid> = sqlx::query_scalar(
            "select static_after from app_purge_progress where tenant_id = $1 and app_node_id = $2",
        )
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(after)
    }

    async fn set_static_purge_cursor(
        &self,
        tenant: TenantId,
        app: NodeId,
        after: Uuid,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "insert into app_purge_progress (tenant_id, app_node_id, static_after) \
             values ($1, $2, $3) on conflict (tenant_id, app_node_id) \
             do update set static_after = excluded.static_after, updated_at = now()",
        )
        .bind(tenant)
        .bind(app)
        .bind(after)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn storage_usage(&self, tenant: TenantId) -> Result<StorageUsage> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let r = sqlx::query(
            "select (select coalesce(sum(size_bytes), 0)::bigint from nodes \
               where tenant_id = $1) as files, \
             (select count(*) from memberships where tenant_id = $1 and role <> 'guest') \
               as members",
        )
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let members: i64 = r.try_get("members")?;
        Ok(StorageUsage {
            file_bytes: r.try_get("files")?,
            members: u32::try_from(members).unwrap_or(u32::MAX),
        })
    }

    async fn lock_static_sites(
        &self,
        tenant: TenantId,
        exclusive: bool,
        wait: std::time::Duration,
    ) -> Result<LiveSwitchLock> {
        // As `lock_live_switch`: a transaction-level advisory lock (shared for writers,
        // exclusive for the collection) on a pool of its own, tried in a loop so that a
        // waiting caller holds no connection.
        let key = site_lock_key(tenant);
        let sql = if exclusive {
            "select pg_try_advisory_xact_lock($1)"
        } else {
            "select pg_try_advisory_xact_lock_shared($1)"
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let mut tx = tokio::time::timeout_at(deadline, self.site_lock_pool().begin())
                .await
                .map_err(|_| sites_busy())??;
            let got: bool = tokio::time::timeout_at(
                deadline,
                sqlx::query_scalar(sql).bind(key).fetch_one(&mut *tx),
            )
            .await
            .map_err(|_| sites_busy())??;
            if got {
                return Ok(LiveSwitchLock::held(Box::new(tx)));
            }
            tokio::time::timeout_at(deadline, tx.rollback())
                .await
                .map_err(|_| sites_busy())??;
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(sites_busy());
            }
            tokio::time::sleep_until(deadline.min(now + std::time::Duration::from_millis(50)))
                .await;
        }
    }

    async fn grant_bindings_of_run(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        rows: Vec<NewBinding>,
        fence: Option<RunFence>,
    ) -> Result<Vec<BindingRow>> {
        use crate::authz::RelationshipUpdate;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        hold_fence_and_app(&mut tx, ctx.tenant, fence).await?;
        let mut made = Vec::new();
        for r in &rows {
            let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
                "insert into app_bindings (tenant_id, id, app_node_id, deployment_id, \
                 principal_id, name, kind, target_node_id, role, api, scopes, \
                 on_behalf_of_user, granted_kind, granted_by, granted_obo) \
                 values ($1, $2, $3, $4, $5, $6, $7::app_binding_kind, $8, $9, $10, $11, $12, \
                 $13, $14, $15) returning {}",
                binding_columns("")
            )))
            .bind(ctx.tenant)
            .bind(r.id)
            .bind(r.app_node_id)
            .bind(r.deployment_id)
            .bind(r.principal_id)
            .bind(&r.name)
            .bind(r.kind.as_str())
            .bind(r.target_node_id)
            .bind(r.role.map(role_text))
            .bind(&r.api)
            .bind(&r.scopes)
            .bind(r.on_behalf_of_user)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .fetch_one(&mut *tx)
            .await;
            let row = match inserted {
                Ok(row) => binding_row(&row)?,
                Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some("23503") => {
                    return Err(Error::not_found("node"));
                }
                Err(e) => return Err(e.into()),
            };
            append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(row.app_node_id),
                    revision: None,
                    event: EventType::AppBindingGranted,
                    data: binding_granted_data(&row),
                },
            )
            .await?;
            made.push(row);
        }
        let mut touches = Vec::new();
        for b in &made {
            for t in
                super::super::bindings::principal_tuples(ctx.tenant, b.app_node_id, b.principal_id)
                    .into_iter()
                    .chain(super::super::bindings::binding_tuples(b))
            {
                let u = RelationshipUpdate::Touch(t);
                if !touches.contains(&u) {
                    touches.push(u);
                }
            }
        }
        let ob = crate::authz::outbox::enqueue(&mut tx, ctx.tenant, &touches).await?;
        tx.commit().await?;
        self.apply_outbox(authz, ctx.tenant, ob).await;
        Ok(made)
    }

    async fn revoke_bindings_of_run(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        ids: &[Uuid],
        reason: RevokeReason,
        fence: Option<RunFence>,
    ) -> Result<Vec<BindingRow>> {
        use crate::authz::RelationshipUpdate;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        hold_fence_and_app(&mut tx, ctx.tenant, fence).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_bindings set revoked_at = now(), revoke_reason = $3 \
             where tenant_id = $1 and id = any($2) and revoked_at is null returning {}",
            binding_columns("")
        )))
        .bind(ctx.tenant)
        .bind(ids)
        .bind(reason.as_str())
        .fetch_all(&mut *tx)
        .await?;
        let mut ended = rows.iter().map(binding_row).collect::<Result<Vec<_>>>()?;
        ended.sort_by_key(|b| b.id);
        let mut deletes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for b in &ended {
            append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(b.app_node_id),
                    revision: None,
                    event: EventType::AppBindingRevoked,
                    data: binding_revoked_data(b, reason),
                },
            )
            .await?;
            if b.kind == BindingKind::Api {
                let Some(api) = b.api.as_deref() else {
                    continue;
                };
                for scope in &b.scopes {
                    let t = super::super::bindings::api_scope_consumer_tuple(
                        b.target_node_id,
                        api,
                        scope,
                        b.principal_id,
                    );
                    let kept: bool = sqlx::query_scalar(
                        "select exists (select 1 from app_bindings where tenant_id = $1 \
                         and principal_id = $2 and target_node_id = $3 and kind = 'api' \
                         and api = $4 and $5 = any(scopes) and revoked_at is null)",
                    )
                    .bind(ctx.tenant)
                    .bind(b.principal_id)
                    .bind(b.target_node_id)
                    .bind(api)
                    .bind(scope)
                    .fetch_one(&mut *tx)
                    .await?;
                    if !kept && seen.insert(t.clone()) {
                        deletes.push(RelationshipUpdate::Delete(t));
                    }
                }
                continue;
            }
            let Some(t) = super::super::bindings::binding_tuple(b) else {
                continue;
            };
            // A tuple goes only when no other active row of the principal implies it.
            let kept: bool = sqlx::query_scalar(
                "select exists (select 1 from app_bindings where tenant_id = $1 \
                 and principal_id = $2 and target_node_id = $3 and kind <> 'api' \
                 and role = $4 and revoked_at is null)",
            )
            .bind(ctx.tenant)
            .bind(b.principal_id)
            .bind(b.target_node_id)
            .bind(b.role.map(role_text))
            .fetch_one(&mut *tx)
            .await?;
            if !kept && seen.insert(t.clone()) {
                deletes.push(RelationshipUpdate::Delete(t));
            }
        }
        let ob = if deletes.is_empty() {
            None
        } else {
            Some(crate::authz::outbox::enqueue(&mut tx, ctx.tenant, &deletes).await?)
        };
        tx.commit().await?;
        if let Some(ob) = ob {
            self.apply_outbox(authz, ctx.tenant, ob).await;
        }
        Ok(ended)
    }

    async fn list_bindings(&self, tenant: TenantId, q: &BindingQuery) -> Result<Vec<BindingRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {} from app_bindings where tenant_id = $1 \
             and ($2::uuid is null or app_node_id = $2) \
             and ($3::uuid is null or principal_id = $3) \
             and ($4::uuid is null or deployment_id = $4) \
             and ($5::uuid is null or target_node_id = $5) \
             and (not $6 or revoked_at is null) \
             and ($8::uuid is null or id > $8) order by id limit $7",
            binding_columns("")
        )))
        .bind(tenant)
        .bind(q.app)
        .bind(q.principal)
        .bind(q.deployment)
        .bind(q.target)
        .bind(q.active_only)
        .bind(i64::from(q.limit))
        .bind(q.after)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(binding_row).collect()
    }

    async fn draft_branch_bindings(
        &self,
        tenant: TenantId,
        app: NodeId,
        name: &str,
        draft: &str,
        limit: u32,
    ) -> Result<Vec<BindingRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {} from app_bindings b join app_deployments d \
             on d.tenant_id = b.tenant_id and d.id = b.deployment_id \
             where b.tenant_id = $1 and d.tenant_id = $1 and b.app_node_id = $2 \
             and b.name = $3 and b.kind = 'database_branch' and b.revoked_at is null \
             and d.draft = $4 order by b.id limit $5",
            binding_columns("b.")
        )))
        .bind(tenant)
        .bind(app)
        .bind(name)
        .bind(draft)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(binding_row).collect()
    }

    async fn ended_preview_bindings(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<BindingRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {} from app_bindings b where b.tenant_id = $1 \
             and ($2::uuid is null or b.app_node_id = $2) and b.revoked_at is null \
             and b.principal_id <> b.app_node_id \
             and not exists (select 1 from app_deployments d where d.tenant_id = $1 \
               and d.id = b.principal_id and d.state in ('pending', 'running', 'ready')) \
             order by b.id limit $3",
            binding_columns("b.")
        )))
        .bind(tenant)
        .bind(app)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(binding_row).collect()
    }

    async fn binding_targets(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows: Vec<NodeId> = sqlx::query_scalar(
            "select distinct target_node_id from app_bindings where tenant_id = $1 \
             and revoked_at is null \
             and ($2::uuid is null or target_node_id > $2) order by target_node_id limit $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn binding_tenants(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<TenantId>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows: Vec<TenantId> = sqlx::query_scalar(
            "select t.id from tenants t where ($1::uuid is null or t.id > $1) \
             and exists (select 1 from app_bindings b where b.tenant_id = t.id) \
             order by t.id limit $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn delete_app_bindings(
        &self,
        tenant: TenantId,
        authz: &dyn crate::authz::Authz,
        app: NodeId,
        limit: u32,
    ) -> Result<usize> {
        use crate::authz::RelationshipUpdate;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from app_bindings where tenant_id = $1 and id in (select id from \
             app_bindings where tenant_id = $1 and app_node_id = $2 order by id limit $3) \
             returning {}",
            binding_columns("")
        )))
        .bind(tenant)
        .bind(app)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        let gone = rows.iter().map(binding_row).collect::<Result<Vec<_>>>()?;
        let mut deletes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for b in &gone {
            let tuples = super::super::bindings::principal_tuples(tenant, app, b.principal_id)
                .into_iter()
                .chain(if b.is_active() {
                    super::super::bindings::binding_consumer_tuples(b)
                } else {
                    Vec::new()
                });
            for t in tuples {
                if seen.insert(t.clone()) {
                    deletes.push(RelationshipUpdate::Delete(t));
                }
            }
        }
        let ob = if deletes.is_empty() {
            None
        } else {
            Some(crate::authz::outbox::enqueue(&mut tx, tenant, &deletes).await?)
        };
        tx.commit().await?;
        if let Some(ob) = ob {
            self.apply_outbox(authz, tenant, ob).await;
        }
        Ok(gone.len())
    }

    async fn record_gateway_metrics(
        &self,
        tenant: TenantId,
        slots: &[GatewayMetricSlot],
        received_at: OffsetDateTime,
    ) -> Result<usize> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let mut recorded = 0usize;
        for slot in slots {
            if slot.tenant_id != tenant || !slot.is_valid() {
                continue;
            }
            let big = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
            // Cumulative counts: the larger value of each field wins, so a report stored twice
            // changes nothing. Only the app's current live deployment is accepted, and a slot
            // of the watch window is frozen at its end (no insert and no update after it).
            let res = sqlx::query(
                "insert into app_gateway_metrics ( \
                     tenant_id, app_node_id, deployment_id, gateway_id, slot_at, \
                     requests, gateway_5xx, upstream_5xx, sources, error_sources, \
                     anonymous, anonymous_error, people, error_people, updated_at \
                 ) \
                 select a.tenant_id, a.node_id, a.live_deployment_id, $4, $5, $6, $7, $8, $9, \
                        $10, $11, $12, $14, $15, now() \
                 from apps a \
                 where a.tenant_id = $1 and a.node_id = $2 and a.live_deployment_id = $3 \
                   and not exists ( \
                       select 1 from app_rollback_watches w \
                       where w.tenant_id = $1 and w.deployment_id = $3 \
                         and $5 < w.watch_until and w.watch_until <= $13) \
                 on conflict (tenant_id, app_node_id, deployment_id, gateway_id, slot_at) \
                 do update set \
                     requests = greatest(app_gateway_metrics.requests, excluded.requests), \
                     gateway_5xx = greatest(app_gateway_metrics.gateway_5xx, excluded.gateway_5xx), \
                     upstream_5xx = greatest(app_gateway_metrics.upstream_5xx, excluded.upstream_5xx), \
                     sources = greatest(app_gateway_metrics.sources, excluded.sources), \
                     error_sources = greatest(app_gateway_metrics.error_sources, excluded.error_sources), \
                     anonymous = app_gateway_metrics.anonymous or excluded.anonymous, \
                     anonymous_error = app_gateway_metrics.anonymous_error or excluded.anonymous_error, \
                     people = greatest(app_gateway_metrics.people, excluded.people), \
                     error_people = greatest(app_gateway_metrics.error_people, excluded.error_people), \
                     updated_at = now()",
            )
            .bind(tenant)
            .bind(slot.app_node_id)
            .bind(slot.deployment_id)
            .bind(slot.gateway_id)
            .bind(slot.slot_at)
            .bind(big(slot.requests))
            .bind(big(slot.gateway_5xx))
            .bind(big(slot.upstream_5xx))
            .bind(big(slot.sources))
            .bind(big(slot.error_sources))
            .bind(slot.anonymous)
            .bind(slot.anonymous_error)
            .bind(received_at)
            .bind(big(slot.people))
            .bind(big(slot.error_people))
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() > 0 {
                recorded += 1;
            }
        }
        tx.commit().await?;
        Ok(recorded)
    }

    async fn gateway_metric_totals(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<GatewayMetricTotals> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(
            "select \
                 coalesce(sum(requests), 0)::bigint as requests, \
                 coalesce(sum(gateway_5xx), 0)::bigint as gateway_5xx, \
                 coalesce(sum(upstream_5xx), 0)::bigint as upstream_5xx, \
                 coalesce(max(sources), 0)::bigint as sources, \
                 coalesce(max(least(upstream_5xx, greatest(0, error_sources::numeric - gateway_5xx + anonymous_error::int))), 0)::bigint as min_upstream_error_visitors, \
                 coalesce(max(error_sources), 0)::bigint as error_sources, \
                 coalesce(bool_or(anonymous), false) as anonymous, \
                 coalesce(bool_or(anonymous_error), false) as anonymous_error, \
                 coalesce(max(people), 0)::bigint as people, \
                 coalesce(max(error_people), 0)::bigint as error_people \
             from app_gateway_metrics \
             where tenant_id = $1 and app_node_id = $2 and deployment_id = $3 \
               and slot_at >= $4 and slot_at < $5",
        )
        .bind(tenant)
        .bind(app)
        .bind(deployment)
        .bind(from)
        .bind(to)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let n = |name: &str| -> Result<u64> { Ok(row.try_get::<i64, _>(name)?.max(0) as u64) };
        Ok(GatewayMetricTotals {
            min_upstream_error_visitors: n("min_upstream_error_visitors")?,
            requests: n("requests")?,
            gateway_5xx: n("gateway_5xx")?,
            upstream_5xx: n("upstream_5xx")?,
            sources: n("sources")?,
            error_sources: n("error_sources")?,
            anonymous: row.try_get("anonymous")?,
            anonymous_error: row.try_get("anonymous_error")?,
            people: n("people")?,
            error_people: n("error_people")?,
        })
    }

    async fn prune_gateway_metrics(&self, before: OffsetDateTime) -> Result<usize> {
        let mut tx = begin_system(&self.pool).await?;
        let res = sqlx::query("delete from app_gateway_metrics where slot_at < $1")
            .bind(before)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() as usize)
    }

    async fn list_active_rollback_watches(
        &self,
        now: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {ROLLBACK_WATCH_COLUMNS} from ({DUE_WATCHES}) due \
             order by checked_at asc nulls first, published_at asc, deployment_id asc"
        )))
        .bind(now)
        .bind(i64::from(per_tenant))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(rollback_watch_row).collect()
    }

    async fn claim_rollback_watches(
        &self,
        now: OffsetDateTime,
        until: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>> {
        let mut tx = begin_system(&self.pool).await?;
        // The update checks the whole due rule again on the row it locks (Postgres reads the
        // row's newest version there), so a tick of another replica that picked the same rows
        // gets none of the ones claimed or deferred first (Kimi round 4, finding 3). Each claim
        // gets a new token, which the tick's own writes carry (finding 4).
        let token = Uuid::now_v7();
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_rollback_watches w set claimed_until = $4, claim_token = $5 \
             from ({DUE_WATCHES}) due \
             where w.tenant_id = due.tenant_id and w.deployment_id = due.deployment_id \
               and w.state = 'watching' \
               and (w.next_attempt_at is null or w.next_attempt_at <= $1) \
               and (w.claimed_until is null or w.claimed_until <= $1) \
             returning {}",
            ROLLBACK_WATCH_COLUMNS
                .split(", ")
                .map(|c| format!("w.{}", c.trim()))
                .collect::<Vec<_>>()
                .join(", ")
        )))
        .bind(now)
        .bind(i64::from(per_tenant))
        .bind(i64::from(limit))
        .bind(until)
        .bind(token)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out: Vec<RollbackWatch> =
            rows.iter().map(rollback_watch_row).collect::<Result<_>>()?;
        out.sort_by_key(|w| {
            (
                w.checked_at.is_some(),
                w.checked_at,
                w.published_at,
                w.deployment_id,
            )
        });
        Ok(out)
    }

    async fn claim_rollback_issue_retries(
        &self,
        after: OffsetDateTime,
        before: OffsetDateTime,
        now: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_rollback_watches w \
             set issue_attempts = w.issue_attempts + 1, \
                 issue_retry_at = $3 + least( \
                     interval '1 minute' * power(2, least(greatest(w.issue_attempts, 0), 4)), \
                     interval '15 minutes') \
             from ( \
                 select tenant_id, deployment_id from ( \
                     select tenant_id, deployment_id, resolved_at, issue_attempts, \
                            row_number() over ( \
                                partition by tenant_id \
                                order by issue_attempts, resolved_at, deployment_id \
                            ) as tenant_rank \
                     from app_rollback_watches \
                     where state in ('rolled_back', 'migration_blocked', 'rollback_blocked') \
                       and issue_node_id is null \
                       and resolved_at >= $1 and resolved_at < $2 \
                       and (issue_retry_at is null or issue_retry_at <= $3) \
                 ) ranked \
                 where tenant_rank <= $4 \
                 order by tenant_rank, issue_attempts, resolved_at, deployment_id \
                 limit $5 \
             ) due \
             where w.tenant_id = due.tenant_id and w.deployment_id = due.deployment_id \
               and w.issue_node_id is null \
               and (w.issue_retry_at is null or w.issue_retry_at <= $3) \
             returning {}",
            ROLLBACK_WATCH_COLUMNS
                .split(", ")
                .map(|c| format!("w.{}", c.trim()))
                .collect::<Vec<_>>()
                .join(", ")
        )))
        .bind(after)
        .bind(before)
        .bind(now)
        .bind(i64::from(per_tenant))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out: Vec<RollbackWatch> =
            rows.iter().map(rollback_watch_row).collect::<Result<_>>()?;
        out.sort_by_key(|w| (w.resolved_at, w.deployment_id));
        Ok(out)
    }

    async fn set_rollback_watch_plan(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        plan: &Value,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_rollback_watches set issue_plan = $3 \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token is not distinct from $4",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(plan)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn defer_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        next_attempt_at: OffsetDateTime,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_rollback_watches \
             set attempts = attempts + 1, \
                 next_attempt_at = greatest(coalesce(next_attempt_at, $3), $3), \
                 claimed_until = null, claim_token = null \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token is not distinct from $4",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(next_attempt_at)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn touch_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        at: OffsetDateTime,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_rollback_watches \
             set checked_at = $3, claimed_until = null, claim_token = null \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token is not distinct from $4",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(at)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn count_start_check(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Uuid,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_rollback_watches \
             set check_starts = check_starts + 1, check_at = $4 \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token = $3",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(claim)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn end_start_check(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Uuid,
        result: StartCheckResult,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_rollback_watches \
             set check_failures = case $4 when 'ok' then 0 when 'failed' then check_failures + 1 \
                     else check_failures end, \
                 check_result = $4, check_at = $5, checked_at = $5, \
                 claimed_until = null, claim_token = null \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token = $3",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(claim)
        .bind(result.as_str())
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn hand_over_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        from: Option<Uuid>,
        to: Option<Uuid>,
        until: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_rollback_watches \
             set claim_token = $4, claimed_until = $5 \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token = $3",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(from)
        .bind(to)
        .bind(until)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(done == 1)
    }

    async fn get_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<RollbackWatch>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {ROLLBACK_WATCH_COLUMNS} from app_rollback_watches \
             where tenant_id = $1 and deployment_id = $2"
        )))
        .bind(tenant)
        .bind(deployment)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(rollback_watch_row).transpose()
    }

    async fn update_rollback_watch_signals(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        crash_count: i32,
        unhealthy_count: i32,
        last_crashed_instance: Option<Uuid>,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_rollback_watches \
             set crash_count = $3, unhealthy_count = $4, last_crashed_instance = $5 \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token is not distinct from $6",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(crash_count.max(0))
        .bind(unhealthy_count.max(0))
        .bind(last_crashed_instance)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn resolve_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        state: RollbackWatchState,
        now: OffsetDateTime,
        reason: Option<&str>,
        issue_node_id: Option<NodeId>,
        rolled_back_to_id: Option<Uuid>,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // A setting change can commit after the tick read it. Order a pass with that change
        // using the same app row lock, before taking the watch row as a release does.
        let reason = if state == RollbackWatchState::Passed {
            let settings: Option<Value> = sqlx::query_scalar(
                "select a.settings from apps a join app_rollback_watches w
                 on w.tenant_id=a.tenant_id and w.app_node_id=a.node_id
                 where a.tenant_id=$1 and w.deployment_id=$2 for share of a",
            )
            .bind(tenant)
            .bind(deployment)
            .fetch_optional(&mut *tx)
            .await?;
            if settings.is_some_and(|s| AppSettings::from_stored(&s).auto_rollback.enabled) {
                reason
            } else {
                Some("setting_off")
            }
        } else {
            reason
        };
        let res = sqlx::query(
            "update app_rollback_watches \
             set state = $3, resolved_at = $4, reason = $5, issue_node_id = $6, \
                 rolled_back_to_id = $7 \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token is not distinct from $8",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(state.as_str())
        .bind(now)
        .bind(reason)
        .bind(issue_node_id.map(|n| n.0))
        .bind(rolled_back_to_id)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    async fn set_rollback_watch_issue(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        issue_node_id: NodeId,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_rollback_watches set issue_node_id = $3 \
             where tenant_id = $1 and deployment_id = $2",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(issue_node_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn suggest_rollback(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        now: OffsetDateTime,
        suggestion: RollbackSuggestion<'_>,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The row of the app first, as a release and [`Self::resolve_rollback_watch`] do. A
        // setting that was turned off after the tick read it gives no suggestion.
        let app: Option<(NodeId, Value)> = sqlx::query_as(
            "select a.node_id, a.settings from apps a join app_rollback_watches w \
             on w.tenant_id = a.tenant_id and w.app_node_id = a.node_id \
             where a.tenant_id = $1 and w.deployment_id = $2 for share of a",
        )
        .bind(tenant)
        .bind(deployment)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((app, settings)) = app else {
            return Ok(false);
        };
        if !AppSettings::from_stored(&settings).auto_rollback.enabled {
            return Ok(false);
        }
        let marked = sqlx::query(
            "update app_rollback_watches \
             set suggested_at = $3, signal = $4, issue_plan = $5 \
             where tenant_id = $1 and deployment_id = $2 and state = 'watching' \
               and claim_token is not distinct from $6 and suggested_at is null",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(now)
        .bind(suggestion.signal.as_str())
        .bind(suggestion.plan)
        .bind(claim)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !marked {
            return Ok(false);
        }
        let ctx = crate::apps::rollback::app_actor_context(tenant, app);
        append_all(&mut tx, &ctx, app, vec![suggestion.entry(deployment)], now).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn set_rollback_suggestion_issue(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        issue_node_id: NodeId,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_rollback_watches set suggestion_issue_id = $3 \
             where tenant_id = $1 and deployment_id = $2",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(issue_node_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn latest_rollback_watch(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<RollbackWatch>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {ROLLBACK_WATCH_COLUMNS} from app_rollback_watches \
             where tenant_id = $1 and app_node_id = $2 \
             order by published_at desc, deployment_id desc limit 1"
        )))
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(rollback_watch_row).transpose()
    }

    async fn open_release_start(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        until: OffsetDateTime,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "delete from app_release_starts where tenant_id = $1 \
             and expires_at <= clock_timestamp() - make_interval(secs => $2)",
        )
        .bind(tenant)
        .bind(RELEASE_START_KEPT.as_seconds_f64())
        .execute(&mut *tx)
        .await?;
        let done = sqlx::query(
            "insert into app_release_starts (tenant_id, deployment_id, app_node_id, expires_at) \
             select $1, $2, $3, $4 where exists \
             (select 1 from apps where tenant_id = $1 and node_id = $3)",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(app.0)
        .bind(until)
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() != 1 {
            return Err(Error::not_found("app"));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn release_start_open(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let (open,): (bool,) = sqlx::query_as(
            "select exists (select 1 from app_release_starts where tenant_id = $1 \
             and deployment_id = $2 and app_node_id = $3 and expires_at > $4)",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(app.0)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(open)
    }

    async fn release_start_compat_until(&self) -> Result<Option<OffsetDateTime>> {
        // The runtime role may read `_sqlx_migrations` (ruum-server migrate grants SELECT).
        // By name, not by number: a migration can be renumbered before it is merged.
        let row: Option<(OffsetDateTime,)> = sqlx::query_as(
            "select installed_on from _sqlx_migrations where description = $1 and success",
        )
        .bind(super::RELEASE_START_MIGRATION)
        .fetch_optional(&self.pool)
        .await?;
        let compat = time::Duration::try_from(super::RELEASE_START_COMPAT)
            .map_err(|e| Error::Internal(format!("the release start compat window: {e}")))?;
        Ok(row.map(|(at,)| at + compat))
    }

    async fn expire_release_start(&self, tenant: TenantId, deployment: Uuid) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_release_starts set expires_at = least(expires_at, clock_timestamp()) \
             where tenant_id = $1 and deployment_id = $2",
        )
        .bind(tenant)
        .bind(deployment)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn stray_release_starts(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<StrayReleaseStart>> {
        let mut tx = begin_system(&self.pool).await?;
        sqlx::query("set local statement_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        // A record lives for minutes, so the table holds a few rows.
        let rows = sqlx::query(
            "select r.tenant_id, r.app_node_id, r.deployment_id, r.expires_at \
             from app_release_starts r \
             join nodes n on n.tenant_id = r.tenant_id and n.id = r.app_node_id \
             where (r.expires_at <= $1 or n.trashed_at is not null) \
             and ($3::uuid is null or (r.tenant_id, r.deployment_id) > ($3, $4)) \
             and not exists (select 1 from app_deployments d \
              where d.tenant_id = r.tenant_id and d.id = r.deployment_id) \
             order by r.tenant_id, r.deployment_id limit $2",
        )
        .bind(now)
        .bind(i64::from(limit))
        .bind(after.map(|(t, _)| t))
        .bind(after.map(|(_, d)| d))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(StrayReleaseStart {
                    tenant_id: r.try_get("tenant_id")?,
                    app_node_id: r.try_get("app_node_id")?,
                    deployment_id: r.try_get("deployment_id")?,
                    until: r.try_get("expires_at")?,
                })
            })
            .collect()
    }

    async fn end_release_start(&self, tenant: TenantId, deployment: Uuid) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query("delete from app_release_starts where tenant_id = $1 and deployment_id = $2")
            .bind(tenant)
            .bind(deployment)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn begin_image_heal(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        trigger: HealTrigger,
        old_digest: &str,
        bound: HealBound,
        limit: u32,
    ) -> Result<HealBegin> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // One begin of a tenant at a time (card APP-HEAL): the count of the window and the
        // insert see every other begin, on every server replica.
        let now = lock_workspace_limit(&mut tx, "image_heal", tenant).await?;
        let names: Option<bool> = sqlx::query_scalar(
            "select true from app_deployments where tenant_id = $1 and id = $2 \
             and app_node_id = $3 and version_id is not null \
             and artifacts_reclaimed_at is null and image_digest = $4 \
             and exists (select 1 from nodes n where n.tenant_id = $1 and n.id = $3 \
              and n.trashed_at is null) for update",
        )
        .bind(tenant)
        .bind(deployment)
        .bind(app.0)
        .bind(old_digest)
        .fetch_optional(&mut *tx)
        .await?;
        if names.is_none() {
            tx.commit().await?;
            return Ok(HealBegin::Changed);
        }
        // Locked, so an end of that rebuild in progress is waited for and then read: an expired
        // claim that ends `source_gone` or `failed` now is never overwritten or passed over
        // (Kimi review 2 of APP-HEAL). The order is the deployment, then its rebuild, as in
        // `replace_image_digest`.
        let last = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {IMAGE_HEAL_COLUMNS}, claimed_until from app_image_heals \
             where tenant_id = $1 and deployment_id = $2 order by started_at desc, id desc limit 1 \
             for update"
        )))
        .bind(tenant)
        .bind(deployment)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(r) = &last {
            let h = image_heal_row(r)?;
            let until: OffsetDateTime = r.try_get("claimed_until")?;
            match h.state {
                HealState::Running if until > now => {
                    tx.commit().await?;
                    return Ok(HealBegin::Running);
                }
                HealState::Running => {
                    sqlx::query(
                        "update app_image_heals set state = 'failed', reason = 'abandoned', \
                         ended_at = $3 where tenant_id = $1 and id = $2 and state = 'running'",
                    )
                    .bind(tenant)
                    .bind(h.id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                }
                HealState::SourceGone => {
                    tx.commit().await?;
                    return Ok(HealBegin::SourceGone(h));
                }
                HealState::Failed if h.ended_at.is_some_and(|e| e + bound.retry_after > now) => {
                    tx.commit().await?;
                    return Ok(HealBegin::Waiting);
                }
                _ => {}
            }
        }
        let count: i64 = sqlx::query_scalar(
            "select count(*) from app_image_heals where tenant_id = $1 \
             and started_at > $2 - make_interval(secs => $3)",
        )
        .bind(tenant)
        .bind(now)
        .bind(interval_secs(bound.window))
        .fetch_one(&mut *tx)
        .await?;
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        if count >= limit.min(bound.max) {
            tx.commit().await?;
            return Ok(HealBegin::Bounded { count });
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into app_image_heals (tenant_id, id, app_node_id, deployment_id, trigger, \
             state, old_digest, started_at, claim_token, claimed_until) \
             values ($1, $2, $3, $4, $5, 'running', $6, $7, $8, \
              $7 + make_interval(secs => $9)) \
             returning {IMAGE_HEAL_COLUMNS}"
        )))
        .bind(tenant)
        .bind(Uuid::now_v7())
        .bind(app.0)
        .bind(deployment)
        .bind(trigger.as_str())
        .bind(old_digest)
        .bind(now)
        .bind(Uuid::now_v7())
        .bind(interval_secs(bound.lease))
        .fetch_one(&mut *tx)
        .await?;
        let heal = image_heal_row(&row)?;
        tx.commit().await?;
        Ok(HealBegin::Started(heal))
    }

    async fn end_image_heal(
        &self,
        tenant: TenantId,
        id: Uuid,
        token: Uuid,
        state: HealState,
        new_digest: Option<&str>,
        reason: Option<&str>,
    ) -> Result<bool> {
        if state == HealState::Running {
            return Err(Error::Internal("a rebuild cannot end as running".into()));
        }
        if let Some(d) = new_digest {
            super::check_image_digest(d)?;
        }
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_image_heals set state = $4, new_digest = $5, reason = $6, \
             ended_at = now() \
             where tenant_id = $1 and id = $2 and claim_token = $3 and state = 'running'",
        )
        .bind(tenant)
        .bind(id)
        .bind(token)
        .bind(state.as_str())
        .bind(new_digest)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn set_image_heal_issue(&self, tenant: TenantId, id: Uuid, issue: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update app_image_heals set issue_node_id = $3 where tenant_id = $1 and id = $2",
        )
        .bind(tenant)
        .bind(id)
        .bind(issue.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn image_heals(&self, tenant: TenantId, deployment: Uuid) -> Result<Vec<ImageHeal>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {IMAGE_HEAL_COLUMNS} from app_image_heals \
             where tenant_id = $1 and deployment_id = $2 order by started_at desc, id desc"
        )))
        .bind(tenant)
        .bind(deployment)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(image_heal_row).collect()
    }

    async fn image_heal_running(&self, tenant: TenantId, app: NodeId) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let running: bool = sqlx::query_scalar(
            "select exists (select 1 from app_image_heals where tenant_id = $1 \
             and app_node_id = $2 and state = 'running' and claimed_until > now())",
        )
        .bind(tenant)
        .bind(app)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(running)
    }

    async fn renew_image_heal(
        &self,
        tenant: TenantId,
        id: Uuid,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let done = sqlx::query(
            "update app_image_heals set claimed_until = clock_timestamp() + make_interval(secs => $4) \
             where tenant_id = $1 and id = $2 and claim_token = $3 and state = 'running' \
             and claimed_until > clock_timestamp()",
        )
        .bind(tenant)
        .bind(id)
        .bind(token)
        .bind(interval_secs(lease))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn replace_image_digest(
        &self,
        heal: &ImageHeal,
        new: &str,
        _audit: &dyn crate::audit::AuditLog,
    ) -> Result<bool> {
        super::check_image_digest(new)?;
        let mut tx = begin_tenant(&self.pool, heal.tenant_id).await?;
        // The deployments first (in the order of `mark_versions_reclaimed`), then the rebuild: the
        // lock order of `begin_image_heal`.
        let same: Vec<Uuid> = sqlx::query_scalar(
            "select id from app_deployments where tenant_id = $1 and app_node_id = $2 \
             and version_id is not null and image_digest = $3 order by id for update",
        )
        .bind(heal.tenant_id)
        .bind(heal.app_node_id)
        .bind(&heal.old_digest)
        .fetch_all(&mut *tx)
        .await?;
        if !same.contains(&heal.deployment_id) {
            return Ok(false);
        }
        // The claim is locked with the write: a takeover or an end waits for this commit.
        let held: Option<bool> = sqlx::query_scalar(
            "select true from app_image_heals where tenant_id = $1 and id = $2 \
             and claim_token = $3 and state = 'running' and claimed_until > clock_timestamp() \
             for update",
        )
        .bind(heal.tenant_id)
        .bind(heal.id)
        .bind(heal.claim_token)
        .fetch_optional(&mut *tx)
        .await?;
        if held.is_none() {
            return Ok(false);
        }
        sqlx::query(
            "update app_deployments set image_digest = $3, image_swept_at = null, \
             image_unkept_at = null where tenant_id = $1 and id = any($2)",
        )
        .bind(heal.tenant_id)
        .bind(&same)
        .bind(new)
        .execute(&mut *tx)
        .await?;
        // The trigger `ruum_image_moved` writes `moved_to` of the rebuild in this transaction.
        let ctx = crate::apps::rollback::app_actor_context(heal.tenant_id, heal.app_node_id);
        let entry = super::image_rebuilt_entry(heal, new, &same);
        crate::audit::postgres::record_in(&mut tx, &ctx, entry).await?;
        tx.commit().await?;
        Ok(true)
    }
}

/// The columns of an `app_image_heals` row ([`image_heal_row`], card APP-HEAL).
const IMAGE_HEAL_COLUMNS: &str = "tenant_id, id, app_node_id, deployment_id, trigger, state, \
    old_digest, new_digest, reason, started_at, ended_at, claim_token, issue_node_id";

fn image_heal_row(r: &PgRow) -> Result<ImageHeal> {
    let trigger: String = r.try_get("trigger")?;
    let state: String = r.try_get("state")?;
    Ok(ImageHeal {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_node_id: r.try_get("app_node_id")?,
        deployment_id: r.try_get("deployment_id")?,
        trigger: HealTrigger::parse(&trigger)?,
        state: HealState::parse(&state)?,
        old_digest: r.try_get("old_digest")?,
        new_digest: r.try_get("new_digest")?,
        reason: r.try_get("reason")?,
        started_at: r.try_get("started_at")?,
        ended_at: r.try_get("ended_at")?,
        claim_token: r.try_get("claim_token")?,
        issue_node_id: r.try_get("issue_node_id")?,
    })
}

const ROLLBACK_WATCH_COLUMNS: &str = "tenant_id, app_node_id, deployment_id, \
    previous_deployment_id, published_at, watch_until, migrations_applied, state, \
    crash_count, unhealthy_count, last_crashed_instance, resolved_at, reason, \
    issue_node_id, rolled_back_to_id, attempts, next_attempt_at, checked_at, claimed_until, \
    claim_token, issue_plan, issue_attempts, issue_retry_at, suggested_at, signal, \
    suggestion_issue_id, check_starts, check_failures, check_result, check_at";

/// The due watches of [`AppStore::list_active_rollback_watches`] (`$1` now, `$2` per tenant,
/// `$3` the limit): each tenant's watches checked longest ago first (at most `$2`), then the
/// overall limit, so one tenant's many due watches never keep another tenant's out and the
/// same watches never take every tick.
const DUE_WATCHES: &str = "select * from ( \
         select *, \
                row_number() over ( \
                    partition by tenant_id \
                    order by checked_at asc nulls first, published_at, deployment_id \
                ) as tenant_rank \
         from app_rollback_watches \
         where state = 'watching' \
           and (next_attempt_at is null or next_attempt_at <= $1) \
           and (claimed_until is null or claimed_until <= $1) \
     ) ranked \
     where tenant_rank <= $2 \
     order by checked_at asc nulls first, published_at asc, deployment_id asc \
     limit $3";

fn rollback_watch_row(r: &PgRow) -> Result<RollbackWatch> {
    let state_str: String = r.try_get("state")?;
    let state = RollbackWatchState::parse(&state_str)
        .ok_or_else(|| Error::Internal(format!("rollback watch in unknown state {state_str}")))?;
    Ok(RollbackWatch {
        tenant_id: r.try_get("tenant_id")?,
        app_node_id: r.try_get("app_node_id")?,
        deployment_id: r.try_get("deployment_id")?,
        previous_deployment_id: r.try_get("previous_deployment_id")?,
        published_at: r.try_get("published_at")?,
        watch_until: r.try_get("watch_until")?,
        migrations_applied: r.try_get("migrations_applied")?,
        state,
        crash_count: r.try_get("crash_count")?,
        unhealthy_count: r.try_get("unhealthy_count")?,
        last_crashed_instance: r.try_get("last_crashed_instance")?,
        resolved_at: r.try_get("resolved_at")?,
        reason: r.try_get("reason")?,
        issue_node_id: r.try_get::<Option<Uuid>, _>("issue_node_id")?.map(NodeId),
        rolled_back_to_id: r.try_get("rolled_back_to_id")?,
        attempts: r.try_get("attempts")?,
        next_attempt_at: r.try_get("next_attempt_at")?,
        checked_at: r.try_get("checked_at")?,
        claimed_until: r.try_get("claimed_until")?,
        claim_token: r.try_get("claim_token")?,
        issue_plan: r.try_get("issue_plan")?,
        issue_attempts: r.try_get("issue_attempts")?,
        issue_retry_at: r.try_get("issue_retry_at")?,
        suggested_at: r.try_get("suggested_at")?,
        signal: r.try_get("signal")?,
        suggestion_issue_id: r
            .try_get::<Option<Uuid>, _>("suggestion_issue_id")?
            .map(NodeId),
        check_starts: r.try_get("check_starts")?,
        check_failures: r.try_get("check_failures")?,
        check_result: r.try_get("check_result")?,
        check_at: r.try_get("check_at")?,
    })
}

impl PgAppStore {
    /// Applies an outbox row of a binding write after its commit; a failure leaves the row to
    /// the outbox worker (the row and the tuple never stay apart for good).
    async fn apply_outbox(&self, authz: &dyn crate::authz::Authz, tenant: TenantId, id: i64) {
        if let Some(token) =
            crate::authz::outbox::apply_after_commit(&self.pool, authz, tenant, &[id]).await
        {
            crate::authz::raise_request_floor(&token);
        }
    }
}

/// The columns of `app_bindings`, each with `prefix` (`""` or `"b."`).
fn binding_columns(prefix: &str) -> String {
    [
        "tenant_id",
        "id",
        "app_node_id",
        "deployment_id",
        "principal_id",
        "name",
        "kind::text as kind",
        "target_node_id",
        "role",
        "api",
        "scopes",
        "on_behalf_of_user",
        "granted_kind",
        "granted_by",
        "granted_obo",
        "created_at",
        "revoked_at",
        "revoke_reason",
    ]
    .iter()
    .map(|c| format!("{prefix}{c}"))
    .collect::<Vec<_>>()
    .join(", ")
}

/// The stored text of a binding role.
fn role_text(r: crate::authz::Role) -> &'static str {
    match r {
        crate::authz::Role::View => "view",
        crate::authz::Role::Comment => "comment",
        crate::authz::Role::Edit => "edit",
        crate::authz::Role::Manage => "manage",
    }
}

fn binding_row(r: &PgRow) -> Result<BindingRow> {
    let kind: String = r.try_get("kind")?;
    let role: Option<String> = r.try_get("role")?;
    let reason: Option<String> = r.try_get("revoke_reason")?;
    let role = match role.as_deref() {
        None => None,
        Some("view") => Some(crate::authz::Role::View),
        Some("edit") => Some(crate::authz::Role::Edit),
        Some(other) => {
            return Err(Error::Internal(format!("a binding with the role {other}")));
        }
    };
    Ok(BindingRow {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_node_id: r.try_get("app_node_id")?,
        deployment_id: r.try_get("deployment_id")?,
        principal_id: r.try_get("principal_id")?,
        name: r.try_get("name")?,
        kind: BindingKind::parse(&kind)
            .ok_or_else(|| Error::Internal(format!("a binding of the kind {kind}")))?,
        target_node_id: r.try_get("target_node_id")?,
        role,
        api: r.try_get("api")?,
        scopes: r.try_get("scopes")?,
        on_behalf_of_user: r.try_get("on_behalf_of_user")?,
        granted_by: Actor {
            actor: crate::actor::PrincipalRef {
                kind: r.try_get("granted_kind")?,
                id: crate::ids::PrincipalId(r.try_get("granted_by")?),
            },
            on_behalf_of: r
                .try_get::<Option<Uuid>, _>("granted_obo")?
                .map(crate::ids::UserId),
        },
        created_at: r.try_get("created_at")?,
        revoked_at: r.try_get("revoked_at")?,
        revoke_reason: match reason {
            None => None,
            Some(s) => Some(
                RevokeReason::parse(&s)
                    .ok_or_else(|| Error::Internal(format!("a binding revoked for {s}")))?,
            ),
        },
    })
}

/// A [`RetiredSlug`] from `(slug, app_name, moved_to_app_node_id)`.
fn retired_row((slug, app_name, moved_to): (String, Option<String>, Option<Uuid>)) -> RetiredSlug {
    RetiredSlug {
        slug,
        app_name,
        moved_to: moved_to.map(NodeId),
    }
}

/// A duration as the seconds of a Postgres interval (`make_interval(secs => ...)`).
fn interval_secs(d: std::time::Duration) -> f64 {
    d.as_secs_f64()
}
