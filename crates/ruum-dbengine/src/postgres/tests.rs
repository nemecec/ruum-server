//! The Postgres engine against the data cluster `postgres-data` (`RUUM_DBHOST_URL`): the
//! conformance suite and the security cases of card E-2.
//!
//! Without `RUUM_DBHOST_URL` (or when the cluster does not answer) the tests skip, except in CI
//! (`CI` set) or with `RUUM_DBENGINE_REQUIRE_POSTGRES=1`, where they fail. Databases and roles
//! have random names, so several runs can share one cluster.

mod allow_list;
mod app_roles;
mod hostile_copy;
mod lens_rebuild;
mod limits;

mod security;
mod spike;
mod tenant_code;
mod tenant_types;
mod truncate;

use super::*;
use crate::conformance::{self, Fixture};
use sqlx::Connection;
use std::sync::Mutex;

fn required() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some()
}

/// The engine of the tests, or `None` (skip) when no cluster is configured outside CI.
pub(super) async fn engine_with(tune: impl FnOnce(&mut PostgresConfig)) -> Option<PostgresEngine> {
    let Some(mut config) = PostgresConfig::from_env() else {
        assert!(
            !required(),
            "RUUM_DBHOST_URL is not set: the Postgres engine tests need the data cluster"
        );
        eprintln!("skipped: RUUM_DBHOST_URL is not set");
        return None;
    };
    // The test databases are never dropped, and their app roles (card D-5) stay in the shared
    // cluster: the tests do not count against the app connection budget (one test sets it).
    config.app_connection_budget = Some(1_000_000);
    // `app_require_temp_file_limit` stays on (the default): the cluster set-up grants SET on
    // temp_file_limit to ruum_dbhost (backlog D5-3, card B-1d), so credentials are issued.
    tune(&mut config);
    match PostgresEngine::connect(config).await {
        Ok(e) => Some(e),
        Err(e) => {
            assert!(!required(), "the data cluster does not answer: {e}");
            eprintln!("skipped: the data cluster does not answer: {e}");
            None
        }
    }
}

pub(super) async fn engine() -> Option<PostgresEngine> {
    engine_with(|_| {}).await
}

macro_rules! conformance_cases {
    ($($case:ident),* $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $case() {
                let Some(engine) = engine().await else { return };
                conformance::$case(&engine).await;
            }
        )*
    };
}

conformance_cases!(
    create,
    drop_database,
    unfinished,
    isolation,
    catalog,
    view_definitions,
    read_only_query,
    write,
    timeout,
    row_cap,
    size_cap,
    transaction_control,
    deferred_constraint,
    migration,
    branch,
    restore_point,
    export,
    tenant_code,
    app_roles,
    app_access,
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_cases_share_one_engine() {
    let Some(engine) = engine().await else { return };
    conformance::run_all(&engine).await;
}

// ------------------------------------------------------------------------------- helpers

/// The key 0x00..0x1f of the test vectors.
pub(super) fn vector_key() -> PseudonymKey {
    PseudonymKey::from_bytes(std::array::from_fn(|i| i as u8))
}

/// A catalog sync that answers fixed classes (by column name; others `normal`).
pub(super) struct ClassSync {
    pub personal: Vec<&'static str>,
    pub secret: Vec<&'static str>,
}

#[async_trait]
impl CatalogSync for ClassSync {
    async fn sync(&self, catalog: &Catalog) -> Result<LensSpec, EngineError> {
        let mut columns = Vec::new();
        for t in &catalog.tables {
            for c in &t.columns {
                let class = if self.personal.contains(&c.name.as_str()) {
                    DataClass::Personal
                } else if self.secret.contains(&c.name.as_str()) {
                    DataClass::Secret
                } else {
                    DataClass::Normal
                };
                columns.push((
                    ColumnRef {
                        schema: t.schema.clone(),
                        table: t.name.clone(),
                        column: c.name.clone(),
                    },
                    class,
                ));
            }
        }
        Ok(LensSpec { columns })
    }
}

/// A session that logs in as the role of `kind` (as the engine does), outside the pool.
pub(super) async fn session(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    kind: RoleKind,
) -> PgConnection {
    let state = engine.resolve(db).await.expect("resolve");
    let pool = engine.pool(&state, kind);
    pool.open(engine).await.expect("log in as the role").0
}

/// The role name of a kind.
pub(super) fn role_name(created: &CreatedDatabase, kind: RoleKind) -> String {
    created
        .roles
        .iter()
        .find(|r| r.kind == kind)
        .unwrap()
        .role_name
        .clone()
}

/// Runs a script (simple protocol) and returns the text of the cells of the last statement
/// that returned rows, one line per row, cells joined with `|` (as `psql -At`).
pub(super) async fn psql(conn: &mut PgConnection, sql: &str) -> Result<String, String> {
    use futures::TryStreamExt;
    use sqlx::Executor;
    let mut out: Vec<String> = Vec::new();
    let mut new_result = true;
    let mut stream = conn.fetch_many(sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string())));
    loop {
        match stream.try_next().await {
            Ok(Some(sqlx::Either::Left(_))) => new_result = true,
            Ok(Some(sqlx::Either::Right(row))) => {
                if new_result {
                    out.clear();
                    new_result = false;
                }
                let cells: Vec<String> = (0..row.len())
                    .map(|i| {
                        let raw = row.try_get_raw(i).unwrap();
                        if sqlx::ValueRef::is_null(&raw) {
                            String::new()
                        } else {
                            raw.as_str().unwrap_or("").to_string()
                        }
                    })
                    .collect();
                out.push(cells.join("|"));
            }
            Ok(None) => break,
            Err(e) => {
                return Err(match &e {
                    sqlx::Error::Database(db) => {
                        format!("{} ({})", db.message(), db.code().unwrap_or_default())
                    }
                    other => other.to_string(),
                });
            }
        }
    }
    Ok(out.join("\n"))
}

/// Runs a script as the superuser of the data cluster, in database `db` (`docker exec` into the
/// container `DBHOST_CHECK_CONTAINER`, as `scripts/dbhost_check.sh` does), and returns the
/// output of `psql -At`. Only a superuser can make a foreign data wrapper, an event trigger or a
/// type with functions of its own, so the tests of those clauses need it. `None` (skip) when the
/// container is not set, except in CI and with `RUUM_DBENGINE_REQUIRE_POSTGRES`, where it fails.
pub(super) fn superuser(db: &str, sql: &str) -> Option<String> {
    use std::io::Write;
    let Some(container) = std::env::var_os("DBHOST_CHECK_CONTAINER") else {
        assert!(
            !required(),
            "DBHOST_CHECK_CONTAINER is not set: this test needs the superuser of the data cluster"
        );
        eprintln!("skipped: DBHOST_CHECK_CONTAINER is not set");
        return None;
    };
    let mut child = std::process::Command::new("docker")
        .arg("exec")
        .arg("-i")
        .arg(container)
        .args([
            "psql",
            "-X",
            "-q",
            "-At",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
            "-d",
        ])
        .arg(db)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("docker exec");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(sql.as_bytes())
        .expect("write the script");
    let out = child.wait_with_output().expect("psql as the superuser");
    assert!(
        out.status.success(),
        "psql as the superuser failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A connection of `ruum_dbhost` to the database (inspection only).
pub(super) async fn dbhost(engine: &PostgresEngine, db: &DatabaseRef) -> PgConnection {
    engine.dbhost(&db.engine_name).await.expect("dbhost")
}

/// Records every untrusted statement the engine runs.
#[derive(Default)]
pub(super) struct Seen(pub Mutex<Vec<UntrustedStatement>>);

pub(super) async fn engine_with_hook() -> Option<(PostgresEngine, Arc<Seen>)> {
    let seen = Arc::new(Seen::default());
    let s = seen.clone();
    let engine = engine().await?.with_statement_hook(move |stmt| {
        s.0.lock().unwrap().push(stmt.clone());
    });
    Some((engine, seen))
}

impl Seen {
    pub fn last_pid(&self) -> i32 {
        self.0
            .lock()
            .unwrap()
            .last()
            .expect("a statement ran")
            .backend_pid
    }
}

pub(super) async fn close(conn: PgConnection) {
    let _ = conn.close().await;
}

/// A fixture with the `users` table and the key of the test vectors.
pub(super) async fn vector_fixture(engine: &PostgresEngine) -> Fixture<'_> {
    let key = vector_key();
    let created = engine
        .create_database(&conformance::new_database(Uuid::now_v7()), &key)
        .await
        .expect("create_database");
    Fixture {
        engine,
        created,
        key,
        key_bytes: std::array::from_fn(|i| i as u8),
    }
}

/// D-4 sizing fixture. Run explicitly on a host with a disposable data cluster.
#[tokio::test]
#[ignore = "allocates a 100 MB database and a full snapshot on the data host"]
async fn snapshot_cost_small_and_100_mb() {
    let engine = engine()
        .await
        .expect("snapshot sizing needs a data cluster");
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    for large in [false, true] {
        if large {
            // Fixed-size rows avoid TOAST compression. Stop at 100 MB of actual database size.
            f.migrate("create table snapshot_sizing (payload text)")
                .await
                .unwrap();
            while engine.size_bytes(f.db()).await.unwrap() < 100_000_000 {
                f.run(RoleKind::Owner, StatementMode::Write,
                    "insert into snapshot_sizing select repeat(md5(i::text), 32) from generate_series(1,4096) as g(i)", vec![]).await.unwrap();
            }
        }
        let source_bytes = engine.size_bytes(f.db()).await.unwrap();
        let start = std::time::Instant::now();
        let point = engine.create_restore_point(f.db()).await.unwrap();
        let elapsed = start.elapsed();
        let points = copy::restore_points(&engine, &f.db().engine_name)
            .await
            .unwrap();
        let snapshot = points.iter().find(|p| p.0 == point.at).unwrap();
        let snapshot_bytes = engine.database_size(&snapshot.2).await.unwrap();
        eprintln!(
            "source_bytes={source_bytes} snapshot_bytes={snapshot_bytes} snapshot_ms={}",
            elapsed.as_millis()
        );
        engine.drop_restore_point(f.db(), &point).await.unwrap();
    }
    engine.drop_database(f.db()).await.unwrap();
}

/// Review D-4: a process that stopped inside the swap of an in-place restore leaves the
/// database closed to connections. A restarted engine cannot read it until the recovery opens
/// it again; then the safety snapshot can be installed.
/// Review D-4 (Kimi findings 1 and 5): a write after the safety point, before the swap, stays in
/// the safety point; a rollback keeps the state it replaces in turn; no staging row or copy is
/// left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_in_place_keeps_the_writes_after_its_safety_point() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let name = f.db().engine_name.clone();
    let before = f.user_names(f.db()).await;
    let point = engine.create_restore_point(f.db()).await.unwrap();
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "insert into users (id, name) values (99, 'Zed')",
        vec![],
    )
    .await
    .unwrap();
    let safety = engine.create_restore_point(f.db()).await.unwrap();
    // An app's write after the safety point.
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "insert into users (id, name) values (98, 'Late')",
        vec![],
    )
    .await
    .unwrap();
    let latest = f.user_names(f.db()).await;
    let snapshot_of = |points: &[(time::OffsetDateTime, Option<String>, String)],
                       m: &RestorePointMark| {
        points
            .iter()
            .find(|(at, _, _)| *at == m.at)
            .map(|(_, _, s)| s.clone())
            .expect("the point is registered")
    };
    let points = copy::restore_points(&engine, &name).await.unwrap();
    assert_eq!(points.len(), 2, "no staging row: {points:?}");
    assert!(points.iter().all(|(_, lsn, _)| lsn.is_some()));
    let earlier = snapshot_of(&points, &safety);

    engine
        .restore_in_place_keeping(f.db(), &point, &f.key, &safety, &crate::NoFence)
        .await
        .unwrap();
    assert_eq!(f.user_names(f.db()).await, before);
    let points = copy::restore_points(&engine, &name).await.unwrap();
    assert_eq!(points.len(), 2, "no staging row: {points:?}");
    let kept = snapshot_of(&points, &safety);
    assert_ne!(kept, earlier, "the old database is the safety snapshot now");
    let mut admin = engine.admin().await.unwrap();
    let exists = |n: String| {
        sqlx::query_scalar::<_, bool>(
            "select exists(select 1 from pg_catalog.pg_database where datname = $1)",
        )
        .bind(n)
    };
    assert!(!exists(earlier).fetch_one(&mut *admin).await.unwrap());
    assert!(exists(kept.clone()).fetch_one(&mut *admin).await.unwrap());
    // No role but the owner may connect to the kept safety copy (review D-4 re-check 2).
    let grantees: i64 = sqlx::query_scalar(
        "select count(*) from pg_catalog.pg_database d, pg_catalog.aclexplode(d.datacl) a \
         where d.datname = $1 and a.privilege_type = 'CONNECT' and a.grantee <> d.datdba",
    )
    .bind(&kept)
    .fetch_one(&mut *admin)
    .await
    .unwrap();
    assert_eq!(grantees, 0);
    drop(admin);

    // The rollback to the safety point: every write is back, and the restored state it replaces
    // is the safety snapshot in turn.
    engine
        .restore_in_place_keeping(f.db(), &safety, &f.key, &safety, &crate::NoFence)
        .await
        .unwrap();
    assert_eq!(f.user_names(f.db()).await, latest);
    let points = copy::restore_points(&engine, &name).await.unwrap();
    assert_eq!(points.len(), 2, "no staging row: {points:?}");
    assert_ne!(snapshot_of(&points, &safety), kept);
    engine
        .restore_in_place(f.db(), &safety, &f.key)
        .await
        .unwrap();
    assert_eq!(f.user_names(f.db()).await, before);
    // A caller that lost its fence never swaps (review D-4 re-check, Kimi finding 3).
    struct Lost;
    #[async_trait::async_trait]
    impl crate::Fence for Lost {
        async fn holds(&self) -> bool {
            false
        }
    }
    let failure = engine
        .restore_in_place_keeping(f.db(), &safety, &f.key, &safety, &Lost)
        .await
        .unwrap_err();
    assert!(!failure.changed);
    assert_eq!(f.user_names(f.db()).await, before);
    let points = copy::restore_points(&engine, &name).await.unwrap();
    assert_eq!(points.len(), 2, "no staging row: {points:?}");
    engine.drop_database(f.db()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_closed_by_an_interrupted_restore_is_opened_again() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let before = f.user_names(f.db()).await;
    let point = engine.create_restore_point(f.db()).await.unwrap();
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "insert into users (id, name) values (99, 'Zed')",
        vec![],
    )
    .await
    .unwrap();
    copy::set_allow_connections(&engine, &f.db().engine_name, false)
        .await
        .unwrap();
    let restarted = super::tests::engine()
        .await
        .expect("the first engine had a data cluster");
    assert!(restarted.resolve(f.db()).await.is_err());
    // A reference of another node with the same engine name: refused, and the database is
    // closed again (fail closed).
    let other = DatabaseRef {
        node_id: uuid::Uuid::now_v7(),
        ..f.db().clone()
    };
    assert!(matches!(
        restarted.reopen_after_interrupted_restore(&other).await,
        Err(EngineError::NotFound)
    ));
    let mut admin = restarted.admin().await.unwrap();
    let allowed: bool =
        sqlx::query_scalar("select datallowconn from pg_catalog.pg_database where datname = $1")
            .bind(&f.db().engine_name)
            .fetch_one(&mut *admin)
            .await
            .unwrap();
    drop(admin);
    assert!(!allowed, "a refused reopen left the database open");
    restarted
        .reopen_after_interrupted_restore(f.db())
        .await
        .unwrap();
    // Opening an open database changes nothing.
    restarted
        .reopen_after_interrupted_restore(f.db())
        .await
        .unwrap();
    restarted
        .restore_in_place(f.db(), &point, &f.key)
        .await
        .unwrap();
    assert_eq!(f.user_names(f.db()).await, before);
    engine.drop_database(f.db()).await.unwrap();
}

/// A process that stops half way through a copy leaves a database that still holds the ident and
/// the roles of its SOURCE, open or closed: the drop by name takes it, and the source with its
/// roles stays (card DBCOPY). The list of unknown databases shows it, and no snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_half_made_copy_goes_by_its_name_and_the_source_stays() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let names = f.user_names(f.db()).await;
    engine.create_restore_point(f.db()).await.unwrap();
    for open in [true, false] {
        let half = engine.new_database_ref(f.db().tenant_id, Uuid::now_v7());
        {
            let state = engine.resolve(f.db()).await.unwrap();
            let guard = copy::drain(&engine, &state).await.unwrap();
            setup::create_closed_database(
                &engine,
                &half.engine_name,
                Some(&f.db().engine_name),
                open,
            )
            .await
            .unwrap();
            copy::resume(&engine, &state.name).await.unwrap();
            drop(guard);
        }
        // Every other name of the shared test cluster is known.
        let known: Vec<String> = {
            let mut admin = engine.admin().await.unwrap();
            sqlx::query_scalar(
                "select datname::text from pg_catalog.pg_database where datname <> $1",
            )
            .persistent(false)
            .bind(&half.engine_name)
            .fetch_all(&mut *admin)
            .await
            .unwrap()
        };
        let unknown = engine.unknown_databases(&known).await.unwrap();
        if open {
            assert_eq!(unknown.len(), 1);
            assert_eq!(unknown[0].database.engine_name, half.engine_name);
            assert_eq!(unknown[0].database.node_id, f.db().node_id);
            assert!(!unknown[0].in_use);
        } else {
            assert!(unknown.is_empty());
        }
        assert!(engine.drop_unfinished(&half, true).await.unwrap());
        assert!(matches!(
            engine.dbhost(&half.engine_name).await,
            Err(EngineError::NotFound)
        ));
        assert_eq!(f.user_names(f.db()).await, names);
    }
}

/// `unmarked` names the databases that exist and have no mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unfinished_and_handed_out_databases_differ_by_the_mark() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let name = f.db().engine_name.clone();
    let names = [name.clone(), "d_00000000000000ff".to_string()];
    assert_eq!(engine.unmarked(&names).await.unwrap(), [name]);
    engine.mark_in_use(f.db()).await.unwrap();
    assert!(engine.unmarked(&names).await.unwrap().is_empty());
    assert!(!engine.drop_unfinished(f.db(), true).await.unwrap());
    engine.drop_database(f.db()).await.unwrap();
}

/// Waits until another session waits for the lifecycle lock that `lock` holds.
async fn someone_waits_for(engine: &PostgresEngine, lock: &mut sqlx::PgConnection) {
    let pid: i32 = sqlx::query_scalar("select pg_catalog.pg_backend_pid()")
        .persistent(false)
        .fetch_one(lock)
        .await
        .unwrap();
    for _ in 0..1500 {
        let mut admin = engine.admin().await.unwrap();
        let waits: bool = sqlx::query_scalar(
            "select exists(select 1 from pg_catalog.pg_locks h join pg_catalog.pg_locks w \
             on (w.locktype, w.classid, w.objid, w.objsubid) \
              = (h.locktype, h.classid, h.objid, h.objsubid) \
             where h.locktype = 'advisory' and h.granted and h.pid = $1 and not w.granted)",
        )
        .persistent(false)
        .bind(pid)
        .fetch_one(&mut *admin)
        .await
        .unwrap();
        drop(admin);
        if waits {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("nobody waits for the lifecycle lock");
}

/// Kimi's review of the integration of run 49: the look at the mark and the drop are one step
/// for every server, so a mark that comes while a drop is on its way still counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfinished_drop_sees_a_mark_that_comes_meanwhile() {
    let Some(engine) = engine().await else { return };
    for with_roles in [true, false] {
        let f = Fixture::new(&engine).await;
        let db = f.db().clone();
        // Another server is in its `mark_in_use`: it has the lock, and the mark is not there yet.
        let mut lock = super::app_roles::lifecycle_lock(&engine, &db.engine_name)
            .await
            .unwrap();
        let marks = async {
            someone_waits_for(&engine, &mut lock).await;
            let mut admin = engine.admin().await.unwrap();
            let mark = format!("comment on database {} is 'ruum: in use'", db.engine_name);
            sqlx::raw_sql(sqlx::AssertSqlSafe(mark))
                .execute(&mut *admin)
                .await
                .unwrap();
            drop(admin);
            super::app_roles::unlock(lock).await;
        };
        let (dropped, ()) = tokio::join!(engine.drop_unfinished(&db, with_roles), marks);
        assert!(!dropped.unwrap());
        let names = [db.engine_name.clone()];
        assert!(engine.unmarked(&names).await.unwrap().is_empty());
        engine.dbhost(&db.engine_name).await.unwrap();
        engine.drop_database(&db).await.unwrap();
    }
}

/// The other order: a mark that comes while a drop is on its way waits, and fails when the
/// database is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mark_waits_for_a_drop_and_then_fails() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let db = f.db().clone();
    let mut lock = super::app_roles::lifecycle_lock(&engine, &db.engine_name)
        .await
        .unwrap();
    let drops = async {
        someone_waits_for(&engine, &mut lock).await;
        copy::drop_database_locked(&engine, &db).await.unwrap();
        super::app_roles::unlock(lock).await;
    };
    let (marked, ()) = tokio::join!(engine.mark_in_use(&db), drops);
    assert!(matches!(marked, Err(EngineError::NotFound)));
}

/// A drop that stopped after the database was gone leaves marked roles: the next one ends them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfinished_drop_that_was_cut_off_leaves_no_roles() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let db = f.db().clone();
    let state = engine.resolve(&db).await.unwrap();
    let roles = state.meta.roles.clone();
    super::app_roles::mark_for_drop(&engine, &db.engine_name, state.meta.tenant_id, &[], &roles)
        .await
        .unwrap();
    drop(state);
    engine.forget(&db.engine_name);
    let count = async || -> i64 {
        let mut admin = engine.admin().await.unwrap();
        sqlx::query_scalar(
            "select count(*) from pg_catalog.pg_roles r \
             where pg_catalog.shobj_description(r.oid, 'pg_authid') like '%' || $1 || '%'",
        )
        .persistent(false)
        .bind(&db.engine_name)
        .fetch_one(&mut *admin)
        .await
        .unwrap()
    };
    unfinished::drop_by_name(&engine, &db.engine_name)
        .await
        .unwrap();
    assert!(count().await > 0);
    assert!(engine.drop_unfinished(&db, true).await.unwrap());
    assert_eq!(count().await, 0);
}

/// The drop of a copy that was handed over ends its roles too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handed_over_copy_goes_with_its_roles() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let to = engine.new_database_ref(f.db().tenant_id, Uuid::now_v7());
    let (key, _) = conformance::test_key();
    let new = NewDatabase {
        engine_name: Some(to.engine_name.clone()),
        node_id: to.node_id,
        ..conformance::new_database(to.tenant_id)
    };
    let made = engine
        .copy_database(f.db(), &f.key, &new, &CopyData::Full, &key)
        .await
        .unwrap();
    // As a server that did not make it.
    engine.forget(&to.engine_name);
    assert!(engine.drop_unfinished(&to, true).await.unwrap());
    let mut admin = engine.admin().await.unwrap();
    for role in &made.roles {
        let left: bool = sqlx::query_scalar(
            "select exists(select 1 from pg_catalog.pg_roles where rolname = $1)",
        )
        .persistent(false)
        .bind(&role.role_name)
        .fetch_one(&mut *admin)
        .await
        .unwrap();
        assert!(!left, "{} stays", role.role_name);
    }
}
