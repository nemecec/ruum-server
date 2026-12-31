//! The measurement behind the bounds of a source folder ([`super::source::FolderWalkLimits`],
//! card APPREAD): how long reading the tree of a folder takes, on Postgres and SpiceDB. Ignored
//! in normal runs; run it on the build server and read the times:
//!
//! ```sh
//! CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo test -p ruum-core --lib source_times -- --ignored --nocapture
//! ```

use super::super::archive::Limits;
use super::source::{self, FolderWalkLimits};
use crate::actor::{Actor, Context};
use crate::authz::spicedb::{SpiceDbAuthz, SpiceDbConfig};
use crate::authz::{Authz as _, RelationshipUpdate, tuples};
use crate::ids::NodeId;
use crate::nodes::{Node, NodeStore};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Adds `n` nodes to the parents, in turn: rows by SQL and tuples in SpiceDB (the store makes one
/// node at a time, which takes too long here).
async fn add(
    pool: &sqlx::PgPool,
    authz: &SpiceDbAuthz,
    c: &Context,
    parents: &[NodeId],
    kind: &str,
    n: usize,
) -> Vec<NodeId> {
    let ids: Vec<NodeId> = (0..n).map(|_| NodeId::new()).collect();
    for (k, part) in ids.chunks(500).enumerate() {
        let of = |i: usize| parents[(k * 500 + i) % parents.len()];
        let mut tx = crate::journal::postgres::begin_tenant(pool, c.tenant)
            .await
            .unwrap();
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
             created_by, updated_kind, updated_by) select x.id, $1, x.parent, $2::text || x.id, $2::text::node_kind, $3, \
             'user', $3, 'user', $3 from unnest($4::uuid[], $5::uuid[]) as x(id, parent)",
        )
        .bind(c.tenant.0)
        .bind(kind)
        .bind(c.actor.actor.id.0)
        .bind(part.iter().map(|id| id.0).collect::<Vec<_>>())
        .bind((0..part.len()).map(|i| of(i).0).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let tuples: Vec<_> = part
            .iter()
            .enumerate()
            .flat_map(|(i, id)| {
                [
                    tuples::node_parent(*id, of(i)),
                    tuples::node_tenant(*id, c.tenant),
                ]
                .map(RelationshipUpdate::Touch)
            })
            .collect();
        // SpiceDB refuses writes while the memory of a busy server is short.
        while let Err(e) = authz.write(tuples.clone()).await {
            println!("again: {e}");
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    ids
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "a measurement (minutes)"]
async fn reading_large_source_folders(pool: sqlx::PgPool) {
    // The pool of a server (`RUUM_DB_MAX_CONNECTIONS`).
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let config = SpiceDbConfig::from_env().expect("SpiceDB");
    let authz = Arc::new(SpiceDbAuthz::connect(config).await.unwrap());
    let s = crate::nodes::copy_limits_tests::pg_services_over(pool.clone(), authz.clone());
    let login = crate::identity::VerifiedLogin {
        issuer: "https://test.ruum.localhost".into(),
        subject: "measure".into(),
        email: Some("measure@example.test".into()),
        email_verified: true,
        name: Some("Measure".into()),
        id_token: None,
    };
    let user = s.identity.upsert_from_login(&login).await.unwrap();
    let c = Context {
        tenant: user.home_tenant_id,
        actor: Actor::user(user.id),
        scope: None,
        idempotency_key: None,
    };
    let root = s.nodes.root(&c).await.unwrap().id;
    let nodes = &*s.nodes;
    let limits = Limits::of(&super::AppPlanLimits::of(crate::tenants::Plan::Free));
    // (folders, items in them): the bounds, a normal site of 10,000 files, a small one.
    for (folders, files) in [(1_000, 14_000), (500, 10_000), (50, 500)] {
        let top = add(&pool, &authz, &c, &[root], "folder", 1).await[0];
        let dirs = add(&pool, &authz, &c, &[top], "folder", folders).await;
        add(&pool, &authz, &c, &dirs, "file", files).await;
        let folder = nodes.get(&c, top).await.unwrap();
        // A caller with a subtree costs a query for each item.
        let scoped = Context {
            scope: Some(crate::authz::Scope {
                subtree: Some(top),
                max_role: crate::authz::Role::Edit,
                expires_at: None,
            }),
            ..c.clone()
        };
        for (who, ctx) in [("user", &c), ("subtree", &scoped)] {
            let walk = FolderWalkLimits {
                max_time: Duration::from_secs(600),
                ..FolderWalkLimits::for_archive(&limits)
            };
            for at_once in [1usize, 4] {
                let (times, other) = measure(nodes, &c, ctx, &folder, &limits, walk, at_once).await;
                println!(
                    "MEASURE {who}, {folders} folders, {files} items, \
                         {at_once} at once: {times:?} ms; another request at most {other} ms"
                );
            }
        }
    }
}

/// The times of `at_once` reads of the folder, and the longest time of a small request of
/// another caller meanwhile.
async fn measure(
    nodes: &dyn NodeStore,
    other: &Context,
    ctx: &Context,
    folder: &Node,
    limits: &Limits,
    walk: FolderWalkLimits,
    at_once: usize,
) -> (Vec<u128>, u128) {
    let reads = (0..at_once).map(|_| async {
        let start = Instant::now();
        source::scan_folder(nodes, ctx, folder, limits, walk)
            .await
            .unwrap();
        start.elapsed().as_millis()
    });
    let reads = futures::future::join_all(reads);
    tokio::pin!(reads);
    let mut longest = 0;
    loop {
        let small = async {
            let start = Instant::now();
            nodes.get(other, folder.id).await.unwrap();
            start.elapsed().as_millis()
        };
        tokio::select! {
            biased;
            times = &mut reads => return (times, longest),
            took = small => longest = longest.max(took),
        }
        tokio::select! {
            times = &mut reads => return (times, longest),
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}
