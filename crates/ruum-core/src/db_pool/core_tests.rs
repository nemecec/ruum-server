//! The limits of the core pool (card CORE-3, backlog T-259): each connection has them, a cut
//! statement or lock wait answers `503`, a stalled transaction lets its locks go, and the
//! transactions that guard work outside the database are not cut. The tests with waits use short
//! limits ([`super::limited`]); the values themselves are checked once.

use super::*;
use crate::actor::{Actor, Context};
use crate::apps::store::AppStore as _;
use crate::databases::DatabaseStore as _;
use crate::databases::app_roles::AppRoleStore as _;
use crate::ids::NodeId;
use crate::issues::store::IssueStore as _;
use crate::journal::postgres::begin_tenant;
use sqlx::postgres::PgPoolOptions;

/// The idle limit of the tests with waits, and a wait well past it.
const IDLE: Duration = Duration::from_millis(400);
const PAST_IDLE: Duration = Duration::from_millis(1500);

async fn pool_of(options: PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .expect("connect")
}

/// The three limits of a connection in milliseconds: statement, lock, idle.
async fn limits_of(conn: &mut PgConnection) -> (i64, i64, i64) {
    sqlx::query_as(
        "select (select setting::bigint from pg_settings where name = 'statement_timeout'), \
         (select setting::bigint from pg_settings where name = 'lock_timeout'), \
         (select setting::bigint from pg_settings \
          where name = 'idle_in_transaction_session_timeout')",
    )
    .fetch_one(conn)
    .await
    .unwrap()
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn every_connection_has_the_limits(_o: PgPoolOptions, connect: PgConnectOptions) {
    let (st, lk, idle) = (
        ms(CORE_STATEMENT_TIMEOUT),
        ms(CORE_LOCK_TIMEOUT),
        ms(CORE_IDLE_TIMEOUT),
    );
    // Also when the URL says something else.
    let loose = connect.options([("statement_timeout", "0"), ("lock_timeout", "0")]);
    let pool = pool_of(core_options(loose)).await;
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(limits_of(&mut conn).await, (st, lk, idle));
    drop(conn);
    // A pool of held locks: no idle limit, the rest as the core pool.
    let holders = pool_of(holder_options(&pool)).await;
    let mut conn = holders.acquire().await.unwrap();
    assert_eq!(limits_of(&mut conn).await, (st, lk, 0));
    drop(conn);

    let tenant = TenantId::new();
    let mut tx = begin_tenant(&pool, tenant).await.unwrap();
    assert_eq!(limits_of(&mut tx).await, (st, lk, idle));
    hold_while_idle(&mut tx).await.unwrap();
    assert_eq!(limits_of(&mut tx).await, (st, lk, 0));
    tx.commit().await.unwrap();
    // A maintenance job: a longer statement limit for its transactions only.
    let inside = with_maintenance_timeouts(async {
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        let l = limits_of(&mut tx).await;
        tx.commit().await.unwrap();
        l
    })
    .await;
    assert_eq!(inside, (ms(MAINTENANCE_STATEMENT_TIMEOUT), lk, idle));
    // Every connection is back at the pool's limits.
    for _ in 0..5 {
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(limits_of(&mut conn).await, (st, lk, idle));
    }
    // The migration step has none.
    let mut conn = pool.acquire().await.unwrap().detach();
    lift_all(&mut conn).await.unwrap();
    assert_eq!(limits_of(&mut conn).await, (0, 0, 0));
    pool.close().await;
    holders.close().await;
}

/// The limit lock of a tenant waits its own time and then puts the pool's limit back, whatever
/// unit Postgres shows it in.
#[sqlx::test(migrations = "../../migrations")]
async fn the_limit_lock_puts_the_lock_limit_back(_o: PgPoolOptions, connect: PgConnectOptions) {
    for lock in [Duration::from_secs(60), Duration::from_millis(1500)] {
        let options = limited(connect.clone(), CORE_STATEMENT_TIMEOUT, lock, IDLE);
        let pool = pool_of(options).await;
        let s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
        let user = person(&s).await;
        let mut tx = begin_tenant(&pool, user.home_tenant_id).await.unwrap();
        crate::tenants::hold::lock_for_count(&mut tx, user.home_tenant_id)
            .await
            .unwrap();
        assert_eq!(limits_of(&mut tx).await.1, ms(lock));
        drop(tx);
    }
}

async fn person(s: &crate::Services) -> crate::identity::User {
    let run = uuid::Uuid::now_v7().simple().to_string();
    s.identity
        .upsert_from_login(&crate::identity::VerifiedLogin {
            issuer: "https://test.ruum.localhost".into(),
            subject: run.clone(),
            email: Some(format!("{run}@example.test")),
            email_verified: true,
            name: Some("Person".into()),
            id_token: None,
        })
        .await
        .unwrap()
}

/// T-247: the write under a live switch waits for a lock that nobody lets go. It ends at the
/// limit with a retryable `503`, its caller drops the switch, and the next release gets it.
#[sqlx::test(migrations = "../../migrations")]
async fn a_blocked_write_ends_and_frees_the_live_switch(
    _o: PgPoolOptions,
    connect: PgConnectOptions,
) {
    let short = Duration::from_millis(300);
    let long = Duration::from_secs(30);
    let (tenant, app) = (TenantId::new(), NodeId::new());
    let mut holder = sqlx::ConnectOptions::connect(&connect).await.unwrap();
    for sql in ["begin", "lock table apps in access exclusive mode"] {
        sqlx::query(sql).execute(&mut holder).await.unwrap();
    }
    // Once by the lock limit, once by the statement limit.
    for (statement, lock) in [(long, short), (short, long)] {
        let pool = pool_of(limited(connect.clone(), statement, lock, long)).await;
        let store = crate::apps::store::postgres::PgAppStore::new(pool.clone());
        let switch = store.lock_live_switch(tenant, app, short).await.unwrap();
        let started = std::time::Instant::now();
        let e = store.get_app(tenant, app).await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(10));
        let api = e.to_api();
        assert_eq!(api.code, ErrorCode::Unavailable, "{e:?}");
        assert!(api.retry_after.is_some());
        drop(switch);
        store
            .lock_live_switch(tenant, app, Duration::from_secs(5))
            .await
            .expect("the switch is free again");
        pool.close().await;
    }
    sqlx::query("rollback").execute(&mut holder).await.unwrap();
}

/// Postgres never cuts a `COMMIT` at the statement limit, so a timeout is never the answer to a
/// write that is durable (Kimi review of CORE-3, finding 1): a commit that takes longer than the
/// limit (a slow deferred trigger) succeeds.
#[sqlx::test(migrations = false)]
async fn a_commit_is_never_cut(_o: PgPoolOptions, connect: PgConnectOptions) {
    let second = Duration::from_secs(10);
    let pool = pool_of(limited(connect, Duration::from_millis(300), second, second)).await;
    for sql in [
        "create table c (x int)",
        "create function slow() returns trigger language plpgsql as \
         $$ begin perform pg_sleep(1); return null; end $$",
        "create constraint trigger s after insert on c deferrable initially deferred \
         for each row execute function slow()",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("insert into c values (1)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    tx.commit().await.expect("the commit is not cut");
    assert!(started.elapsed() >= Duration::from_secs(1));
    let n: i64 = sqlx::query_scalar("select count(*) from c")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// A transaction whose holder stalls loses its session, and with it its locks.
#[sqlx::test(migrations = "../../migrations")]
async fn a_stalled_transaction_lets_its_locks_go(_o: PgPoolOptions, connect: PgConnectOptions) {
    let second = Duration::from_secs(10);
    let pool = pool_of(limited(connect, second, second, IDLE)).await;
    let tenant = TenantId::new();
    let lock = "select pg_advisory_xact_lock(259)";
    let mut stalled = begin_tenant(&pool, tenant).await.unwrap();
    sqlx::query(lock).execute(&mut *stalled).await.unwrap();
    tokio::time::sleep(PAST_IDLE).await;
    let mut next = begin_tenant(&pool, tenant).await.unwrap();
    sqlx::query(lock).execute(&mut *next).await.unwrap();
    assert!(
        sqlx::query("select 1")
            .execute(&mut *stalled)
            .await
            .is_err()
    );
}

/// Every lock that guards work outside its own transaction outlives the idle limit.
#[sqlx::test(migrations = "../../migrations")]
async fn held_locks_outlive_the_idle_limit(_o: PgPoolOptions, connect: PgConnectOptions) {
    let second = Duration::from_secs(10);
    let pool = pool_of(limited(connect, second, second, IDLE)).await;
    let (tenant, node) = (TenantId::new(), NodeId::new());
    let apps = crate::apps::store::postgres::PgAppStore::new(pool.clone());
    let databases = crate::databases::PgDatabaseStore::new(pool.clone());
    let roles = crate::databases::app_roles::PgAppRoleStore::new(pool.clone());
    let issues = crate::issues::postgres::PgIssueStore::new(pool.clone());
    let live = apps.lock_live_switch(tenant, node, second).await.unwrap();
    let sites = apps.lock_static_sites(tenant, true, second).await.unwrap();
    let migration = databases
        .lock_migrations(tenant, node, second)
        .await
        .unwrap();
    let role = roles.lock_tenant(tenant).await.unwrap();
    let groups = issues.lock_error_groups(tenant, node).await.unwrap();
    let held = || async {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from pg_locks l join pg_database d on d.oid = l.database \
             where d.datname = current_database() and l.locktype = 'advisory' and l.granted",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(held().await, 5);
    tokio::time::sleep(PAST_IDLE).await;
    assert_eq!(held().await, 5, "a lock went while its holder still works");
    drop((live, sites, migration, role, groups));
}

/// An authz engine that takes longer to read a node's relationships than the idle limit. During
/// its first read somebody restores the node and trashes it again.
struct Slow {
    engine: std::sync::Arc<dyn crate::authz::Authz>,
    nodes: std::sync::Arc<dyn crate::nodes::NodeStore>,
    ctx: Context,
    node: NodeId,
    reads: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::authz::Authz for Slow {
    async fn check(
        &self,
        subject: &crate::authz::SubjectRef,
        permission: &str,
        object: &crate::authz::ObjectRef,
        at_least: Option<&crate::authz::ConsistencyToken>,
    ) -> Result<bool> {
        self.engine
            .check(subject, permission, object, at_least)
            .await
    }
    async fn check_bulk(
        &self,
        subject: &crate::authz::SubjectRef,
        permission: &str,
        objects: &[crate::authz::ObjectRef],
    ) -> Result<Vec<bool>> {
        self.engine.check_bulk(subject, permission, objects).await
    }
    async fn write(
        &self,
        updates: Vec<crate::authz::RelationshipUpdate>,
    ) -> Result<crate::authz::ConsistencyToken> {
        self.engine.write(updates).await
    }
    async fn read(
        &self,
        object: &crate::authz::ObjectRef,
    ) -> Result<Vec<crate::authz::Relationship>> {
        tokio::time::sleep(PAST_IDLE).await;
        if self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            self.nodes
                .restore(&self.ctx, self.node, Default::default())
                .await?;
            self.nodes.trash(&self.ctx, self.node, None).await?;
        }
        self.engine.read(object).await
    }
    async fn find(
        &self,
        object_type: &str,
        object_id: Option<&str>,
        relation: &str,
        subject: &crate::authz::SubjectRef,
        limit: u32,
    ) -> Result<Vec<crate::authz::Relationship>> {
        self.engine
            .find(object_type, object_id, relation, subject, limit)
            .await
    }
}

/// The purge of a folder reads the relationships of each node from the engine before its
/// transaction, and those of a node that changed meanwhile again inside it (card TREE-1); a slow
/// engine does not end it half way.
#[sqlx::test(migrations = "../../migrations")]
async fn a_purge_outlives_the_idle_limit(_o: PgPoolOptions, connect: PgConnectOptions) {
    let second = Duration::from_secs(10);
    let pool = pool_of(limited(connect, second, second, IDLE)).await;
    let s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
    let user = person(&s).await;
    let c = Context {
        tenant: user.home_tenant_id,
        actor: Actor::user(user.id),
        scope: None,
        idempotency_key: None,
    };
    let folder = s
        .nodes
        .create(
            &c,
            crate::nodes::NewNode {
                parent_id: s.nodes.root(&c).await.unwrap().id,
                name: "old".into(),
                kind: crate::nodes::NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: crate::nodes::OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    s.nodes.trash(&c, folder, None).await.unwrap();
    let slow = std::sync::Arc::new(Slow {
        engine: s.authz.clone(),
        nodes: s.nodes.clone(),
        ctx: c.clone(),
        node: folder,
        reads: Default::default(),
    });
    let store = crate::nodes::postgres::PgNodeStore::new(pool.clone(), slow.clone());
    crate::nodes::NodeStore::purge(&store, &c, folder)
        .await
        .expect("the purge ends");
    let reads = slow.reads.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(reads, 2, "once before the transaction and once in it");
}
