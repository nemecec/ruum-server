//! The measurement behind the timeouts of the core pool (card CORE-3, backlog T-259): the
//! longest legitimate statements of the core on a workspace far larger than any today. It is
//! ignored in normal runs. Run it on the build server and read the times:
//!
//! ```sh
//! RUUM_MEASURE_FILES=200000 cargo test --release -p ruum-core --lib \
//!   nodes::statement_times -- --ignored --nocapture
//! ```
//!
//! It prints the wall time of each operation, on a pool with the limits of `crate::db_pool`. For the time of each single statement, set
//! `log_min_duration_statement` in the test's Postgres and read its log. The values are in
//! `crate::db_pool`; measure again before you lower one.

use super::copy_limits_tests::pg_services;
use super::{CopyRequest, NewNode, NodeKind, OnConflict};
use crate::actor::{Actor, Context};
use crate::blobs::{ChunkRef, Hash, Manifest, ManifestFormat};
use crate::ids::NodeId;
use crate::paging::PageRequest;
use crate::search::{Search as _, SearchQuery};
use std::time::Instant;

/// Runs `fut` and prints how long it took, and the error when it failed (a statement that the
/// limits of the pool ended).
async fn timed<T>(what: &str, fut: impl Future<Output = crate::error::Result<T>>) {
    let start = Instant::now();
    let out = fut.await;
    println!(
        "MEASURE {:>9.0} ms  {what}{}",
        start.elapsed().as_secs_f64() * 1000.0,
        out.err()
            .map(|e| format!("  FAILED: {e}"))
            .unwrap_or_default()
    );
}

async fn system(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "a measurement (minutes, gigabytes); see the module docs"]
async fn the_longest_statements_of_a_large_workspace(pool: sqlx::PgPool) {
    let files: i64 = std::env::var("RUUM_MEASURE_FILES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200_000);
    let folders: i64 = 100;
    let s = pg_services(pool.clone());
    let user = s
        .identity
        .upsert_from_login(&crate::identity::VerifiedLogin {
            issuer: "https://test.ruum.localhost".into(),
            subject: "measure".into(),
            email: Some("measure@example.test".into()),
            email_verified: true,
            name: Some("Measure".into()),
            id_token: None,
        })
        .await
        .unwrap();
    let c = Context {
        tenant: user.home_tenant_id,
        actor: Actor::user(user.id),
        scope: None,
        idempotency_key: None,
    };
    let root = s.nodes.root(&c).await.unwrap().id;
    let (t, u) = (c.tenant.0, user.id.0);

    // One manifest of ten chunks, shared by every version (its size is what the reads move).
    let chunks: Vec<ChunkRef> = (0..10u8)
        .map(|i| ChunkRef {
            hash: Hash([i; 32]),
            size: 1000,
        })
        .collect();
    let manifest = Manifest {
        format: ManifestFormat::ChunksV1,
        chunking: "fastcdc-v1".into(),
        chunks,
        size: 10_000,
        content_hash: Hash([9; 32]),
    }
    .encode();

    // The folders through the store (their tuples are in the authz engine), the rest by SQL.
    let folder = async |parent: NodeId, name: String| {
        s.nodes
            .create(
                &c,
                NewNode {
                    parent_id: parent,
                    name,
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id
    };
    let big = folder(root, "big".into()).await;
    let mut one = big;
    for i in 0..folders {
        one = folder(big, format!("folder {i}")).await;
    }
    let big = big.0;
    timed("seed", async {
        let mut tx = system(&pool).await;
        let nodes = "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, \
             size_bytes, created_kind, created_by, updated_kind, updated_by) ";
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "{nodes} select gen_random_uuid(), $1, f.id, 'annual report ' || i || '.txt', \
             'file', $3, 10000, 'user', $3, 'user', $3 from generate_series(1, $4) i \
             join (select id, row_number() over () as n from nodes where tenant_id = $1 \
             and parent_id = $2) f on f.n = 1 + i % $5"
        )))
        .bind(t)
        .bind(big)
        .bind(u)
        .bind(files)
        .bind(folders)
        .execute(&mut *tx)
        .await
        .unwrap();
        // Named versions: the maintenance reads them all and removes none.
        for age in [40, 20, 1] {
            sqlx::query(
                "insert into versions (id, tenant_id, node_id, manifest, size_bytes, \
                 content_hash, actor_kind, actor, label, created_at) select gen_random_uuid(), \
                 $1, id, $2, 10000, decode(repeat('09', 32), 'hex'), 'user', $3, 'kept', \
                 now() - make_interval(days => $4) from nodes where tenant_id = $1 \
                 and kind = 'file'",
            )
            .bind(t)
            .bind(&manifest)
            .bind(u)
            .bind(age)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        sqlx::query(
            "update nodes n set head_version = v.id from versions v where n.tenant_id = $1 \
             and v.tenant_id = $1 and v.node_id = n.id and v.created_at > now() - interval '2 days'",
        )
        .bind(t)
        .execute(&mut *tx)
        .await
        .unwrap();
        // The uploads that made each file: one of the new file, one of its latest version. A
        // completed upload keeps its row.
        for target in ["null, parent_id, name", "id, null, null"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "insert into uploads (id, tenant_id, node_id, parent_id, name, size_bytes, \
                 content_hash, manifest, chunking, status, result_version, actor_kind, actor, \
                 expires_at, completed_at) select gen_random_uuid(), $1, {target}, 10000, \
                 decode(repeat('09', 32), 'hex'), $2, 'fastcdc-v1', 'completed', head_version, \
                 'user', $3, now() + interval '1 day', now() from nodes where tenant_id = $1 \
                 and kind = 'file'"
            )))
            .bind(t)
            .bind(&manifest)
            .bind(u)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        // Each file is shared with one person and had one share link, now revoked (its row stays).
        for shared in [
            "insert into grants (id, tenant_id, node_id, grantee_kind, grantee_user_id, role, \
             created_kind, created_by) select gen_random_uuid(), $1, id, 'user', $2, 'view', \
             'user', $2 from nodes where tenant_id = $1 and kind = 'file'",
            "insert into share_index (tenant_id, principal_kind, principal_id, node_id, grant_id, \
             role, shared_kind, shared_by) select $1, 'user', $2, node_id, id, 'view', 'user', $2 \
             from grants where tenant_id = $1",
            "insert into share_links (id, tenant_id, node_id, role, token_hash, created_kind, \
             created_by, revoked_at) select gen_random_uuid(), $1, id, 'view', \
             sha256(id::text::bytea), 'user', $2, now() from nodes where tenant_id = $1 \
             and kind = 'file'",
        ] {
            sqlx::query(shared)
                .bind(t)
                .bind(u)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        sqlx::query(
            "insert into chunks (tenant_id, hash, size_bytes, created_at) select $1, \
             sha256(i::text::bytea), 1000, now() - interval '1 hour' \
             from generate_series(1, $2 * 5) i",
        )
        .bind(t)
        .bind(files)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into idempotency_keys (tenant_id, actor, key, method, path, request_hash, \
             response_body, expires_at) select $1, $2, 'measure-' || i, 'POST', '/v1/nodes', \
             '\\x00', convert_to(repeat('x', 500), 'UTF8'), now() - interval '1 hour' \
             from generate_series(1, $3 * 5) i",
        )
        .bind(t)
        .bind(u)
        .bind(files)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "with s as (insert into sessions (id, tenant_id, user_id, secret_hash, expires_at) \
             select gen_random_uuid(), $1, $2, sha256(i::text::bytea), now() - interval '9 days' \
             from generate_series(1, $3) i returning id) \
             insert into session_tenants (tenant_id, session_id) select $1, id from s",
        )
        .bind(t)
        .bind(u)
        .bind(files)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        for table in [
            "nodes",
            "versions",
            "uploads",
            "grants",
            "share_index",
            "share_links",
            "chunks",
            "idempotency_keys",
            "sessions",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!("analyze {table}")))
                .execute(&mut *conn)
                .await
                .unwrap();
        }
        Ok(())
    })
    .await;

    // From here on, the pool as the server opens it: what these limits end is printed.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect_with(crate::db_pool::core_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let s = {
        let mut limited = pg_services(pool.clone());
        // The same authz engine: it has the relationships of the folders.
        limited.authz = s.authz.clone();
        limited.nodes = std::sync::Arc::new(super::postgres::PgNodeStore::new(
            pool.clone(),
            s.authz.clone(),
        ));
        limited
    };
    let page = || PageRequest {
        cursor: None,
        limit: Some(100),
    };
    let search = |q: Option<&str>, within: Option<NodeId>, kind| SearchQuery {
        q: q.map(str::to_string),
        within,
        kind,
        tag: None,
        page: page(),
        ..SearchQuery::default()
    };
    let by_name =
        crate::search::postgres::PgSearch::new(pool.clone(), s.authz.clone(), s.nodes.clone());
    timed("usage", s.tenants.usage(&c)).await;
    timed(
        "search: every file matches",
        by_name.by_name(&c, search(Some("report"), None, None)),
    )
    .await;
    timed(
        "search: every file matches, in the big folder",
        by_name.by_name(&c, search(Some("report"), Some(NodeId(big)), None)),
    )
    .await;
    timed(
        "search: no text, every file of the big folder",
        by_name.by_name(&c, search(None, Some(NodeId(big)), Some(NodeKind::File))),
    )
    .await;
    // Folders of `files / 100` nodes (a copy makes at most 10,000 nodes).
    if files / folders < super::rules::MAX_COPY_NODES as i64 {
        timed(
            "copy of one folder",
            s.nodes.copy(
                &c,
                one,
                CopyRequest {
                    parent_id: root,
                    name: Some("copy".into()),
                    on_conflict: OnConflict::Rename,
                },
            ),
        )
        .await;
    }
    let blobs = std::sync::Arc::new(crate::blobs::memory::MemoryBlobStore::default());
    let content = crate::blobs::postgres::PgContentStore::new(
        pool.clone(),
        s.authz.clone(),
        s.nodes.clone(),
        blobs,
        crate::blobs::ContentSigner::random(),
    );
    timed(
        "content maintenance of the workspace",
        crate::db_pool::with_maintenance_timeouts(
            content.maintain(c.tenant, time::Duration::hours(24)),
        ),
    )
    .await;
    timed("identity sweep", crate::identity::sweep::sweep(&pool)).await;
    timed("trash the big folder", s.nodes.trash(&c, NodeId(big), None)).await;
    timed("list the trash", s.nodes.list_trash(&c, false, page())).await;
    timed("purge the big folder", s.nodes.purge(&c, NodeId(big))).await;
}

/// The move of a flat folder with as many member links as one move carries
/// (`rules::MAX_MOVE_MEMBER_LINKS`; `RUUM_MEASURE_LINKS` sets another number), and its copy, by a
/// person and by an agent with a scope, on SpiceDB (or, when it is not configured, on the engine in
/// memory). Run it as the module docs say, with this name. `RUUM_MEASURE_COPIES` says whose copies
/// are measured: `person`, `agent` or `0` for none; without it, both.
#[sqlx::test(migrations = "../../migrations")]
#[ignore = "a measurement; see the module docs"]
async fn the_move_of_a_folder_with_many_member_links(pool: sqlx::PgPool) {
    use super::{MoveRequest, NodeStore as _, rules};
    use crate::authz::spicedb::{SpiceDbAuthz, SpiceDbConfig};
    use crate::authz::{Authz, ObjectRef, RelationshipUpdate, Role, Scope, tuples};
    let s = pg_services(pool.clone());
    let user = s
        .identity
        .upsert_from_login(&crate::identity::VerifiedLogin {
            issuer: "https://test.ruum.localhost".into(),
            subject: "measure".into(),
            email: Some("measure@example.test".into()),
            email_verified: true,
            name: Some("Measure".into()),
            id_token: None,
        })
        .await
        .unwrap();
    let c = Context {
        tenant: user.home_tenant_id,
        actor: Actor::user(user.id),
        scope: None,
        idempotency_key: None,
    };
    let root = s.nodes.root(&c).await.unwrap().id;
    let authz: std::sync::Arc<dyn Authz> = match SpiceDbConfig::from_env() {
        Some(config) => {
            println!("MEASURE on SpiceDB");
            std::sync::Arc::new(SpiceDbAuthz::connect(config).await.unwrap())
        }
        None => s.authz.clone(),
    };
    for object in [ObjectRef::tenant(c.tenant), ObjectRef::node(root)] {
        let held = s.authz.read(&object).await.unwrap();
        let held = held.into_iter().map(RelationshipUpdate::Touch).collect();
        authz.write(held).await.unwrap();
    }
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect_with(crate::db_pool::core_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let store = super::postgres::PgNodeStore::new(pool.clone(), authz.clone());
    let mut folders = Vec::new();
    for name in ["targets", "links", "from", "to"] {
        let new = NewNode {
            parent_id: root,
            name: name.into(),
            kind: NodeKind::Folder,
            node_type: None,
            link: None,
            on_conflict: OnConflict::Fail,
        };
        folders.push(store.create(&c, new).await.unwrap().value.id);
    }
    let (targets, links, from, to) = (folders[0], folders[1], folders[2], folders[3]);
    let max = std::env::var("RUUM_MEASURE_LINKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(rules::MAX_MOVE_MEMBER_LINKS);

    // The rows by SQL, and their relationships.
    let mut tx = system(&pool).await;
    let nodes = "insert into nodes (id, tenant_id, parent_id, name, kind, link_kind, link_target, \
         owner_id, created_kind, created_by, updated_kind, updated_by) ";
    let files: Vec<uuid::Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "{nodes} select gen_random_uuid(), $1, $2, 'target ' || i, 'file', null, null, $3, \
         'user', $3, 'user', $3 from generate_series(1, $4) i returning id"
    )))
    .bind(c.tenant.0)
    .bind(targets.0)
    .bind(user.id.0)
    .bind(max as i64)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    let made: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{nodes} select gen_random_uuid(), $1, $2, 'link ' || i, 'link', 'member', t, $3, \
         'user', $3, 'user', $3 from unnest($4::uuid[]) with ordinality as x(t, i) \
         returning id, link_target"
    )))
    .bind(c.tenant.0)
    .bind(links.0)
    .bind(user.id.0)
    .bind(&files)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let one = NodeId(made[0].0);
    let mut updates = Vec::new();
    for (link, target) in made {
        let (link, target) = (NodeId(link), NodeId(target));
        for r in [
            tuples::node_tenant(link, c.tenant),
            tuples::node_parent(link, links),
            tuples::node_tenant(target, c.tenant),
            tuples::node_parent(target, targets),
            tuples::member_link(target, links),
        ] {
            updates.push(RelationshipUpdate::Touch(r));
        }
    }
    authz.write(updates).await.unwrap();

    let agent = Context {
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::Agent,
                id: crate::ids::PrincipalId(uuid::Uuid::now_v7()),
            },
            on_behalf_of: Some(user.id),
        },
        scope: Some(Scope {
            subtree: Some(root),
            max_role: Role::Manage,
            expires_at: None,
        }),
        ..c.clone()
    };
    let ids: Vec<NodeId> = files.into_iter().map(NodeId).collect();
    let mv = |parent_id| MoveRequest {
        parent_id,
        name: None,
        on_conflict: OnConflict::Fail,
        if_revision: None,
    };
    // A copy makes the folder too, so it takes one link less than the bound; a move counts a link in
    // the trash, a copy does not.
    store.trash(&c, one, None).await.unwrap();
    println!("MEASURE {max} member links");
    for round in 1..=3 {
        println!("MEASURE round {round}");
        if round == 2 {
            // With the statistics of the table, as a server that ran for a while has them.
            let mut tx = system(&pool).await;
            sqlx::query("analyze nodes")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        timed("read the targets (once more under the tree lock)", async {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, c.tenant).await?;
            let t = super::postgres::subtree_member_targets(&mut tx, c.tenant, links, max).await?;
            assert_eq!(t.len(), max);
            Ok(())
        })
        .await;
        for (who, ctx, parent) in [("a person", &c, from), ("an agent", &agent, to)] {
            timed(
                &format!("check the targets, {who}"),
                rules::require_share_targets(&*authz, &store, ctx, &ids),
            )
            .await;
            timed(
                &format!("the whole move, {who}"),
                store.move_node(ctx, links, mv(parent)),
            )
            .await;
            if std::env::var("RUUM_MEASURE_COPIES").is_ok_and(|v| !who.contains(&v)) {
                continue;
            }
            let copy = CopyRequest {
                parent_id: parent,
                name: None,
                on_conflict: OnConflict::Rename,
            };
            timed(
                &format!("the whole copy, {who}"),
                store.copy(ctx, links, copy),
            )
            .await;
        }
    }
}
