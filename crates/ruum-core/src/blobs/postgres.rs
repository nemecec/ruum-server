//! The Postgres content store: uploads, downloads and versions on the tables `uploads`,
//! `versions` and `chunks` (migration 0001), with the chunks in a [`BlobStore`].
//!
//! [`PgContentStore`] implements [`Transfers`] and [`VersionStore`]. Every write runs in one
//! transaction with the row-level security setting of the tenant
//! ([`journal::postgres::begin_tenant`]): the version row, the file's `nodes` row (head, size,
//! revision, `updated_*`) and the journal entry ([`journal::postgres::append`]) commit together.
//! A `new_file` upload also inserts the file's `nodes` row and its relationships
//! (`node:<file>#parent@node:<folder>`, through [`authz::outbox`]) in the same transaction.
//!
//! Chunks are stored in the blob store before the transaction; the `chunks` rows say which
//! chunks the tenant has (`missing`) and drive garbage collection ([`super::gc`]).
//!
//! Permission checks use [`authz::require`] before the transaction (or after committing a read
//! transaction). Node responses come from the node store ([`NodeStore::get`]) after the commit, so
//! they carry the fields of the nodes area (`my_role`, ...).
//!
//! # Lock order
//!
//! Every transaction in the blobs and versions area (and `nodes::postgres::purge_root_as`) takes
//! row locks in one order, and takes every row lock before appending to the journal (whose tenant
//! sequence counter is held until commit):
//!
//! 1. Tenant limit lock (`tenants::hold::lock_for_storage`, when taken).
//! 2. `nodes` (in `id` order when locking more than one row; `for update` for the file, or
//!    `for share` for a parent folder).
//! 3. `uploads` (in `id` order when locking more than one row; `for update`).
//! 4. `versions` (in `id` order when locking more than one row; `for update` or `for key share`).
//! 5. `chunks` (in `hash` order when locking more than one row). A transaction that also writes
//!    a version or a journal entry does not lock them: chunks are marked and recorded in
//!    transactions of their own.
//! 6. Journal counter (`journal::postgres::append`).
//!
//! Maintenance ([`PgContentStore::maintain`]) expires uploads in its own transaction and prunes
//! each file in its own transaction, which locks the row of that one node before `prune`. No two
//! of these transactions of one tenant run at the same moment (`pg_try_advisory_xact_lock`): a
//! server that finds the lock taken ends its pass for the tenant. The lock is free between two
//! transactions and during the garbage collection, which locks each chunk record itself.

use super::gc::GcReport;
use super::logic::{self, check_link_may_write, version_not_found};
use super::*;
use crate::actor::PrincipalRef;
use crate::authz::{self, Authz, RelationshipUpdate, Role};
use crate::ids::PrincipalId;
use crate::journal::{self, ChangeInfo, EventType, NewEntry, Written};
use crate::nodes::{NodeKind, NodeStore};
use crate::paging::{Page, PageRequest};
use crate::tenants::Plan;
use crate::tenants::limits::{Limits, tenant_limits};
use crate::versions::policy::{self, HeadInfo, VersionMeta};
use crate::versions::{VersionFilter, VersionPolicy, VersionStore};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::HashSet;
use std::sync::Arc;
use time::Duration;
use uuid::Uuid;

type ContentWritten = Written<(Node, Version)>;

/// The Postgres content store.
pub struct PgContentStore {
    pool: PgPool,
    authz: Arc<dyn Authz>,
    nodes: Arc<dyn NodeStore>,
    blobs: Arc<dyn BlobStore>,
    signer: ContentSigner,
}

/// The columns of a version row that [`version_of`] reads.
const VERSION_COLUMNS: &str = "id, tenant_id, node_id, manifest, encoding, size_bytes, \
     content_hash, content_type, restored_from, label, actor_kind, actor, on_behalf_of, \
     created_at, updated_at";

/// The columns of an upload row that [`upload_of`] reads.
const UPLOAD_COLUMNS: &str = "id, tenant_id, node_id, base_version, parent_id, name, \
     on_conflict, content_type, size_bytes, content_hash, manifest, chunking, status::text \
     as status, actor_kind, actor, on_behalf_of, expires_at, may_coalesce";

/// What the store reads of a `nodes` row.
#[derive(Clone, Debug)]
struct NodeRow {
    id: NodeId,
    name: String,
    kind: NodeKind,
    node_type: Option<String>,
    head_version: Option<VersionId>,
    size_bytes: i64,
    trashed: bool,
    owner_id: Uuid,
    revision: i64,
}

fn hash_of(bytes: Vec<u8>) -> Result<Hash> {
    let a: [u8; 32] = bytes
        .try_into()
        .map_err(|_| Error::Internal("a stored hash is not 32 bytes".into()))?;
    Ok(Hash(a))
}

fn actor_of(row: &PgRow) -> Result<Actor> {
    Ok(Actor {
        actor: PrincipalRef {
            kind: row.try_get("actor_kind")?,
            id: PrincipalId(row.try_get::<Uuid, _>("actor")?),
        },
        on_behalf_of: row
            .try_get::<Option<Uuid>, _>("on_behalf_of")?
            .map(crate::ids::UserId),
    })
}

/// A version row: the version, its manifest and the time of its last save.
struct VersionRow {
    version: Version,
    manifest: Manifest,
    updated_at: OffsetDateTime,
}

fn version_of(row: &PgRow) -> Result<VersionRow> {
    let encoding: String = row.try_get("encoding")?;
    let format = match encoding.as_str() {
        "chunks_v1" => ManifestFormat::ChunksV1,
        other => {
            return Err(Error::Internal(format!(
                "unknown manifest encoding {other}"
            )));
        }
    };
    let manifest = Manifest::decode(format, &row.try_get::<Vec<u8>, _>("manifest")?)?;
    Ok(VersionRow {
        version: Version {
            id: VersionId(row.try_get("id")?),
            tenant_id: TenantId(row.try_get("tenant_id")?),
            node_id: NodeId(row.try_get("node_id")?),
            size_bytes: row.try_get("size_bytes")?,
            content_hash: hash_of(row.try_get("content_hash")?)?,
            content_type: row.try_get("content_type")?,
            restored_from: row
                .try_get::<Option<Uuid>, _>("restored_from")?
                .map(VersionId),
            label: row.try_get("label")?,
            actor: actor_of(row)?,
            created_at: row.try_get("created_at")?,
        },
        manifest,
        updated_at: row.try_get("updated_at")?,
    })
}

fn upload_of(row: &PgRow) -> Result<Upload> {
    let manifest = Manifest::decode(
        ManifestFormat::ChunksV1,
        &row.try_get::<Vec<u8>, _>("manifest")?,
    )?;
    let chunking: String = row.try_get("chunking")?;
    let target = match row.try_get::<Option<Uuid>, _>("node_id")? {
        Some(n) => UploadTarget::NewVersion {
            node_id: NodeId(n),
            base_version: row
                .try_get::<Option<Uuid>, _>("base_version")?
                .map(VersionId),
            coalesce: row.try_get("may_coalesce")?,
        },
        None => UploadTarget::NewFile {
            parent_id: NodeId(
                row.try_get::<Option<Uuid>, _>("parent_id")?
                    .ok_or_else(|| Error::Internal("upload without target".into()))?,
            ),
            name: row
                .try_get::<Option<String>, _>("name")?
                .unwrap_or_default(),
            on_conflict: match row.try_get::<String, _>("on_conflict")?.as_str() {
                "rename" => crate::nodes::OnConflict::Rename,
                _ => crate::nodes::OnConflict::Fail,
            },
        },
    };
    let status = match row.try_get::<String, _>("status")?.as_str() {
        "open" => UploadStatus::Open,
        "completed" => UploadStatus::Completed,
        "aborted" => UploadStatus::Aborted,
        _ => UploadStatus::Expired,
    };
    Ok(Upload {
        id: UploadId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        target,
        content_type: row.try_get("content_type")?,
        size: row.try_get::<i64, _>("size_bytes")? as u64,
        content_hash: hash_of(row.try_get("content_hash")?)?,
        chunks: manifest.chunks,
        missing: Vec::new(),
        status,
        chunking: chunking_by_id(&chunking)
            .ok_or_else(|| Error::Internal(format!("unknown chunking {chunking}")))?,
        expires_at: row.try_get("expires_at")?,
        created_by: actor_of(row)?,
    })
}

fn upload_status_of(status: &str, expires_at: OffsetDateTime, now: OffsetDateTime) -> UploadStatus {
    match status {
        "open" if expires_at <= now => UploadStatus::Expired,
        "open" => UploadStatus::Open,
        "completed" => UploadStatus::Completed,
        "aborted" => UploadStatus::Aborted,
        _ => UploadStatus::Expired,
    }
}

fn parse_node_row(row: &PgRow) -> Result<NodeRow> {
    Ok(NodeRow {
        id: NodeId(row.try_get("id")?),
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        node_type: row.try_get("type")?,
        head_version: row
            .try_get::<Option<Uuid>, _>("head_version")?
            .map(VersionId),
        size_bytes: row.try_get("size_bytes")?,
        trashed: row.try_get("trashed")?,
        owner_id: row.try_get("owner_id")?,
        revision: row.try_get("revision")?,
    })
}

async fn node_row_with(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: NodeId,
    lock_clause: &str,
) -> Result<NodeRow> {
    let sql = format!(
        "select id, name, kind, type, head_version, size_bytes, trashed_at is not null as trashed, \
         revision, owner_id from nodes where tenant_id = $1 and id = $2{lock_clause}"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.0)
        .bind(id.0)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| Error::not_found("node"))?;
    parse_node_row(&row)
}

async fn node_row(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: NodeId,
    lock: bool,
) -> Result<NodeRow> {
    node_row_with(conn, tenant, id, if lock { " for update" } else { "" }).await
}

async fn node_row_share(conn: &mut PgConnection, tenant: TenantId, id: NodeId) -> Result<NodeRow> {
    node_row_with(conn, tenant, id, " for share").await
}

/// The file `id` of the tenant: live for writes; reads of a trashed file also pass
/// [`PgContentStore::require_trashed_read`].
fn check_file(n: &NodeRow, write: bool) -> Result<()> {
    if n.kind != NodeKind::File {
        return Err(if write {
            logic::not_a_file_to_write(n.kind)
        } else {
            logic::not_a_file()
        });
    }
    if write && n.trashed {
        return Err(Error::not_found("node"));
    }
    Ok(())
}

async fn version_row(
    conn: &mut PgConnection,
    tenant: TenantId,
    node: NodeId,
    id: VersionId,
    lock: bool,
) -> Result<VersionRow> {
    let sql = format!(
        "select {VERSION_COLUMNS} from versions where tenant_id = $1 and id = $2 and node_id = $3{}",
        if lock { " for update" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.0)
        .bind(id.0)
        .bind(node.0)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(version_not_found)?;
    version_of(&row)
}

/// The version `id` of the node, or its head.
async fn version_or_head(
    conn: &mut PgConnection,
    tenant: TenantId,
    n: &NodeRow,
    id: Option<VersionId>,
) -> Result<VersionRow> {
    match id.or(n.head_version) {
        Some(v) => version_row(conn, tenant, n.id, v, false).await,
        None => Err(logic::api(
            ErrorCode::NotFound,
            "the file has no content yet",
            "upload content first (PUT /v1/nodes/{node_id}/content)",
        )),
    }
}

/// The limits of the tenant's plan, and the bytes it uses now (the sum of its file sizes).
/// The version limits are widened by the tenant's grace period after a smaller plan while it
/// holds (card PLAN-2, T-316).
async fn limits_and_usage(conn: &mut PgConnection, tenant: TenantId) -> Result<(Limits, i64)> {
    let row = sqlx::query(
        "select t.plan, t.version_grace_until, t.version_grace_days, t.version_grace_count, \
           (select count(*) from memberships m where m.tenant_id = t.id and m.role <> 'guest') \
             as members, \
           (select coalesce(sum(n.size_bytes), 0)::bigint from nodes n where n.tenant_id = t.id) \
             as used \
         from tenants t where t.id = $1",
    )
    .bind(tenant.0)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Error::not_found("tenant"))?;
    let members: i64 = row.try_get("members")?;
    Ok((
        limits_of(&row, members.max(1) as u32)?,
        row.try_get("used")?,
    ))
}

/// The limits from the plan and grace columns of a `tenants` row, for `members` members.
fn limits_of(row: &PgRow, members: u32) -> Result<Limits> {
    let plan: Plan = row.try_get("plan")?;
    let grace = crate::tenants::VersionGrace::from_columns(
        row.try_get("version_grace_until")?,
        row.try_get("version_grace_days")?,
        row.try_get("version_grace_count")?,
    );
    Ok(crate::tenants::VersionGrace::widen(
        grace.as_ref(),
        tenant_limits(plan, members),
        crate::now(),
    ))
}

/// Makes or marks the records of chunks whose objects exist. In the order of the hashes, in one
/// statement ([`logic::distinct_chunks`]).
pub(crate) async fn record_chunks(
    conn: &mut PgConnection,
    tenant: TenantId,
    chunks: &[ChunkRef],
) -> Result<()> {
    let chunks = logic::distinct_chunks(chunks);
    if chunks.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "insert into chunks (tenant_id, hash, size_bytes, last_marked_at) \
         select $1, c.hash, c.size, now() from unnest($2::bytea[], $3::int4[]) as c(hash, size) \
         order by c.hash \
         on conflict (tenant_id, hash) do update set last_marked_at = now()",
    )
    .bind(tenant.0)
    .bind(hashes_param(
        &chunks.iter().map(|c| c.hash).collect::<Vec<_>>(),
    ))
    .bind(chunks.iter().map(|c| c.size as i32).collect::<Vec<_>>())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Marks the records that exist of these chunks, so the garbage collection leaves the chunks
/// alone. Waits where the sweep deletes one of them. The first step of every write that may reuse
/// chunks ([`super::gc`], "Reuse"); commit it before you look which objects exist.
pub(crate) async fn mark_chunks(
    conn: &mut PgConnection,
    tenant: TenantId,
    hashes: &[Hash],
) -> Result<()> {
    sqlx::query(
        "update chunks c set last_marked_at = now() from ( \
             select hash from chunks where tenant_id = $1 and hash = any($2) \
             order by hash for update) l \
         where c.tenant_id = $1 and c.hash = l.hash",
    )
    .bind(tenant.0)
    .bind(hashes_param(hashes))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The files of one transaction of [`hold_heads`].
const HOLD_BATCH: usize = 200;

/// Marks and records the chunks of the heads of `files`, before a copy of them
/// ([`super::gc`], "Reuse"). In its own transactions: a copy holds the journal counter of the
/// tenant, and must not wait for `chunks` rows with it. The heads are locked against a delete and a
/// merged save while their chunks are recorded, so no record is made for a chunk that went.
pub(crate) async fn hold_heads(pool: &PgPool, tenant: TenantId, files: &[NodeId]) -> Result<()> {
    for batch in files.chunks(HOLD_BATCH) {
        let mut tx = journal::postgres::begin_tenant(pool, tenant).await?;
        let manifests: Vec<Vec<u8>> = sqlx::query_scalar(
            "select v.manifest from versions v where v.tenant_id = $1 \
             and v.encoding = 'chunks_v1' and v.id in ( \
                 select n.head_version from nodes n where n.tenant_id = $1 and n.id = any($2)) \
             order by v.id for key share of v",
        )
        .bind(tenant.0)
        .bind(batch.iter().map(|n| n.0).collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?;
        let mut chunks = Vec::new();
        for m in manifests {
            chunks.extend(Manifest::decode(ManifestFormat::ChunksV1, &m)?.chunks);
        }
        record_chunks(&mut tx, tenant, &chunks).await?;
        tx.commit().await?;
    }
    Ok(())
}

fn hashes_param(hashes: &[Hash]) -> Vec<Vec<u8>> {
    hashes.iter().map(|h| h.0.to_vec()).collect()
}

/// The hashes of `hashes` that the tenant has no `chunks` row for.
async fn missing_rows(
    conn: &mut PgConnection,
    tenant: TenantId,
    hashes: &[Hash],
) -> Result<Vec<Hash>> {
    let have: HashSet<Vec<u8>> = sqlx::query_scalar::<_, Vec<u8>>(
        "select hash from chunks where tenant_id = $1 and hash = any($2)",
    )
    .bind(tenant.0)
    .bind(hashes_param(hashes))
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    Ok(hashes
        .iter()
        .filter(|h| !have.contains(h.0.as_slice()))
        .copied()
        .collect())
}

fn change_of(e: &crate::journal::JournalEntry) -> ChangeInfo {
    ChangeInfo {
        seq: Some(e.seq),
        actor: e.actor,
        at: e.at,
    }
}

/// The columns that name a version of the same tenant through a foreign key to `versions`
/// (`(table, column)`, each next to `tenant_id`), and that hold a version from thinning and
/// retention in `PgContentStore::prune` (card APPS-STG). The candidate guard of `prune` is built
/// from this list, so a column added here is probed with no other change. A Postgres test
/// compares the list, with [`VERSION_REFERENCES_HANDLED_BY_PRUNE`], with the foreign key columns
/// of the catalog: a new foreign key to `versions` fails that test until it is listed here or
/// handled by `prune`. Static names only: they go into SQL text.
pub(crate) const VERSION_REFERENCES: &[(&str, &str)] = &[
    ("app_deployments", "version_id"),
    ("typed_nodes", "desired_version"),
    ("typed_nodes", "observed_version"),
    ("database_columns", "confirmed_version"),
];

/// The foreign key columns to `versions` that `prune` handles itself: the head
/// (`nodes.head_version`) is never pruned, and `versions.restored_from` is cleared before the
/// delete.
#[cfg(test)]
pub(crate) const VERSION_REFERENCES_HANDLED_BY_PRUNE: &[(&str, &str)] =
    &[("nodes", "head_version"), ("versions", "restored_from")];

/// The candidate guard of `prune`: the ids in `$2` that a row of the tenant `$1` names through
/// one of [`VERSION_REFERENCES`]. Each arm stays inside the tenant, as the foreign key checks
/// of the delete itself do.
fn referenced_versions_sql() -> &'static str {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let arms: Vec<String> = VERSION_REFERENCES
            .iter()
            .map(|(table, column)| {
                format!(
                    "exists (select 1 from {table} x where x.tenant_id = v.tenant_id \
                     and x.{column} = v.id)"
                )
            })
            .collect();
        format!(
            "select v.id from versions v where v.tenant_id = $1 and v.id = any($2) and ({})",
            arms.join(" or ")
        )
    });
    &SQL
}

/// The versions of the file `$2` of the tenant `$1` that a kept deployment names as its source,
/// without a foreign key (card APP-HEAL, backlog T-286; see `PgContentStore::prune`). The
/// conditions on `version_id` and `state` are those of the partial indexes of migrations 0049 and
/// 0050, so ended previews cost nothing here.
macro_rules! source_holds {
    () => {
        "select d.source_version_id from app_deployments d \
                  where d.tenant_id = $1 and d.source_node_id = $2 \
                  and d.source_version_id is not null \
                  and (d.version_id is not null or d.state in ('pending', 'running', 'ready')) \
                union all select (f->>'version_id')::uuid from app_deployments d \
                  cross join lateral jsonb_array_elements(d.source_files) f \
                  where d.tenant_id = $1 \
                  and d.source_files @> jsonb_build_array(jsonb_build_object('node_id', $2::text)) \
                  and f->>'node_id' = $2::text \
                  and (d.version_id is not null or d.state in ('pending', 'running', 'ready'))"
    };
}

impl PgContentStore {
    pub fn new(
        pool: PgPool,
        authz: Arc<dyn Authz>,
        nodes: Arc<dyn NodeStore>,
        blobs: Arc<dyn BlobStore>,
        signer: ContentSigner,
    ) -> Self {
        Self {
            pool,
            authz,
            nodes,
            blobs,
            signer,
        }
    }

    async fn require(&self, ctx: &Context, node: NodeId, role: Role) -> Result<()> {
        authz::require(&*self.authz, &*self.nodes, ctx, node, role).await
    }

    /// A read of a trashed file needs `manage` (`logic::require_trashed_read`).
    async fn require_trashed_read(&self, ctx: &Context, n: &NodeRow) -> Result<()> {
        logic::require_trashed_read(&*self.authz, &*self.nodes, ctx, n.id, n.trashed).await
    }

    /// Makes the new head version (or merges the save into the head, when `coalesce` and the
    /// version policy allow it), sets the file's head, writes the entry, and applies thinning
    /// and retention to the file. In `conn`'s transaction. Returns the version and the change.
    // The connection, the context, the file, the content and the version policy, and how the
    // version is made (`restored_from`, `coalesce`).
    #[allow(clippy::too_many_arguments)]
    async fn commit_version(
        conn: &mut PgConnection,
        ctx: &Context,
        n: &NodeRow,
        manifest: &Manifest,
        content_type: Option<String>,
        restored_from: Option<VersionId>,
        coalesce: bool,
        policy: &VersionPolicy,
    ) -> Result<(Version, ChangeInfo)> {
        let now = crate::now();
        let head = match n.head_version {
            Some(h) => Some(version_row(conn, ctx.tenant, n.id, h, true).await?),
            None => None,
        };
        let merge = coalesce
            && restored_from.is_none()
            && head.as_ref().is_some_and(|h| {
                policy::may_coalesce(
                    &HeadInfo {
                        actor: h.version.actor,
                        label: h.version.label.clone(),
                        restored_from: h.version.restored_from,
                        updated_at: h.updated_at,
                    },
                    &ctx.actor,
                    now,
                    policy,
                )
            });
        let (version, previous) = match &head {
            Some(h) if merge => {
                let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "update versions set manifest = $3, size_bytes = $4, content_hash = $5, \
                     content_type = $6, updated_at = $7 where tenant_id = $1 and id = $2 \
                     returning {VERSION_COLUMNS}"
                )))
                .bind(ctx.tenant.0)
                .bind(h.version.id.0)
                .bind(manifest.encode())
                .bind(manifest.size as i64)
                .bind(manifest.content_hash.0.to_vec())
                .bind(&content_type)
                .bind(now)
                .fetch_one(&mut *conn)
                .await?;
                let previous: Option<Uuid> = sqlx::query_scalar(
                    "select id from versions where tenant_id = $1 and node_id = $2 and id <> $3 \
                     order by created_at desc, id desc limit 1",
                )
                .bind(ctx.tenant.0)
                .bind(n.id.0)
                .bind(h.version.id.0)
                .fetch_optional(&mut *conn)
                .await?;
                (version_of(&row)?.version, previous.map(VersionId))
            }
            _ => {
                let id = VersionId::new();
                let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
                     content_hash, content_type, restored_from, actor_kind, actor, on_behalf_of, \
                     created_at, updated_at) \
                     values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13) \
                     returning {VERSION_COLUMNS}"
                )))
                .bind(id.0)
                .bind(ctx.tenant.0)
                .bind(n.id.0)
                .bind(manifest.encode())
                .bind(manifest.format.as_str())
                .bind(manifest.size as i64)
                .bind(manifest.content_hash.0.to_vec())
                .bind(&content_type)
                .bind(restored_from.map(|r| r.0))
                .bind(ctx.actor.actor.kind)
                .bind(ctx.actor.actor.id.0)
                .bind(ctx.actor.on_behalf_of.map(|u| u.0))
                .bind(now)
                .fetch_one(&mut *conn)
                .await?;
                (
                    version_of(&row)?.version,
                    head.as_ref().map(|h| h.version.id),
                )
            }
        };
        let revision: i64 = sqlx::query_scalar(
            "update nodes set head_version = $3, size_bytes = $4, revision = revision + 1, \
             updated_at = $5, updated_kind = $6, updated_by = $7, updated_obo = $8 \
             where tenant_id = $1 and id = $2 returning revision",
        )
        .bind(ctx.tenant.0)
        .bind(n.id.0)
        .bind(version.id.0)
        .bind(version.size_bytes)
        .bind(now)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_one(&mut *conn)
        .await?;
        let (event, data) = match restored_from {
            Some(_) => (
                EventType::VersionRestored,
                logic::version_restored_data(&version, previous),
            ),
            None => (
                EventType::VersionCreated,
                logic::version_created_data(&version, previous, merge),
            ),
        };
        // Lock order (module docs): prune locks `versions` before `journal::postgres::append`
        // takes the tenant's journal counter.
        Self::prune(conn, ctx.tenant, n.id, Some(version.id), policy, now).await?;
        let e = journal::postgres::append(
            conn,
            ctx,
            NewEntry {
                node_id: Some(n.id),
                revision: Some(revision),
                event,
                data,
            },
        )
        .await?;
        Ok((version, change_of(&e)))
    }

    /// Thinning and retention of one file. Returns the removed versions.
    async fn prune(
        conn: &mut PgConnection,
        tenant: TenantId,
        node: NodeId,
        head: Option<VersionId>,
        policy: &VersionPolicy,
        now: OffsetDateTime,
    ) -> Result<Vec<VersionId>> {
        let head = match head {
            Some(h) => Some(h),
            None => sqlx::query_scalar::<_, Option<Uuid>>(
                "select head_version from nodes where tenant_id = $1 and id = $2",
            )
            .bind(tenant.0)
            .bind(node.0)
            .fetch_optional(&mut *conn)
            .await?
            .flatten()
            .map(VersionId),
        };
        // A version is held when it is an app release (`app_release_v1`: the rollback list, card
        // W-2s, also without its deployment row) or when a row about this node names it: a
        // deployment of this app, this typed node's desired or observed manifest, a confirmed
        // column of this database (card APPS-STG). Deleting a named version would break that
        // row's foreign key, and the error rolled back the whole maintenance pass of a tenant
        // with a live app on staging every hour. A held version is never pruned, takes no
        // thinning bucket and does not count against `keep_count`. The node's own rows are read
        // by the indexes of those tables (`app_deployments_app_idx`, the primary keys of
        // `typed_nodes` and `database_columns`), once per node.
        //
        // A version is also held when a kept deployment names it as its source (card APP-HEAL,
        // backlog T-286; no foreign key): the file version of a `file` source
        // (`source_version_id`, index `app_deployments_source_node_idx`) or a file of a folder
        // source (`source_files`, GIN index `app_deployments_source_files_idx`). Kept: a release
        // of the release history (it has an app version: the versions a rollback offers) or a
        // preview that has not ended. So `AppDeployment.source` of those never names a version
        // that is gone. An ended preview's source is a record only and may be pruned.
        let rows = sqlx::query(concat!(
            "select v.id, v.created_at, v.label is not null as labeled, \
             (v.encoding = 'app_release_v1' or v.id in ( \
                select d.version_id from app_deployments d where d.tenant_id = $1 \
                  and d.app_node_id = $2 and d.version_id is not null \
                union all select t.desired_version from typed_nodes t \
                  where t.tenant_id = $1 and t.node_id = $2 \
                union all select t.observed_version from typed_nodes t \
                  where t.tenant_id = $1 and t.node_id = $2 and t.observed_version is not null \
                union all select c.confirmed_version from database_columns c \
                  where c.tenant_id = $1 and c.node_id = $2 and c.confirmed_version is not null \
                union all ",
            source_holds!(),
            " \
             )) is true as held \
             from versions v where v.tenant_id = $1 and v.node_id = $2"
        ))
        .bind(tenant.0)
        .bind(node.0)
        .fetch_all(&mut *conn)
        .await?;
        let mut metas = Vec::with_capacity(rows.len());
        for r in &rows {
            let id = VersionId(r.try_get("id")?);
            metas.push(VersionMeta {
                id,
                created_at: r.try_get("created_at")?,
                labeled: r.try_get("labeled")?,
                is_head: Some(id) == head,
                held: r.try_get("held")?,
            });
        }
        // A guard for a row about another node that names a version of this one (no such row
        // is written today): the policy's candidates are probed against every foreign key to
        // `versions` (`referenced_versions_sql`, built from `VERSION_REFERENCES`, which a
        // Postgres test compares with the catalog; the head is never pruned and `restored_from`
        // is cleared below). A referenced candidate is marked held and the policy runs again;
        // each round holds one more version at least, so the loop ends. Only candidates are
        // probed: the referencing columns have no index of their own.
        let gone = loop {
            let gone = policy::prunable(&metas, policy, now);
            if gone.is_empty() {
                return Ok(gone);
            }
            let ids: Vec<Uuid> = gone.iter().map(|v| v.0).collect();
            // The candidates are locked before the rows that name them are read again: a
            // deployment inserted since the first read (it holds a key share lock on the
            // versions it was made from, `insert_deployment_of_source`) has committed by then
            // and is seen, and a later one finds the candidates locked and is refused.
            sqlx::query(
                "select id from versions where tenant_id = $1 and id = any($2) \
                 order by id for update",
            )
            .bind(tenant.0)
            .bind(&ids)
            .execute(&mut *conn)
            .await?;
            // A static string: the names come from `VERSION_REFERENCES`, never from input.
            let mut referenced: HashSet<Uuid> =
                sqlx::query_scalar::<_, Uuid>(referenced_versions_sql())
                    .bind(tenant.0)
                    .bind(&ids)
                    .fetch_all(&mut *conn)
                    .await?
                    .into_iter()
                    .collect();
            referenced.extend(
                sqlx::query_scalar::<_, Uuid>(concat!(
                    "select v.id from versions v where v.tenant_id = $1 and v.id = any($3) \
                     and v.id in (",
                    source_holds!(),
                    ")"
                ))
                .bind(tenant.0)
                .bind(node.0)
                .bind(&ids)
                .fetch_all(&mut *conn)
                .await?,
            );
            if referenced.is_empty() {
                break gone;
            }
            for m in metas.iter_mut().filter(|m| referenced.contains(&m.id.0)) {
                m.held = true;
            }
        };
        let ids: Vec<Uuid> = gone.iter().map(|v| v.0).collect();
        sqlx::query(
            "update versions set restored_from = null where tenant_id = $1 and restored_from = any($2)",
        )
        .bind(tenant.0)
        .bind(&ids)
        .execute(&mut *conn)
        .await?;
        sqlx::query("delete from versions where tenant_id = $1 and id = any($2)")
            .bind(tenant.0)
            .bind(&ids)
            .execute(&mut *conn)
            .await?;
        Ok(gone)
    }

    /// The policy of the tenant's plan.
    async fn policy(
        conn: &mut PgConnection,
        tenant: TenantId,
    ) -> Result<(VersionPolicy, Limits, i64)> {
        let (limits, used) = limits_and_usage(conn, tenant).await?;
        Ok((VersionPolicy::from_limits(&limits), limits, used))
    }

    /// The version policy of the tenant's plan, from the `tenants` row alone. Maintenance reads it
    /// for each file, so it counts no members and sums no sizes: the version limits of a plan do
    /// not depend on them.
    async fn retention_policy(conn: &mut PgConnection, tenant: TenantId) -> Result<VersionPolicy> {
        let row = sqlx::query(
            "select plan, version_grace_until, version_grace_days, version_grace_count \
             from tenants where id = $1",
        )
        .bind(tenant.0)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| Error::not_found("tenant"))?;
        Ok(VersionPolicy::from_limits(&limits_of(&row, 1)?))
    }

    /// Inserts the `nodes` row of a new file (with ` (n)` for `rename`), its relationships
    /// through the outbox and its `node.created` entry. Returns the row and the outbox row.
    async fn insert_file(
        conn: &mut PgConnection,
        ctx: &Context,
        parent: &NodeRow,
        name: &str,
        on_conflict: crate::nodes::OnConflict,
        content_type: Option<&str>,
    ) -> Result<(NodeRow, i64)> {
        let owner = ctx
            .actor
            .effective_user()
            .map(|u| u.0)
            .unwrap_or(parent.owner_id);
        let id = NodeId::new();
        // Again here: a server of the release before card FILES-SAFE stored the name of an open
        // upload as it was sent.
        let name = &crate::nodes::validate_name(name)?;
        let mut candidate = name.to_string();
        let mut n = 2;
        loop {
            sqlx::query("savepoint ruum_insert_file")
                .execute(&mut *conn)
                .await?;
            let r = sqlx::query(
                "insert into nodes (id, tenant_id, parent_id, name, kind, type, owner_id, \
                 created_kind, created_by, created_obo, updated_kind, updated_by, updated_obo) \
                 values ($1, $2, $3, $4, 'file', $5, $6, $7, $8, $9, $7, $8, $9)",
            )
            .bind(id.0)
            .bind(ctx.tenant.0)
            .bind(parent.id.0)
            .bind(&candidate)
            .bind(content_type)
            .bind(owner)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .execute(&mut *conn)
            .await;
            match r {
                Ok(_) => {
                    sqlx::query("release savepoint ruum_insert_file")
                        .execute(&mut *conn)
                        .await?;
                    break;
                }
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                    sqlx::query("rollback to savepoint ruum_insert_file")
                        .execute(&mut *conn)
                        .await?;
                    if on_conflict == crate::nodes::OnConflict::Fail || n > 1000 {
                        return Err(logic::api(
                            ErrorCode::NameTaken,
                            format!("the name `{name}` is taken in this folder"),
                            "pick another name, or set on_conflict to rename",
                        ));
                    }
                    candidate = logic::numbered_name(name, n);
                    n += 1;
                }
                Err(sqlx::Error::Database(e)) if e.is_check_violation() => {
                    sqlx::query("rollback to savepoint ruum_insert_file")
                        .execute(&mut *conn)
                        .await?;
                    return Err(logic::validation(
                        "the name is not valid (it must be in Unicode NFC)",
                        "normalise the name to NFC",
                    ));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let outbox = authz::outbox::enqueue(
            conn,
            ctx.tenant,
            &[RelationshipUpdate::Touch(authz::tuples::node_parent(
                id, parent.id,
            ))],
        )
        .await?;
        journal::postgres::append(
            conn,
            ctx,
            NewEntry {
                node_id: Some(id),
                revision: Some(1),
                event: EventType::NodeCreated,
                data: logic::node_created_data(parent.id, &candidate, content_type),
            },
        )
        .await?;
        Ok((
            NodeRow {
                id,
                name: candidate,
                kind: NodeKind::File,
                node_type: content_type.map(str::to_string),
                head_version: None,
                size_bytes: 0,
                trashed: false,
                owner_id: owner,
                revision: 1,
            },
            outbox,
        ))
    }

    /// The upload `id` of the caller. An open upload past its expiry becomes `expired`.
    async fn own_upload(
        &self,
        conn: &mut PgConnection,
        ctx: &Context,
        id: UploadId,
    ) -> Result<Upload> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {UPLOAD_COLUMNS} from uploads where tenant_id = $1 and id = $2 \
             and actor_kind = $3 and actor = $4 and on_behalf_of is not distinct from $5"
        )))
        .bind(ctx.tenant.0)
        .bind(id.0)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(logic::upload_not_found)?;
        let mut u = upload_of(&row)?;
        if u.status == UploadStatus::Open && u.expires_at <= crate::now() {
            sqlx::query(
                "update uploads set status = 'expired' where tenant_id = $1 and id = $2 \
                 and status = 'open'",
            )
            .bind(ctx.tenant.0)
            .bind(id.0)
            .execute(&mut *conn)
            .await?;
            u.status = UploadStatus::Expired;
        }
        Ok(u)
    }

    /// Cuts `data` into chunks and stores them so that a garbage collection at the same time takes
    /// none of them ([`super::gc`], "Reuse"). The records are committed here, before the version:
    /// when the write is refused later, the chunks have records and the collection finds them.
    async fn store_content(
        &self,
        tenant: TenantId,
        data: &Bytes,
        content_type: Option<&str>,
    ) -> Result<Manifest> {
        let manifest = logic::cut_data(data, content_type);
        let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
        mark_chunks(&mut tx, tenant, &logic::distinct(&manifest.chunks)).await?;
        tx.commit().await?;
        logic::store_missing(&*self.blobs, tenant, data, &manifest).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
        record_chunks(&mut tx, tenant, &manifest.chunks).await?;
        tx.commit().await?;
        Ok(manifest)
    }

    async fn node_response(&self, ctx: &Context, id: NodeId) -> Result<Node> {
        self.nodes.get(ctx, id).await
    }

    async fn try_maintain_lock(conn: &mut PgConnection, tenant: TenantId) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "select pg_try_advisory_xact_lock(hashtextextended('ruum.blobs.maintain:' || $1::text, 0))",
        )
        .bind(tenant.0)
        .fetch_one(&mut *conn)
        .await?)
    }

    async fn list_version_rows(
        conn: &mut PgConnection,
        tenant: TenantId,
        node: NodeId,
        filter: &VersionFilter,
        after: Option<(OffsetDateTime, VersionId)>,
        limit: i64,
    ) -> Result<Vec<PgRow>> {
        Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {VERSION_COLUMNS} from versions where tenant_id = $1 and node_id = $2 \
             and ($3::principal_kind is null or actor_kind = $3) \
             and ($4::boolean is null or (label is not null) = $4) \
             and ($5::timestamptz is null or (created_at, id) < ($5, $6)) \
             order by created_at desc, id desc limit $7"
        )))
        .bind(tenant.0)
        .bind(node.0)
        .bind(filter.actor_kind)
        .bind(filter.labeled)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id.0))
        .bind(limit + 1)
        .fetch_all(&mut *conn)
        .await?)
    }

    /// Expires old uploads, applies retention to every file of the tenant in small batches, and
    /// collects garbage. For a maintenance job (`run_maintenance`). Each transaction takes the
    /// advisory lock of the tenant; when another server has it, this pass ends (module docs).
    pub async fn maintain(&self, tenant: TenantId, grace: Duration) -> Result<GcReport> {
        const MAINTAIN_FILE_BATCH: i64 = 100;
        let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
        if !Self::try_maintain_lock(&mut tx, tenant).await? {
            tx.commit().await?;
            return Ok(GcReport::default());
        }
        sqlx::query(
            "update uploads u set status = 'expired' from ( \
                 select id from uploads where tenant_id = $1 and status = 'open' \
                 and expires_at <= now() order by id asc for update \
             ) l where u.tenant_id = $1 and u.id = l.id",
        )
        .bind(tenant.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        // Files with a version besides the head, in batches of IDs. Each file has its own
        // transaction: maintenance never holds the row of one node while it waits for another.
        let mut after = Uuid::nil();
        loop {
            let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
            // App releases are not thinned: a deployment row names its version, and the release
            // history is the rollback list (card W-2s).
            let files: Vec<Uuid> = sqlx::query_scalar(
                "select distinct v.node_id from versions v \
                 join nodes n on n.tenant_id = v.tenant_id and n.id = v.node_id \
                 where v.tenant_id = $1 and v.encoding <> 'app_release_v1' \
                 and v.id is distinct from n.head_version and v.node_id > $2 \
                 order by v.node_id limit $3",
            )
            .bind(tenant.0)
            .bind(after)
            .bind(MAINTAIN_FILE_BATCH)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            let Some(&last) = files.last() else {
                break;
            };
            after = last;
            for f in files {
                let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
                if !Self::try_maintain_lock(&mut tx, tenant).await? {
                    tx.commit().await?;
                    return Ok(GcReport::default());
                }
                // Lock order (module docs): the node before its versions.
                let head: Option<Option<Uuid>> = sqlx::query_scalar(
                    "select head_version from nodes where tenant_id = $1 and id = $2 \
                     for no key update",
                )
                .bind(tenant.0)
                .bind(f)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(head) = head {
                    // For each file, so a plan change counts from the next file on.
                    let policy = Self::retention_policy(&mut tx, tenant).await?;
                    let head = head.map(VersionId);
                    Self::prune(&mut tx, tenant, NodeId(f), head, &policy, crate::now()).await?;
                }
                tx.commit().await?;
            }
        }
        self.collect_garbage(tenant, grace).await
    }

    /// Every chunk that the tenant still uses (the mark of the garbage collection): the chunk
    /// lists of file versions (`chunks_v1`), of open uploads, of app releases (`app_release_v1`:
    /// the archive chunk list of the canonical JSON, decision 0006-2) and of the deployments
    /// whose archive may still be deployed again (live deployments and their earlier releases,
    /// and previews that have not ended: `app_deployments.archive_chunks`, card W-2s, P-60).
    /// Versions of other encodings (`typed_manifest_v1`) hold no chunks. A list that does not
    /// decode stops the collection (it never frees a chunk it could not read).
    async fn live_chunks(conn: &mut PgConnection, tenant: TenantId) -> Result<HashSet<Hash>> {
        let rows = sqlx::query(
            "select encoding, manifest from versions where tenant_id = $1 \
             union all select 'chunks_v1', manifest from uploads where tenant_id = $1 \
             and status = 'open' and expires_at > now() \
             union all select 'chunks_v1', archive_chunks from app_deployments \
             where tenant_id = $1 and (environment = 'live' \
             or state in ('pending', 'running', 'ready'))",
        )
        .bind(tenant.0)
        .fetch_all(&mut *conn)
        .await?;
        let mut live: HashSet<Hash> = HashSet::new();
        for r in rows {
            let encoding: String = r.try_get(0)?;
            let bytes: Vec<u8> = r.try_get(1)?;
            let chunks = match encoding.as_str() {
                "chunks_v1" if bytes.is_empty() => continue,
                "chunks_v1" => bytes,
                "app_release_v1" => {
                    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
                        Error::Internal(format!("an app release version is not JSON: {e}"))
                    })?;
                    let hex = v
                        .pointer("/archive/chunks")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            Error::Internal("an app release version has no chunk list".into())
                        })?;
                    let chunks = hex::decode(hex).map_err(|e| {
                        Error::Internal(format!("the chunk list of an app release: {e}"))
                    })?;
                    if chunks.is_empty() {
                        continue;
                    }
                    chunks
                }
                _ => continue,
            };
            let m = Manifest::decode(ManifestFormat::ChunksV1, &chunks)?;
            live.extend(m.chunks.iter().map(|c| c.hash));
        }
        Ok(live)
    }

    /// Garbage collection of the tenant's chunks (mark and sweep with a grace period; the rule
    /// is in [`super::gc`]).
    pub async fn collect_garbage(&self, tenant: TenantId, grace: Duration) -> Result<GcReport> {
        let cutoff = crate::now() - grace;
        let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let live = Self::live_chunks(&mut tx, tenant).await?;
        let candidates: Vec<Vec<u8>> = sqlx::query_scalar(
            "select hash from chunks where tenant_id = $1 and created_at < $2 \
             and coalesce(last_marked_at, created_at) < $2",
        )
        .bind(tenant.0)
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;
        let n_live: i64 = sqlx::query_scalar(
            "select count(*) from chunks where tenant_id = $1 and hash = any($2)",
        )
        .bind(tenant.0)
        .bind(hashes_param(&live.iter().copied().collect::<Vec<_>>()))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut deleted = 0;
        for h in candidates {
            let h = hash_of(h)?;
            if live.contains(&h) {
                continue;
            }
            // The candidates were read a while ago: a write may use the chunk again since. The
            // record is locked and its times are checked again, and the lock holds until the
            // object and the record are gone (card FILES-SAFE, FILES-4; `super::gc`, "Reuse").
            let mut tx = journal::postgres::begin_tenant(&self.pool, tenant).await?;
            // The transaction is idle while the object store deletes. Without this a slow delete
            // could lose the lock, and a write could then reuse the chunk that goes.
            crate::db_pool::hold_while_idle(&mut tx).await?;
            let still_old: Option<i32> = sqlx::query_scalar(
                "select 1 from chunks where tenant_id = $1 and hash = $2 and created_at < $3 \
                 and coalesce(last_marked_at, created_at) < $3 for update",
            )
            .bind(tenant.0)
            .bind(h.0.to_vec())
            .bind(cutoff)
            .fetch_optional(&mut *tx)
            .await?;
            if still_old.is_none() {
                tx.commit().await?;
                continue;
            }
            self.blobs.delete_chunk(tenant, h).await?;
            sqlx::query("delete from chunks where tenant_id = $1 and hash = $2")
                .bind(tenant.0)
                .bind(h.0.to_vec())
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            deleted += 1;
        }
        Ok(GcReport {
            live: n_live as usize,
            deleted,
        })
    }

    /// Waits `first`, runs [`PgContentStore::maintain`] for every tenant, then again every `every`.
    pub async fn run_maintenance(
        self: Arc<Self>,
        first: std::time::Duration,
        every: std::time::Duration,
        grace: Duration,
    ) {
        tokio::time::sleep(first).await;
        loop {
            let mut after = Uuid::nil();
            loop {
                match self.tenants_after(after).await {
                    Ok(tenants) => {
                        let Some(&last) = tenants.last() else {
                            break;
                        };
                        after = last.0;
                        for t in tenants {
                            if let Err(e) = self.maintain(t, grace).await {
                                tracing::warn!(tenant = %t, error = %e, "content maintenance failed");
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "content maintenance: no tenant list");
                        break;
                    }
                }
            }
            tokio::time::sleep(every).await;
        }
    }

    async fn tenants_after(&self, after: Uuid) -> Result<Vec<TenantId>> {
        const TENANT_PAGE: i64 = 500;
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await?;
        let ids: Vec<Uuid> =
            sqlx::query_scalar("select id from tenants where id > $1 order by id limit $2")
                .bind(after)
                .bind(TENANT_PAGE)
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(ids.into_iter().map(TenantId).collect())
    }

    fn content(
        &self,
        tenant: TenantId,
        name: String,
        v: VersionRow,
        range: Option<ByteRange>,
    ) -> Content {
        Content {
            node_id: v.version.node_id,
            name,
            version_id: v.version.id,
            total_size: v.manifest.size,
            range,
            content_type: v
                .version
                .content_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into()),
            content_hash: v.manifest.content_hash,
            body: logic::stream_chunks(self.blobs.clone(), tenant, v.manifest.chunks, range),
        }
    }
}

/// Gives the file `to`, a new copy of the file `from`, one version with the content of `from`'s
/// head (the chunks are shared, nothing is copied in object storage), and writes
/// `version.created`. Runs in the caller's transaction (the nodes area calls it from
/// `copyNode`, after it inserted the row of `to`). `None` when `from` has no content. The caller
/// ran [`hold_heads`] for `from` before the transaction; a head that came since then with chunks
/// that nothing marked lately is refused (`409`), because a garbage collection at the same time may
/// take them.
pub async fn copy_head(
    conn: &mut PgConnection,
    ctx: &Context,
    from: NodeId,
    to: NodeId,
) -> Result<Option<Version>> {
    let src = node_row(conn, ctx.tenant, from, false).await?;
    let Some(head) = src.head_version else {
        return Ok(None);
    };
    let v = version_row(conn, ctx.tenant, from, head, false).await?;
    let hashes = logic::distinct(&v.manifest.chunks);
    let fresh: i64 = sqlx::query_scalar(
        "select count(*) from chunks where tenant_id = $1 and hash = any($2) \
         and coalesce(last_marked_at, created_at) > $3",
    )
    .bind(ctx.tenant.0)
    .bind(hashes_param(&hashes))
    .bind(crate::now() - super::gc::COPY_MARK_FRESH)
    .fetch_one(&mut *conn)
    .await?;
    if fresh != hashes.len() as i64 {
        return Err(logic::send_again(
            ErrorCode::Conflict,
            "a file changed while it was copied",
            "copy again",
        ));
    }
    let dst = node_row(conn, ctx.tenant, to, true).await?;
    let policy = VersionPolicy::default();
    let (version, _) = PgContentStore::commit_version(
        conn,
        ctx,
        &dst,
        &v.manifest,
        v.version.content_type,
        None,
        true,
        &policy,
    )
    .await?;
    Ok(Some(version))
}

#[async_trait]
impl Transfers for PgContentStore {
    async fn create_upload(&self, ctx: &Context, mut req: NewUpload) -> Result<Upload> {
        check_link_may_write(ctx)?;
        let params = logic::check_new_upload(&req)?;
        let target_node = match &mut req.target {
            UploadTarget::NewVersion { node_id, .. } => *node_id,
            UploadTarget::NewFile {
                parent_id, name, ..
            } => {
                // The name as it is stored: in NFC (card FILES-SAFE, FILES-11). A client sends
                // the name of its disk, and a bad name must fail before the bytes are sent.
                *name = crate::nodes::validate_name(name)?;
                *parent_id
            }
        };
        self.require(ctx, target_node, Role::Edit).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        // Lock order (module docs): the new upload refers to the node, so the node is locked
        // (against its deletion only) before the chunks are marked.
        let n = node_row_with(&mut tx, ctx.tenant, target_node, " for key share").await?;
        let old_size = match &req.target {
            UploadTarget::NewVersion { .. } => {
                check_file(&n, true)?;
                n.size_bytes
            }
            UploadTarget::NewFile { .. } => {
                if n.kind != NodeKind::Folder || n.trashed {
                    return Err(logic::not_a_folder_for(n.kind));
                }
                0
            }
        };
        let (limits, used) = limits_and_usage(&mut tx, ctx.tenant).await?;
        logic::check_limits(&limits, used, old_size, req.size)?;
        let hashes = logic::distinct(&req.chunks);
        mark_chunks(&mut tx, ctx.tenant, &hashes).await?;
        let manifest = Manifest {
            format: ManifestFormat::ChunksV1,
            chunking: params.id.to_string(),
            chunks: req.chunks.clone(),
            size: req.size,
            content_hash: req.content_hash,
        };
        let id = UploadId::new();
        let expires_at = crate::now() + Duration::hours(UPLOAD_HOURS);
        let (node_id, base, parent, name, on_conflict, coalesce) = match &req.target {
            UploadTarget::NewVersion {
                node_id,
                base_version,
                coalesce,
            } => (
                Some(node_id.0),
                base_version.map(|v| v.0),
                None,
                None,
                "fail",
                *coalesce,
            ),
            UploadTarget::NewFile {
                parent_id,
                name,
                on_conflict,
            } => (
                None,
                None,
                Some(parent_id.0),
                Some(name.clone()),
                match on_conflict {
                    crate::nodes::OnConflict::Fail => "fail",
                    crate::nodes::OnConflict::Rename => "rename",
                },
                true,
            ),
        };
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into uploads (id, tenant_id, node_id, base_version, parent_id, name, on_conflict, \
             content_type, size_bytes, content_hash, manifest, chunking, actor_kind, actor, \
             on_behalf_of, expires_at, may_coalesce) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17) \
             returning {UPLOAD_COLUMNS}"
        )))
        .bind(id.0)
        .bind(ctx.tenant.0)
        .bind(node_id)
        .bind(base)
        .bind(parent)
        .bind(name)
        .bind(on_conflict)
        .bind(&req.content_type)
        .bind(req.size as i64)
        .bind(req.content_hash.0.to_vec())
        .bind(manifest.encode())
        .bind(params.id.as_ref())
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(expires_at)
        .bind(coalesce)
        .fetch_one(&mut *tx)
        .await?;
        let mut up = upload_of(&row)?;
        up.missing = missing_rows(&mut tx, ctx.tenant, &hashes).await?;
        tx.commit().await?;
        Ok(up)
    }

    async fn get_upload(&self, ctx: &Context, id: UploadId) -> Result<Upload> {
        check_link_may_write(ctx)?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let mut up = self.own_upload(&mut tx, ctx, id).await?;
        up.missing = missing_rows(&mut tx, ctx.tenant, &logic::distinct(&up.chunks)).await?;
        tx.commit().await?;
        Ok(up)
    }

    async fn put_chunk(&self, ctx: &Context, id: UploadId, hash: Hash, data: Bytes) -> Result<()> {
        check_link_may_write(ctx)?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let up = self.own_upload(&mut tx, ctx, id).await?;
        tx.commit().await?;
        if up.status != UploadStatus::Open {
            return Err(logic::upload_not_open(up.status));
        }
        let target_node = match &up.target {
            UploadTarget::NewVersion { node_id, .. } => *node_id,
            UploadTarget::NewFile { parent_id, .. } => *parent_id,
        };
        self.require(ctx, target_node, Role::Edit).await?;
        {
            let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
            let n = node_row(&mut tx, ctx.tenant, target_node, false).await?;
            match &up.target {
                UploadTarget::NewVersion { .. } => check_file(&n, true)?,
                UploadTarget::NewFile { .. } => {
                    if n.kind != NodeKind::Folder || n.trashed {
                        return Err(logic::not_a_folder_for(n.kind));
                    }
                }
            }
            tx.commit().await?;
        }
        logic::check_chunk(&up.chunks, hash, &data)?;
        let size = data.len() as u32;
        self.blobs.put_chunk(ctx.tenant, hash, data).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        record_chunks(&mut tx, ctx.tenant, &[ChunkRef { hash, size }]).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn complete_upload_checked(
        &self,
        ctx: &Context,
        id: UploadId,
        seen: Option<i64>,
        if_revision: Option<i64>,
    ) -> Result<ContentWritten> {
        check_link_may_write(ctx)?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let up = self.own_upload(&mut tx, ctx, id).await?;
        tx.commit().await?;
        if up.status != UploadStatus::Open {
            return Err(logic::upload_not_open(up.status));
        }
        let target_node = match &up.target {
            UploadTarget::NewVersion { node_id, .. } => *node_id,
            UploadTarget::NewFile { parent_id, .. } => *parent_id,
        };
        // Check write access before reading stored chunks from the blob store.
        self.require(ctx, target_node, Role::Edit).await?;
        let manifest = Manifest {
            format: ManifestFormat::ChunksV1,
            chunking: up.chunking.id.to_string(),
            chunks: up.chunks.clone(),
            size: up.size,
            content_hash: up.content_hash,
        };
        if let Err((e, gone)) = logic::verify_content(&*self.blobs, ctx.tenant, &manifest).await {
            if !gone.is_empty() {
                let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
                sqlx::query(
                    "delete from chunks c using ( \
                         select hash from chunks where tenant_id = $1 and hash = any($2) \
                         order by hash for update \
                     ) l where c.tenant_id = $1 and c.hash = l.hash",
                )
                .bind(ctx.tenant.0)
                .bind(hashes_param(&gone))
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
            return Err(e);
        }
        // Again: the read of a large upload takes a while, and the access may end meanwhile.
        self.require(ctx, target_node, Role::Edit).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        // Lock order (module docs): limit lock -> `nodes` -> `uploads` -> `versions` -> journal.
        // The limit lock first (shared): the limits are checked again below, and a plan change
        // waits for this commit or this commit reads its plan (card PLAN-2, T-314).
        crate::tenants::hold::lock_for_storage(&mut tx, ctx.tenant).await?;
        let locked_target = match &up.target {
            UploadTarget::NewVersion { node_id, .. } => {
                node_row(&mut tx, ctx.tenant, *node_id, true).await?
            }
            UploadTarget::NewFile { parent_id, .. } => {
                node_row_share(&mut tx, ctx.tenant, *parent_id).await?
            }
        };
        // Lock the upload row, so two completions of one upload never both make a version.
        let up_row: Option<(String, OffsetDateTime)> = sqlx::query_as(
            "select status::text, expires_at from uploads where tenant_id = $1 and id = $2 \
             for update",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((status, expires_at)) = up_row else {
            return Err(logic::upload_not_found());
        };
        let status = upload_status_of(&status, expires_at, crate::now());
        if status != UploadStatus::Open {
            return Err(logic::upload_not_open(status));
        }
        let (policy, limits, used) = Self::policy(&mut tx, ctx.tenant).await?;
        let mut outbox = None;
        let n = match &up.target {
            UploadTarget::NewVersion { base_version, .. } => {
                check_file(&locked_target, true)?;
                if if_revision.is_some_and(|r| r != locked_target.revision) {
                    return Err(logic::precondition_failed());
                }
                if base_version.is_some() && *base_version != locked_target.head_version {
                    return Err(logic::version_mismatch());
                }
                // Check file size and storage limits again under the limit lock: the check of
                // `create_upload` ran before the bytes came, maybe under another plan.
                logic::check_limits(&limits, used, locked_target.size_bytes, manifest.size)?;
                locked_target
            }
            UploadTarget::NewFile {
                name, on_conflict, ..
            } => {
                if locked_target.kind != NodeKind::Folder || locked_target.trashed {
                    return Err(logic::not_a_folder_for(locked_target.kind));
                }
                logic::check_limits(&limits, used, 0, manifest.size)?;
                let (n, o) = Self::insert_file(
                    &mut tx,
                    ctx,
                    &locked_target,
                    name,
                    *on_conflict,
                    up.content_type.as_deref(),
                )
                .await?;
                outbox = Some(o);
                n
            }
        };
        let (version, change) = Self::commit_version(
            &mut tx,
            ctx,
            &n,
            &manifest,
            up.content_type.clone(),
            None,
            match &up.target {
                UploadTarget::NewVersion {
                    coalesce,
                    base_version,
                    ..
                } => {
                    if_revision.is_none()
                        && logic::may_join_head(*coalesce, *base_version)
                        && seen.is_none_or(|r| r == n.revision)
                }
                UploadTarget::NewFile { .. } => true,
            },
            &policy,
        )
        .await?;
        sqlx::query(
            "update uploads set status = 'completed', result_version = $3, completed_at = now() \
             where tenant_id = $1 and id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .bind(version.id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        crate::identity::idempotency::store_committed();
        if let Some(o) = outbox {
            authz::outbox::apply_after_commit(&self.pool, &*self.authz, ctx.tenant, &[o]).await;
        }
        let node = self.node_response(ctx, n.id).await?;
        Ok(Written {
            value: (node, version),
            change,
        })
    }

    async fn abort_upload(&self, ctx: &Context, id: UploadId) -> Result<()> {
        check_link_may_write(ctx)?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let up = self.own_upload(&mut tx, ctx, id).await?;
        if up.status == UploadStatus::Open {
            // A completion that commits meanwhile wins.
            sqlx::query(
                "update uploads set status = 'aborted' where tenant_id = $1 and id = $2 \
                 and status = 'open'",
            )
            .bind(ctx.tenant.0)
            .bind(id.0)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn open_content(
        &self,
        ctx: &Context,
        node: NodeId,
        version: Option<VersionId>,
        range: Option<ByteRange>,
    ) -> Result<Content> {
        self.require(ctx, node, Role::View).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, false).await?;
        check_file(&n, false)?;
        let v = match version_or_head(&mut tx, ctx.tenant, &n, version).await {
            Ok(v) => Ok(v),
            Err(e @ Error::Api(_)) => Err(e),
            Err(e) => return Err(e),
        };
        tx.commit().await?;
        self.require_trashed_read(ctx, &n).await?;
        let v = v?;
        let range = logic::resolve_range(range, v.manifest.size)?;
        Ok(self.content(ctx.tenant, n.name, v, range))
    }

    async fn put_content_with(
        &self,
        ctx: &Context,
        node: NodeId,
        data: Bytes,
        content_type: Option<String>,
        if_version: Option<VersionId>,
        coalesce: bool,
    ) -> Result<ContentWritten> {
        check_link_may_write(ctx)?;
        logic::check_content_type(content_type.as_deref())?;
        self.require(ctx, node, Role::Edit).await?;
        if data.len() > MAX_PUT_CONTENT_BYTES {
            return Err(logic::payload_too_large(MAX_PUT_CONTENT_BYTES as i64));
        }
        // Check the precondition and the limits before the chunks are stored.
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, false).await?;
        check_file(&n, true)?;
        if if_version.is_some() && if_version != n.head_version {
            return Err(logic::precondition_failed());
        }
        let (_, limits, used) = Self::policy(&mut tx, ctx.tenant).await?;
        logic::check_limits(&limits, used, n.size_bytes, data.len() as u64)?;
        let old_type = match n.head_version {
            Some(h) => {
                version_row(&mut tx, ctx.tenant, node, h, false)
                    .await?
                    .version
                    .content_type
            }
            None => None,
        };
        tx.commit().await?;
        let content_type = content_type.or(old_type).or(n.node_type.clone());
        let manifest = self
            .store_content(ctx.tenant, &data, content_type.as_deref())
            .await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        // The limit lock first (shared), then the limits again (card PLAN-2, T-314).
        crate::tenants::hold::lock_for_storage(&mut tx, ctx.tenant).await?;
        let (policy, limits, used) = Self::policy(&mut tx, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, true).await?;
        check_file(&n, true)?;
        if if_version.is_some() && if_version != n.head_version {
            return Err(logic::precondition_failed());
        }
        logic::check_limits(&limits, used, n.size_bytes, data.len() as u64)?;
        let (version, change) = Self::commit_version(
            &mut tx,
            ctx,
            &n,
            &manifest,
            content_type,
            None,
            logic::may_join_head(coalesce, if_version),
            &policy,
        )
        .await?;
        tx.commit().await?;
        crate::identity::idempotency::store_committed();
        let node = self.node_response(ctx, node).await?;
        Ok(Written {
            value: (node, version),
            change,
        })
    }

    async fn content_grant(
        &self,
        ctx: &Context,
        node: NodeId,
        version: Option<VersionId>,
        disposition: Disposition,
    ) -> Result<(String, ContentClaims)> {
        self.require(ctx, node, Role::View).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, false).await?;
        check_file(&n, false)?;
        let v = match version_or_head(&mut tx, ctx.tenant, &n, version).await {
            Ok(v) => Ok(v),
            Err(e @ Error::Api(_)) => Err(e),
            Err(e) => return Err(e),
        };
        tx.commit().await?;
        self.require_trashed_read(ctx, &n).await?;
        let v = v?;
        let claims = ContentSigner::claims(
            ctx.tenant,
            node,
            v.version.id,
            disposition,
            &n.name,
            crate::now(),
        );
        Ok((self.signer.sign(&claims), claims))
    }

    async fn open_granted(
        &self,
        token: &str,
        range: Option<ByteRange>,
    ) -> Result<(Content, ContentClaims)> {
        let claims = self.signer.verify(token, crate::now())?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, claims.tenant).await?;
        let v = version_row(&mut tx, claims.tenant, claims.node, claims.version, false).await?;
        tx.commit().await?;
        let range = logic::resolve_range(range, v.manifest.size)?;
        let content = self.content(claims.tenant, claims.name.clone(), v, range);
        Ok((content, claims))
    }
}

#[async_trait]
impl VersionStore for PgContentStore {
    async fn list_filtered(
        &self,
        ctx: &Context,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        self.require(ctx, node, Role::View).await?;
        let after = page
            .cursor
            .as_ref()
            .map(logic::decode_version_cursor)
            .transpose()?;
        let limit = page.limit() as i64;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, false).await?;
        check_file(&n, false)?;
        let rows = if n.trashed {
            None
        } else {
            Some(Self::list_version_rows(&mut tx, ctx.tenant, node, &filter, after, limit).await?)
        };
        tx.commit().await?;
        self.require_trashed_read(ctx, &n).await?;
        let rows = match rows {
            Some(rows) => rows,
            None => {
                let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
                let rows =
                    Self::list_version_rows(&mut tx, ctx.tenant, node, &filter, after, limit)
                        .await?;
                tx.commit().await?;
                rows
            }
        };
        let mut items = rows
            .iter()
            .map(|r| version_of(r).map(|v| v.version))
            .collect::<Result<Vec<_>>>()?;
        let next_cursor = if items.len() as i64 > limit {
            items.truncate(limit as usize);
            items.last().map(logic::version_cursor)
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn get(&self, ctx: &Context, node: NodeId, version: VersionId) -> Result<Version> {
        self.require(ctx, node, Role::View).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, false).await?;
        check_file(&n, false)?;
        let v = match version_row(&mut tx, ctx.tenant, node, version, false).await {
            Ok(v) => Ok(v),
            Err(e @ Error::Api(_)) => Err(e),
            Err(e) => return Err(e),
        };
        tx.commit().await?;
        self.require_trashed_read(ctx, &n).await?;
        Ok(v?.version)
    }

    async fn restore(
        &self,
        ctx: &Context,
        node: NodeId,
        version: VersionId,
    ) -> Result<Written<Version>> {
        check_link_may_write(ctx)?;
        self.require(ctx, node, Role::Edit).await?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let (policy, _, _) = Self::policy(&mut tx, ctx.tenant).await?;
        let n = node_row(&mut tx, ctx.tenant, node, true).await?;
        check_file(&n, true)?;
        // Locked, so the retention (`prune`) cannot delete it, and free its chunks, before the new
        // version that names the same chunks is there. A version that is gone is a `404`.
        let src = version_row(&mut tx, ctx.tenant, node, version, true).await?;
        let (v, change) = Self::commit_version(
            &mut tx,
            ctx,
            &n,
            &src.manifest,
            src.version.content_type.clone(),
            Some(version),
            true,
            &policy,
        )
        .await?;
        tx.commit().await?;
        Ok(Written { value: v, change })
    }

    async fn set_label(
        &self,
        ctx: &Context,
        node: NodeId,
        version: VersionId,
        label: Option<String>,
    ) -> Result<Written<Version>> {
        check_link_may_write(ctx)?;
        self.require(ctx, node, Role::Edit).await?;
        let label = logic::check_label(label)?;
        let mut tx = journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        // Lock order (module docs): `nodes` before `versions` before journal.
        let n = node_row(&mut tx, ctx.tenant, node, true).await?;
        check_file(&n, true)?;
        let old = version_row(&mut tx, ctx.tenant, node, version, true).await?;
        if old.version.label == label {
            tx.commit().await?;
            return Ok(Written {
                value: old.version,
                change: ChangeInfo {
                    seq: None,
                    actor: ctx.actor,
                    at: crate::now(),
                },
            });
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update versions set label = $3 where tenant_id = $1 and id = $2 returning {VERSION_COLUMNS}"
        )))
        .bind(ctx.tenant.0)
        .bind(version.0)
        .bind(&label)
        .fetch_one(&mut *tx)
        .await?;
        let v = version_of(&row)?.version;
        let revision: i64 =
            sqlx::query_scalar("select revision from nodes where tenant_id = $1 and id = $2")
                .bind(ctx.tenant.0)
                .bind(node.0)
                .fetch_one(&mut *tx)
                .await?;
        let e = journal::postgres::append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(node),
                revision: Some(revision),
                event: EventType::VersionLabeled,
                data: logic::version_labeled_data(
                    version,
                    old.version.label.as_deref(),
                    label.as_deref(),
                ),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Written {
            value: v,
            change: change_of(&e),
        })
    }
}
