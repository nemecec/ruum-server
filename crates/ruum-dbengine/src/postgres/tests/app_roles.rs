//! The app roles of a binding on the data cluster (card D-5): sessions that LOG IN as the app
//! role with its short-lived password, as an app does. Each refusal is Postgres's own answer
//! (an SQLSTATE), never a timeout, and each shows its positive control in the same test first
//! (decision 0006 G).

use super::*;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

/// A table, a view, a sequence and rows of the database's own schema.
async fn seeded(engine: &PostgresEngine) -> Fixture<'_> {
    let f = Fixture::new(engine).await;
    f.migrate(
        "CREATE TABLE notes (id serial PRIMARY KEY, body text NOT NULL, token text); \
         CREATE VIEW note_bodies AS SELECT id, body FROM notes; \
         CREATE MATERIALIZED VIEW note_count AS SELECT count(*) AS n FROM notes;",
    )
    .await
    .expect("migration");
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO notes (body, token) VALUES ('first', 'tok_secret_1'), ('second', NULL)",
        vec![],
    )
    .await
    .expect("insert");
    f
}

async fn app_role(f: &Fixture<'_>, kind: RoleKind, binding: Uuid) -> AppRole {
    f.engine
        .create_app_role(f.db(), kind, binding)
        .await
        .expect("create_app_role")
}

async fn creds(engine: &PostgresEngine, role: &AppRole, valid_for: Duration) -> AppCredentials {
    engine
        .app_credentials(&role.role_ref().unwrap(), valid_for)
        .await
        .expect("app_credentials")
}

/// A session that logs in with `creds` (over TCP with SCRAM, as an app does) to `database`
/// (default: the role's own database).
async fn login(
    engine: &PostgresEngine,
    creds: &AppCredentials,
    database: Option<&str>,
) -> Result<PgConnection, sqlx::Error> {
    let options = engine
        .config
        .connect_options()
        .username(&creds.role_name)
        .password(creds.expose_password())
        .database(database.unwrap_or(&creds.database));
    PgConnection::connect_with(&options).await
}

/// A session with another role name than the one of `creds` (binding B's password on A's role).
async fn login_as(
    engine: &PostgresEngine,
    role_name: &str,
    password: &str,
    database: &str,
) -> Result<PgConnection, sqlx::Error> {
    let options = engine
        .config
        .connect_options()
        .username(role_name)
        .password(password)
        .database(database);
    PgConnection::connect_with(&options).await
}

fn code(e: &sqlx::Error) -> String {
    errors::sqlstate(e).unwrap_or_else(|| format!("no sqlstate: {e}"))
}

/// The SQLSTATE of a failed statement (the session stays usable for the next one).
async fn refused(conn: &mut PgConnection, sql: &str) -> String {
    match psql(conn, sql).await {
        Ok(out) => panic!("{sql} was not refused: {out}"),
        Err(e) => e
            .rsplit_once('(')
            .map(|(_, c)| c.trim_end_matches(')').to_string())
            .unwrap_or(e),
    }
}

async fn ok(conn: &mut PgConnection, sql: &str) -> String {
    psql(conn, sql)
        .await
        .unwrap_or_else(|e| panic!("{sql} failed: {e}"))
}

/// Waits up to `limit` for a session to end (its next statement fails with a lost connection).
async fn ended_within(conn: &mut PgConnection, limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if psql(conn, "SELECT 1").await.is_err() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// The kinds table of `docs/STEP2.md`: lens `base` (real values and secrets), `app_read` reads,
/// `app_write` also writes rows; neither changes the schema or reaches another role.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_role_grants_follow_the_kinds_table() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let binding = Uuid::now_v7();
    let read = app_role(&f, RoleKind::AppRead, binding).await;
    let write = app_role(&f, RoleKind::AppWrite, binding).await;
    let mut r = login(
        &engine,
        &creds(&engine, &read, Duration::from_secs(300)).await,
        None,
    )
    .await
    .expect("app_read logs in");
    let mut w = login(
        &engine,
        &creds(&engine, &write, Duration::from_secs(300)).await,
        None,
    )
    .await
    .expect("app_write logs in");

    // Lens base: the real values, secrets included, through the plain names.
    assert_eq!(ok(&mut r, "SHOW search_path").await, "public, extensions");
    assert_eq!(
        ok(&mut r, "SELECT body, token FROM notes ORDER BY id").await,
        "first|tok_secret_1\nsecond|"
    );
    assert_eq!(ok(&mut r, "SELECT count(*) FROM note_bodies").await, "2");
    assert_eq!(ok(&mut r, "SELECT count(*) FROM note_count").await, "1");
    assert_eq!(
        ok(&mut r, "SELECT session_user::text").await,
        read.role_name
    );
    // app_read cannot write.
    for sql in [
        "INSERT INTO notes (body) VALUES ('x')",
        "UPDATE notes SET body = 'x'",
        "DELETE FROM notes",
    ] {
        assert_eq!(refused(&mut r, sql).await, "42501", "{sql}");
    }
    // app_write writes rows (the sequence of the default too).
    ok(&mut w, "INSERT INTO notes (body) VALUES ('third')").await;
    ok(
        &mut w,
        "UPDATE notes SET body = 'THIRD' WHERE body = 'third'",
    )
    .await;
    ok(&mut w, "DELETE FROM notes WHERE body = 'THIRD'").await;
    // Neither changes the schema, truncates, makes temp tables or reaches server files.
    for conn in [&mut r, &mut w] {
        for (sql, expected) in [
            ("TRUNCATE notes", "42501"),
            ("ALTER TABLE notes ADD COLUMN x int", "42501"),
            ("DROP TABLE notes", "42501"),
            ("CREATE TABLE mine (x int)", "42501"),
            ("CREATE TEMP TABLE mine (x int)", "42501"),
            ("CREATE SCHEMA mine", "42501"),
            ("CREATE INDEX ON notes (body)", "42501"),
            (
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
                "42501",
            ),
            ("COPY notes TO PROGRAM 'id'", "42501"),
            ("COPY notes FROM '/etc/passwd'", "42501"),
            ("SELECT lo_import('/etc/passwd')", "42501"),
            ("SELECT pg_read_file('/etc/passwd')", "42501"),
            ("REFRESH MATERIALIZED VIEW note_count", "42501"),
        ] {
            assert_eq!(refused(conn, sql).await, expected, "{sql}");
        }
    }
    // No escalation: SET ROLE and SET SESSION AUTHORIZATION reach no other role.
    let owner = role_name(&f.created, RoleKind::Owner);
    let mask = role_name(&f.created, RoleKind::Mask);
    for target in [
        owner.as_str(),
        mask.as_str(),
        "ruum_dbhost",
        "postgres",
        &write.role_name,
    ] {
        assert_eq!(
            refused(&mut r, &format!("SET ROLE {}", lens::ident(target))).await,
            "42501",
            "SET ROLE {target}"
        );
        assert_eq!(
            refused(
                &mut r,
                &format!("SET SESSION AUTHORIZATION {}", lens::ident(target))
            )
            .await,
            "42501",
            "SET SESSION AUTHORIZATION {target}"
        );
    }
    // No pseudonym oracle, no key, no Ruum schema.
    for sql in [
        "SELECT ruum_mask.pseudonym('alice@example.com'::text)",
        "SELECT * FROM ruum_mask.key",
        "SELECT * FROM ruum_meta.ident",
        "SELECT * FROM ruum_meta.roles",
        "SELECT * FROM ruum_masked.notes",
        "SELECT * FROM ruum_nosecret.notes",
    ] {
        assert_eq!(refused(&mut r, sql).await, "42501", "{sql}");
        assert_eq!(refused(&mut w, sql).await, "42501", "{sql}");
    }
    // No right in a Ruum schema and no CREATE anywhere (not only a refused function call).
    for conn in [&mut r, &mut w] {
        assert_eq!(
            ok(
                conn,
                "SELECT has_schema_privilege('public', 'USAGE'), \
                 has_schema_privilege('extensions', 'USAGE'), \
                 has_schema_privilege('public', 'CREATE'), \
                 has_schema_privilege('ruum_mask', 'USAGE'), \
                 has_schema_privilege('ruum_meta', 'USAGE'), \
                 has_schema_privilege('ruum_masked', 'USAGE'), \
                 has_schema_privilege('ruum_nosecret', 'USAGE'), \
                 has_database_privilege(current_database(), 'CREATE'), \
                 has_database_privilege(current_database(), 'TEMPORARY')"
            )
            .await,
            "t|t|f|f|f|f|f|f|f"
        );
    }
    // pg_roles: no power, no membership, the connection limit and the role settings.
    for role in [&read, &write] {
        let mut admin = engine.admin().await.unwrap();
        let out = psql(
            &mut admin,
            &format!(
                "SELECT rolcanlogin, rolinherit, rolsuper, rolcreaterole, rolcreatedb, \
                 rolreplication, rolbypassrls, rolconnlimit, \
                 (SELECT count(*) FROM pg_auth_members m WHERE m.member = r.oid), \
                 (SELECT count(*) FROM pg_auth_members m WHERE m.roleid = r.oid \
                    AND m.member <> (SELECT oid FROM pg_roles WHERE rolname = 'ruum_dbhost')) \
                 FROM pg_roles r WHERE rolname = '{}'",
                role.role_name
            ),
        )
        .await
        .unwrap();
        assert_eq!(out, "t|f|f|f|f|f|f|5|0|0", "{}", role.role_name);
    }
    assert_eq!(ok(&mut r, "SHOW statement_timeout").await, "30s");
    assert_eq!(
        ok(&mut r, "SHOW idle_in_transaction_session_timeout").await,
        "1min"
    );
    close(r).await;
    close(w).await;
}

/// `CONNECT` on its own database only: another tenant's database, another database of the
/// same tenant, `postgres` and `template1` refuse the login with 42501.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_role_connects_only_to_its_own_database() {
    let Some(engine) = engine().await else { return };
    let a = seeded(&engine).await;
    let b = Fixture::new(&engine).await;
    let same_tenant = engine
        .create_database(&conformance::new_database(a.db().tenant_id), &a.key)
        .await
        .unwrap();
    let role = app_role(&a, RoleKind::AppWrite, Uuid::now_v7()).await;
    // The other databases have app roles of their own, so a CONNECT given to PUBLIC on them
    // would show here.
    app_role(&b, RoleKind::AppRead, Uuid::now_v7()).await;
    engine
        .create_app_role(&same_tenant.database, RoleKind::AppRead, Uuid::now_v7())
        .await
        .unwrap();
    let c = creds(&engine, &role, Duration::from_secs(300)).await;
    let mut own = login(&engine, &c, None).await.expect("own database");
    assert_eq!(ok(&mut own, "SELECT count(*) FROM notes").await, "2");
    close(own).await;
    for db in [
        b.db().engine_name.as_str(),
        same_tenant.database.engine_name.as_str(),
        "postgres",
        "template1",
    ] {
        match login(&engine, &c, Some(db)).await {
            Ok(_) => panic!("the app role logged in to {db}"),
            Err(e) => assert_eq!(code(&e), "42501", "{db}: {e}"),
        }
    }
    engine.drop_database(&same_tenant.database).await.unwrap();
}

/// The pseudonym function is out of reach on a schema-only branch too (D-3a).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_pseudonym_oracle_on_a_schema_only_branch() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let branch = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::SchemaOnly(MaskPlan::default()),
            &f.key,
        )
        .await
        .unwrap();
    let role = engine
        .create_app_role(&branch.database, RoleKind::AppRead, Uuid::now_v7())
        .await
        .unwrap();
    let mut s = login(
        &engine,
        &creds(&engine, &role, Duration::from_secs(300)).await,
        None,
    )
    .await
    .unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "0");
    for sql in [
        "SELECT ruum_mask.pseudonym('x'::text)",
        "SELECT * FROM ruum_mask.key",
        "SELECT * FROM ruum_masked.notes",
    ] {
        assert_eq!(refused(&mut s, sql).await, "42501", "{sql}");
    }
    close(s).await;
    engine.drop_database(&branch.database).await.unwrap();
}

/// Two bindings, two roles: B's password does not log in as A's role; dropping A ends A's
/// sessions within 5 seconds and leaves B working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bindings_are_separate_and_a_drop_ends_sessions_in_five_seconds() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let a = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let b = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    assert_ne!(a.role_name, b.role_name);
    let ca = creds(&engine, &a, Duration::from_secs(300)).await;
    let cb = creds(&engine, &b, Duration::from_secs(300)).await;
    let mut sa = login(&engine, &ca, None).await.unwrap();
    let mut sb = login(&engine, &cb, None).await.unwrap();
    assert_eq!(ok(&mut sa, "SELECT count(*) FROM notes").await, "2");
    match login_as(&engine, &a.role_name, cb.expose_password(), &ca.database).await {
        Ok(_) => panic!("binding B's password logged in as A's role"),
        Err(e) => assert_eq!(code(&e), "28P01", "{e}"),
    }
    let start = Instant::now();
    engine
        .drop_app_role(&a.role_ref().unwrap())
        .await
        .expect("drop A");
    assert!(
        ended_within(
            &mut sa,
            Duration::from_secs(5).saturating_sub(start.elapsed())
        )
        .await,
        "A's session ended within 5 s"
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    match login(&engine, &ca, None).await {
        Ok(_) => panic!("a dropped role logged in"),
        Err(e) => assert_eq!(code(&e), "28P01", "{e}"),
    }
    let mut admin = engine.admin().await.unwrap();
    assert_eq!(
        psql(
            &mut admin,
            &format!(
                "SELECT count(*) FROM pg_roles WHERE rolname = '{}'",
                a.role_name
            )
        )
        .await
        .unwrap(),
        "0"
    );
    // B keeps working.
    assert_eq!(ok(&mut sb, "SELECT count(*) FROM notes").await, "2");
    close(sb).await;
    let mut sb = login(&engine, &cb, None).await.unwrap();
    assert_eq!(ok(&mut sb, "SELECT count(*) FROM notes").await, "2");
    close(sb).await;
    // A second drop is no error.
    engine.drop_app_role(&a.role_ref().unwrap()).await.unwrap();
}

/// A login after `VALID UNTIL` fails; a new password works and the old one stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passwords_are_short_lived() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let short = creds(&engine, &role, Duration::from_secs(2)).await;
    let s = login(&engine, &short, None)
        .await
        .expect("before VALID UNTIL");
    close(s).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    match login(&engine, &short, None).await {
        Ok(_) => panic!("a login after VALID UNTIL worked"),
        Err(e) => assert_eq!(code(&e), "28P01", "{e}"),
    }
    let first = creds(&engine, &role, Duration::from_secs(300)).await;
    let s = login(&engine, &first, None).await.expect("a new password");
    close(s).await;
    let second = creds(&engine, &role, Duration::from_secs(300)).await;
    assert_ne!(first.expose_password(), second.expose_password());
    match login(&engine, &first, None).await {
        Ok(_) => panic!("the old password still works"),
        Err(e) => assert_eq!(code(&e), "28P01", "{e}"),
    }
    let s = login(&engine, &second, None)
        .await
        .expect("the newest password");
    close(s).await;
    // The role has VALID UNTIL set, close to what was asked.
    let mut admin = engine.admin().await.unwrap();
    let left = psql(
        &mut admin,
        &format!(
            "SELECT extract(epoch FROM rolvaliduntil - now())::int FROM pg_roles \
             WHERE rolname = '{}'",
            role.role_name
        ),
    )
    .await
    .unwrap();
    let left: i64 = left.parse().unwrap();
    assert!((250..=301).contains(&left), "VALID UNTIL in {left} s");
}

/// Suspend ends the open sessions and refuses logins and new passwords; resume lets it in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_ends_sessions_and_refuses_logins() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let c = creds(&engine, &role, Duration::from_secs(300)).await;
    let mut s = login(&engine, &c, None).await.unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    let r = role.role_ref().unwrap();
    engine.suspend_app_role(&r).await.unwrap();
    assert!(ended_within(&mut s, Duration::from_secs(5)).await);
    match login(&engine, &c, None).await {
        Ok(_) => panic!("a suspended role logged in"),
        Err(e) => assert_eq!(code(&e), "28000", "{e}"),
    }
    assert!(matches!(
        engine.app_credentials(&r, Duration::from_secs(60)).await,
        Err(EngineError::PermissionDenied(_))
    ));
    engine.resume_app_role(&r).await.unwrap();
    let c = creds(&engine, &role, Duration::from_secs(300)).await;
    let mut s = login(&engine, &c, None).await.expect("resumed");
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    close(s).await;
}

/// The backends that log in to `database` and that `pg_stat_activity` does not show yet: past the
/// check of the role (Postgres locks the database after it), before the end of the login.
async fn logging_in(engine: &PostgresEngine, database: &str) -> Vec<i32> {
    let mut admin = engine.admin().await.unwrap();
    sqlx::query_scalar(
        "select l.pid from pg_catalog.pg_locks l
          where l.locktype = 'object' and l.granted
            and l.classid = 'pg_catalog.pg_database'::pg_catalog.regclass
            and l.objid = (select oid from pg_catalog.pg_database where datname = $1)
            and not exists (select 1 from pg_catalog.pg_stat_activity a where a.pid = l.pid)",
    )
    .persistent(false)
    .bind(database)
    .fetch_all(&mut *admin)
    .await
    .unwrap()
}

/// A login that takes `seconds` after the check of its role, and its task, once it is there. The wait ends early on any signal to the backend (another
/// test's `CREATE DATABASE` sends one), so a login that came through meanwhile is started again.
async fn login_in_progress(
    engine: &PostgresEngine,
    c: &AppCredentials,
    seconds: &str,
) -> tokio::task::JoinHandle<Result<PgConnection, sqlx::Error>> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        let before = logging_in(engine, &c.database).await;
        let options = engine
            .config
            .connect_options()
            .username(&c.role_name)
            .password(c.expose_password())
            .database(&c.database)
            .options([("post_auth_delay", seconds)]);
        let task = tokio::spawn(async move { PgConnection::connect_with(&options).await });
        while !task.is_finished() && start.elapsed() < Duration::from_secs(60) {
            let now = logging_in(engine, &c.database).await;
            if now.iter().any(|p| !before.contains(p)) {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        close(task.await.unwrap().expect("the app logs in")).await;
    }
    panic!("no login stayed in progress");
}

/// Card T-508: a login that passed the check of its role before the role lost its login ends too.
/// Postgres shows a session in `pg_stat_activity` at the end of the login only, so such a session
/// was in no list. Neither a suspend nor a drop leaves a session that works; another app's login in
/// progress goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_in_progress_does_not_outlive_the_end_of_its_role() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    for drop_it in [false, true] {
        let other = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
        let other_creds = creds(&engine, &other, Duration::from_secs(300)).await;
        let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
        let c = creds(&engine, &role, Duration::from_secs(300)).await;
        let bystander = login_in_progress(&engine, &other_creds, "20").await;
        let late = login_in_progress(&engine, &c, "20").await;
        let r = role.role_ref().unwrap();
        if drop_it {
            engine.drop_app_role(&r).await.unwrap();
        } else {
            engine.suspend_app_role(&r).await.unwrap();
        }
        // The login may still answer, but no statement works on it.
        if let Ok(mut conn) = late.await.unwrap() {
            assert!(
                psql(&mut conn, "SELECT 1").await.is_err(),
                "a login in progress outlived the end of its role (drop: {drop_it})"
            );
        }
        let mut b = bystander.await.unwrap().expect("the other app logs in");
        assert_eq!(ok(&mut b, "SELECT count(*) FROM notes").await, "2");
        close(b).await;
    }
}

/// Card T-508 (review): an autovacuum worker holds locks and shows no user, and it is no login: the
/// end of a role does not wait for it. The slow worker is one of the server's own, so the test waits
/// for the launcher (once a minute per database); the only time in it is that limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_autovacuum_worker_is_not_a_login_in_progress() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    psql(
        &mut owner,
        "CREATE TABLE slow (id integer, filler text) WITH (fillfactor = 10, \
           autovacuum_vacuum_threshold = 0, autovacuum_vacuum_scale_factor = 0, \
           autovacuum_vacuum_cost_delay = 100, autovacuum_vacuum_cost_limit = 1); \
         INSERT INTO slow SELECT g, repeat('x', 500) FROM generate_series(1, 1000) g; \
         DELETE FROM slow WHERE id % 2 = 0",
    )
    .await
    .unwrap();
    close(owner).await;
    let start = Instant::now();
    loop {
        let worker = nameless_lock_holders(&engine, f.db()).await;
        let logins = super::super::app_roles::logins(&engine).await.unwrap();
        let after = nameless_lock_holders(&engine, f.db()).await;
        // Seen before and after: it held its locks all the time between.
        if let Some(pid) = worker.iter().find(|p| after.contains(p)) {
            assert!(
                !logins.iter().any(|(p, _)| p == pid),
                "an autovacuum worker counts as a login in progress"
            );
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(300),
            "no autovacuum worker came to the database"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The server's own processes that work in `database` and hold a lock.
async fn nameless_lock_holders(engine: &PostgresEngine, database: &DatabaseRef) -> Vec<i32> {
    let name = engine.resolve(database).await.unwrap().name.clone();
    let mut admin = engine.admin().await.unwrap();
    sqlx::query_scalar(
        "select a.pid from pg_catalog.pg_stat_activity a
          where a.usename is null and a.datname = $1
            and exists (select 1 from pg_catalog.pg_locks l where l.pid = a.pid)",
    )
    .persistent(false)
    .bind(name)
    .fetch_all(&mut *admin)
    .await
    .unwrap()
}

/// A login whose last answer to the password check waits for the returned `Notify`, once it is there.
async fn waiting_login(
    engine: &PostgresEngine,
    c: &AppCredentials,
) -> (
    tokio::task::JoinHandle<Result<PgConnection, sqlx::Error>>,
    Arc<tokio::sync::Notify>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = engine.config.connect_options();
    let upstream = format!("{}:{}", target.get_host(), target.get_port());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    let (at, open) = (reached.clone(), go.clone());
    tokio::spawn(async move {
        let (client, _) = listener.accept().await.unwrap();
        let server = tokio::net::TcpStream::connect(upstream).await.unwrap();
        let (mut from_client, mut to_client) = client.into_split();
        let (mut from_server, mut to_server) = server.into_split();
        tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_client).await });
        let mut buf = vec![0u8; 8192];
        // Without TLS: the startup message, the first SCRAM message, then the proof.
        for message in 0.. {
            let n = from_client.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            if message == 2 {
                at.notify_one();
                open.notified().await;
            }
            if to_server.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    });
    let options = target
        .host("127.0.0.1")
        .port(port)
        .ssl_mode(sqlx::postgres::PgSslMode::Disable)
        .username(&c.role_name)
        .password(c.expose_password())
        .database(&c.database);
    let late = tokio::spawn(async move { PgConnection::connect_with(&options).await });
    tokio::time::timeout(Duration::from_secs(60), reached.notified())
        .await
        .expect("the login reached its last answer");
    (late, go)
}

/// Card T-508: a login whose password check runs while the role loses its login is refused at its
/// end, and it does not hold the end of the role up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_that_waits_in_its_password_check_is_refused() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let c = creds(&engine, &role, Duration::from_secs(300)).await;
    let (late, go) = waiting_login(&engine, &c).await;
    engine
        .suspend_app_role(&role.role_ref().unwrap())
        .await
        .unwrap();
    assert!(
        !late.is_finished(),
        "the login ended before its last answer"
    );
    go.notify_one();
    match late.await.unwrap() {
        Ok(_) => panic!("a login that waited in its password check came in"),
        Err(e) => assert_eq!(code(&e), "28000", "{e}"),
    }
}

/// The repair of the role of a binding.
async fn repair(f: &Fixture<'_>, role: &AppRole) -> Result<AppRole, EngineError> {
    f.engine
        .create_app_role(f.db(), role.kind, role.binding)
        .await
}

/// Backlog T508-1: a role goes to the next version while a login of the version before it is in
/// progress. The start does not wait for it, and Postgres refuses the login at its end. So for both
/// roles of the binding, which stay one role for the platform, with the rights that they had. The
/// roles are the same ones, also after a restore in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_from_before_a_hand_over_is_refused() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let life = Duration::from_secs(300);
    let roles = async || {
        let mut conn = dbhost(&engine, f.db()).await;
        let oids = psql(
            &mut conn,
            "SELECT string_agg(second || ' ' || role_name::regrole::oid, ',' ORDER BY second) \
               FROM ruum_meta.roles WHERE binding IS NOT NULL",
        )
        .await
        .unwrap();
        close(conn).await;
        oids
    };
    let mut before = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let mut last = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let made = roles().await;
    let point = engine.create_restore_point(f.db()).await.unwrap();
    for _ in 0..2 {
        let (late, go) = waiting_login(&engine, &before).await;
        let next = creds_for(&engine, &role, Uuid::now_v7(), life).await;
        assert!(!late.is_finished(), "the start did not wait for the login");
        assert_ne!(next.role_name, before.role_name);
        go.notify_one();
        match late.await.unwrap() {
            Ok(_) => panic!("a login of the version before came in after the hand-over"),
            Err(e) => assert_eq!(code(&e), "28000", "{e}"),
        }
        assert_eq!(live_sessions_of(&engine, &next.role_name).await, "0");
        assert!(logs_in(&engine, &last).await, "the other version goes on");
        let mut s = login(&engine, &next, None).await.unwrap();
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
        assert_eq!(ok(&mut s, "SHOW search_path").await, "public, extensions");
        close(s).await;
        (before, last) = (last, next);
    }
    assert_eq!(roles().await, made);
    repair(&f, &role).await.unwrap();
    assert_eq!(engine.app_roles(f.db()).await.unwrap().len(), 1);
    engine
        .restore_in_place(f.db(), &point, &f.key)
        .await
        .unwrap();
    assert_eq!(roles().await, made);
    for c in [&before, &last] {
        let mut s = login(&engine, c, None).await.unwrap();
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
        close(s).await;
    }
    let all = [before.role_name.clone(), last.role_name.clone()];
    engine
        .drop_app_role(&role.role_ref().unwrap())
        .await
        .unwrap();
    for name in &all {
        assert_eq!(role_count(&engine, name).await, "0");
    }
}

/// Card DB-GATE: a binding of an earlier release, whose rows do not say which role is the second one,
/// stays one role for the platform after a hand-over, whichever of its two roles goes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_role_of_an_earlier_release_keeps_its_place() {
    let Some(engine) = engine().await else { return };
    let life = Duration::from_secs(300);
    for second_goes in [false, true] {
        let f = seeded(&engine).await;
        let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
        let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
        let two = creds_for(&engine, &role, Uuid::now_v7(), life).await;
        let second_name = crate::postgres::app_roles::second_name;
        assert_eq!(two.role_name, second_name(&one.role_name));
        if second_goes {
            // The first role was given again under its own name, as that release did it.
            let mut admin = engine.admin().await.unwrap();
            let comment = psql(
                &mut admin,
                &format!(
                    "SELECT shobj_description('{}'::regrole, 'pg_authid')",
                    one.role_name
                ),
            )
            .await
            .unwrap();
            let (base, _) = comment.rsplit_once(" for ").unwrap();
            psql(
                &mut admin,
                &format!(
                    "COMMENT ON ROLE {} IS '{base} for 0123456789abcdef 9999999999999999'",
                    lens::ident(&one.role_name)
                ),
            )
            .await
            .unwrap();
        }
        let mut conn = dbhost(&engine, f.db()).await;
        psql(&mut conn, "ALTER TABLE ruum_meta.roles DROP COLUMN second")
            .await
            .unwrap();
        close(conn).await;
        assert_eq!(engine.app_roles(f.db()).await.unwrap().len(), 1);
        let next = creds_for(&engine, &role, Uuid::now_v7(), life).await;
        assert!(![&one.role_name, &two.role_name].contains(&&next.role_name));
        let (first, second) = if second_goes {
            (&one.role_name, &next.role_name)
        } else {
            (&next.role_name, &two.role_name)
        };
        let mut conn = dbhost(&engine, f.db()).await;
        assert_eq!(
            psql(
                &mut conn,
                "SELECT string_agg(role_name || ' ' || second, ',' ORDER BY second) \
                   FROM ruum_meta.roles WHERE binding IS NOT NULL",
            )
            .await
            .unwrap(),
            format!("{first} false,{second} true"),
            "the second role goes: {second_goes}"
        );
        close(conn).await;
        let listed = engine.app_roles(f.db()).await.unwrap();
        assert_eq!(listed.len(), 1, "the second role goes: {second_goes}");
        assert_eq!(&listed[0].role_name, first);
    }
}

/// Backlog T508-1: a login that ends after the repair looked at its ended password ends with the
/// next repair. Nothing waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_on_an_ended_password_ends_with_the_next_repair() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let v2 = Uuid::now_v7();
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let two = creds_for(&engine, &role, v2, life).await;
    let mut new = login(&engine, &two, None).await.unwrap();
    let (late, go) = waiting_login(&engine, &one).await;
    let short = Duration::from_secs(1);
    engine
        .end_older_app_credentials(&role.role_ref().unwrap(), v2, short)
        .await
        .unwrap();
    tokio::time::sleep(short + Duration::from_millis(300)).await;
    repair(&f, &role).await.expect("no login blocks a repair");
    assert!(!late.is_finished(), "nothing waited for the login");
    assert!(!logs_in(&engine, &one).await);
    go.notify_one();
    // Control: Postgres lets it in.
    let mut old = late.await.unwrap().expect("the login ends well");
    ok(&mut old, "SELECT 1").await;
    repair(&f, &role).await.unwrap();
    assert!(psql(&mut old, "SELECT 1").await.is_err());
    assert_eq!(ok(&mut new, "SELECT count(*) FROM notes").await, "2");
    close(new).await;
}

/// Backlog T508-1: sessions on an ended password that do not end are an error of the repair. It does
/// the rest of its work before it says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_that_do_not_end_fail_the_repair() {
    let Some(engine) = engine().await else { return };
    let life = Duration::from_secs(300);
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let v2 = Uuid::now_v7();
    let two = creds_for(&engine, &role, v2, life).await;
    let mut old = login(&engine, &one, None).await.unwrap();
    let short = Duration::from_secs(1);
    engine
        .end_older_app_credentials(&role.role_ref().unwrap(), v2, short)
        .await
        .unwrap();
    tokio::time::sleep(short + Duration::from_millis(300)).await;
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    let take = format!(
        "REVOKE SELECT ON notes FROM {}, {}",
        lens::ident(&one.role_name),
        lens::ident(&two.role_name)
    );
    ok(&mut owner, &take).await;
    close(owner).await;
    engine.fail_end.store(true, SeqCst);
    let answer = repair(&f, &role).await;
    engine.fail_end.store(false, SeqCst);
    assert!(
        matches!(answer, Err(EngineError::Internal(_))),
        "the repair hides sessions that did not end: {answer:?}"
    );
    ok(&mut old, "SELECT 1").await;
    let mut s = login(&engine, &two, None).await.unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    close(s).await;
    repair(&f, &role).await.expect("the next repair");
    assert!(psql(&mut old, "SELECT 1").await.is_err());
}

/// Backlog T-621: no session outlives the password of its role past the next repair, also when the
/// binding has only one role and when no password of its two roles works any more. A role that never
/// had a password is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_session_outlives_the_last_password_of_a_binding() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let life = Duration::from_secs(3);
    for roles in [1, 2] {
        let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
        engine.fail_end.store(true, SeqCst);
        let fresh = repair(&f, &role).await;
        engine.fail_end.store(false, SeqCst);
        fresh.expect("nothing to end on a new role");
        let mut open = Vec::new();
        let mut used = Vec::new();
        for _ in 0..roles {
            let c = creds_for(&engine, &role, Uuid::now_v7(), life).await;
            open.push(login(&engine, &c, None).await.unwrap());
            used.push(c);
        }
        used.dedup_by(|a, b| a.role_name == b.role_name);
        assert_eq!(used.len(), roles, "a role of its own for each holder");
        repair(&f, &role).await.unwrap();
        for s in &mut open {
            ok(s, "SELECT 1").await;
        }
        tokio::time::sleep(life + Duration::from_millis(300)).await;
        // An end that fails is the error of the repair, and the next repair tries again.
        engine.fail_end.store(true, SeqCst);
        let answer = repair(&f, &role).await;
        engine.fail_end.store(false, SeqCst);
        assert!(
            matches!(answer, Err(EngineError::Internal(_))),
            "{roles}: {answer:?}"
        );
        // Control: Postgres itself does not end them.
        for s in &mut open {
            ok(s, "SELECT 1").await;
        }
        repair(&f, &role).await.expect("the next repair");
        for s in &mut open {
            assert!(psql(s, "SELECT 1").await.is_err(), "{roles}");
        }
        let c = creds(&engine, &role, Duration::from_secs(300)).await;
        let mut s = login(&engine, &c, None).await.expect("a new password");
        repair(&f, &role).await.unwrap();
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
        close(s).await;
    }
}

/// Tables of a later schema change reach the app role through the default privileges (an
/// `owner` statement, no migration), and a migration that drops or revokes keeps the grants
/// (the engine grants again after it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn later_tables_reach_the_app_role() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let read = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let write = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    // Default privileges only: DDL in an owner session, which runs no re-grant.
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "CREATE TABLE later (id serial PRIMARY KEY, x int)",
        vec![],
    )
    .await
    .unwrap();
    let mut r = login(
        &engine,
        &creds(&engine, &read, Duration::from_secs(300)).await,
        None,
    )
    .await
    .unwrap();
    let mut w = login(
        &engine,
        &creds(&engine, &write, Duration::from_secs(300)).await,
        None,
    )
    .await
    .unwrap();
    ok(&mut w, "INSERT INTO later (x) VALUES (1)").await;
    assert_eq!(ok(&mut r, "SELECT count(*) FROM later").await, "1");
    assert_eq!(
        refused(&mut r, "INSERT INTO later (x) VALUES (2)").await,
        "42501"
    );
    // A migration drops and makes a table again and revokes another: the grants follow.
    f.migrate(&format!(
        "DROP VIEW note_bodies; DROP MATERIALIZED VIEW note_count; DROP TABLE notes; \
         CREATE TABLE notes (id serial PRIMARY KEY, body text); \
         REVOKE ALL ON later FROM {r}, {w};",
        r = lens::ident(&read.role_name),
        w = lens::ident(&write.role_name),
    ))
    .await
    .unwrap();
    ok(&mut w, "INSERT INTO notes (body) VALUES ('again')").await;
    assert_eq!(ok(&mut r, "SELECT count(*) FROM notes").await, "1");
    assert_eq!(ok(&mut r, "SELECT count(*) FROM later").await, "1");
    ok(&mut w, "INSERT INTO later (x) VALUES (3)").await;
    close(r).await;
    close(w).await;
}

/// The connection limit of a role holds, and the cluster budget refuses a new app role before
/// it exists (no role, no row).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_limits_and_the_budget() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let c = creds(&engine, &role, Duration::from_secs(300)).await;
    let mut open = Vec::new();
    for _ in 0..engine.config.app_connection_limit {
        open.push(login(&engine, &c, None).await.expect("within the limit"));
    }
    match login(&engine, &c, None).await {
        Ok(_) => panic!("a login over the role's connection limit worked"),
        Err(e) => assert_eq!(code(&e), "53300", "{e}"),
    }
    for s in open {
        close(s).await;
    }
    // A budget of 0: every new app role is refused, before the role or its row exists.
    let Some(tight) = engine_with(|c| c.app_connection_budget = Some(0)).await else {
        return;
    };
    let before = tight.app_roles(f.db()).await.unwrap().len();
    match tight
        .create_app_role(f.db(), RoleKind::AppWrite, Uuid::now_v7())
        .await
    {
        Err(EngineError::PermissionDenied(m)) => assert_eq!(m, "app_connection_budget"),
        other => panic!("over the budget: {other:?}"),
    }
    assert_eq!(tight.app_roles(f.db()).await.unwrap().len(), before);
    // An existing role is no new connection: asking for it again works.
    let again = tight
        .create_app_role(f.db(), RoleKind::AppRead, role.binding)
        .await
        .unwrap();
    assert_eq!(again.role_name, role.role_name);
}

/// Backlog D5-10 (card B-1d): the app roles of one tenant hold at most the tenant's share of
/// the app budget, counted across its databases under the budget lock; another tenant still
/// gets a role, an existing role is no new connection, and the comment of a role names its
/// tenant only by a neutral tag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tenant_holds_at_most_its_share_of_the_budget() {
    let Some(engine) = engine_with(|c| c.app_tenant_share = Some(2 * c.app_connection_limit)).await
    else {
        return;
    };
    let a = Fixture::new(&engine).await;
    // A second database of the same tenant.
    let a2 = engine
        .create_database(
            &conformance::new_database(a.db().tenant_id),
            &conformance::test_key().0,
        )
        .await
        .unwrap()
        .database;
    let first = app_role(&a, RoleKind::AppRead, Uuid::now_v7()).await;
    engine
        .create_app_role(&a2, RoleKind::AppWrite, Uuid::now_v7())
        .await
        .expect("the second role fits the share");
    for (db, what) in [(a.db(), "the same database"), (&a2, "another database")] {
        match engine
            .create_app_role(db, RoleKind::AppRead, Uuid::now_v7())
            .await
        {
            Err(EngineError::PermissionDenied(m)) => assert_eq!(m, "app_connection_budget"),
            other => panic!("a third role of the tenant on {what}: {other:?}"),
        }
    }
    // The refused roles left no row.
    assert_eq!(engine.app_roles(a.db()).await.unwrap().len(), 1);
    assert_eq!(engine.app_roles(&a2).await.unwrap().len(), 1);
    // An existing role is no new connection.
    let again = engine
        .create_app_role(a.db(), RoleKind::AppRead, first.binding)
        .await
        .unwrap();
    assert_eq!(again.role_name, first.role_name);
    // Another tenant has a share of its own.
    let b = Fixture::new(&engine).await;
    app_role(&b, RoleKind::AppRead, Uuid::now_v7()).await;
    // The comment holds a tag, not the tenant ID.
    let mut admin = engine.admin().await.unwrap();
    let comment = psql(
        &mut admin,
        &format!(
            "SELECT shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = {}",
            lens::literal(&first.role_name)
        ),
    )
    .await
    .unwrap();
    drop(admin);
    assert_eq!(
        comment,
        crate::postgres::app_roles::tenant_tag(a.db().tenant_id)
    );
    assert!(
        !comment.contains(&a.db().tenant_id.to_string()),
        "{comment}"
    );
    assert!(
        !comment.contains(&a.db().tenant_id.simple().to_string()),
        "{comment}"
    );
}

/// `temp_file_limit` is a role setting the app cannot raise. The cluster set-up
/// (`deploy/dev/postgres-data/initdb/10-ruum-data.sh`) lets ruum_dbhost set it (backlog D5-3,
/// card B-1d): no superuser grant here, and the engine requires the limit (the default).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temp_file_limit_is_set_and_the_app_cannot_raise_it() {
    let Some(engine) = engine().await else { return };
    assert!(
        engine.config.app_require_temp_file_limit,
        "the tests run with the default"
    );
    let mut admin = engine.admin().await.unwrap();
    assert_eq!(
        psql(
            &mut admin,
            "SELECT has_parameter_privilege('temp_file_limit', 'SET')::text"
        )
        .await
        .unwrap(),
        "true",
        "the cluster set-up grants SET on temp_file_limit to ruum_dbhost"
    );
    drop(admin);
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let mut s = login(
        &engine,
        &creds(&engine, &role, Duration::from_secs(300)).await,
        None,
    )
    .await
    .unwrap();
    assert_eq!(ok(&mut s, "SHOW temp_file_limit").await, "1GB");
    assert_eq!(refused(&mut s, "SET temp_file_limit = -1").await, "42501");
    assert_eq!(
        refused(
            &mut s,
            &format!(
                "ALTER ROLE {} SET temp_file_limit = -1",
                lens::ident(&role.role_name)
            )
        )
        .await,
        "42501"
    );
    close(s).await;
}

/// The ACL entries of a database that name `role`: tables, columns, functions, schemas, types,
/// default privileges (as grantee or owner) and policies.
async fn mentions(engine: &PostgresEngine, db: &DatabaseRef, role: &str) -> String {
    let mut conn = dbhost(engine, db).await;
    let out = psql(
        &mut conn,
        &format!(
            "WITH r AS (SELECT oid FROM pg_roles WHERE rolname = '{role}')
             SELECT (SELECT count(*) FROM pg_class c, aclexplode(c.relacl) a, r WHERE a.grantee = r.oid)
                  + (SELECT count(*) FROM pg_attribute t, aclexplode(t.attacl) a, r WHERE a.grantee = r.oid)
                  + (SELECT count(*) FROM pg_proc p, aclexplode(p.proacl) a, r WHERE a.grantee = r.oid)
                  + (SELECT count(*) FROM pg_namespace n, aclexplode(n.nspacl) a, r WHERE a.grantee = r.oid)
                  + (SELECT count(*) FROM pg_type t, aclexplode(t.typacl) a, r WHERE a.grantee = r.oid)
                  + (SELECT count(*) FROM pg_default_acl d, aclexplode(d.defaclacl) a, r WHERE a.grantee = r.oid)
                  + (SELECT count(*) FROM pg_default_acl d, r WHERE d.defaclrole = r.oid)
                  + (SELECT count(*) FROM pg_policy p, r WHERE r.oid = ANY (p.polroles))
                  + (SELECT count(*) FROM pg_shdepend d, r WHERE d.refobjid = r.oid
                       AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()))"
        ),
    )
    .await
    .unwrap();
    close(conn).await;
    out
}

/// Copies never carry app grants: a full copy, a schema-only copy and a restore into a new
/// database name no app role of the source (also not one that made default
/// privileges of its own, nor a policy that names it), and the source's role, given `CONNECT`
/// on the copy by the superuser, reads nothing there. The source's role keeps working, and is
/// dropped while the restore point exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_carry_no_app_grants() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let read = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let write = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    // A policy that names the app role (a tenant migration may write one).
    f.migrate(&format!(
        "ALTER TABLE notes ENABLE ROW LEVEL SECURITY; \
         CREATE POLICY app_reads ON notes FOR SELECT TO {} USING (true); \
         CREATE POLICY everyone ON notes FOR ALL TO {}, public USING (true);",
        lens::ident(&read.role_name),
        lens::ident(&read.role_name),
    ))
    .await
    .unwrap();
    let cr = creds(&engine, &read, Duration::from_secs(300)).await;
    let cw = creds(&engine, &write, Duration::from_secs(300)).await;
    // Default privileges the app role makes for itself (any role may).
    let mut w = login(&engine, &cw, None).await.unwrap();
    ok(
        &mut w,
        "ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC; \
         ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC; \
         ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC",
    )
    .await;
    close(w).await;
    for role in [&read, &write] {
        assert_ne!(mentions(&engine, f.db(), &role.role_name).await, "0");
    }
    let point = engine.create_restore_point(f.db()).await.unwrap();
    let new = || conformance::new_database(f.db().tenant_id);
    let full = engine
        .copy_database(f.db(), &f.key, &new(), &CopyData::Full, &f.key)
        .await
        .unwrap();
    let schema_only = engine
        .copy_database(
            f.db(),
            &f.key,
            &new(),
            &CopyData::SchemaOnly(MaskPlan::default()),
            &f.key,
        )
        .await
        .unwrap();
    let restored = engine
        .restore_into_new(f.db(), &point, &new(), &f.key)
        .await
        .unwrap();
    for copy in [&full, &schema_only, &restored] {
        assert!(engine.app_roles(&copy.database).await.unwrap().is_empty());
        for role in [&read, &write] {
            assert_eq!(
                mentions(&engine, &copy.database, &role.role_name).await,
                "0",
                "the copy names the source's app role {}",
                role.role_name
            );
        }
        // The policy that named only the app role is gone; the other one keeps its other role.
        let mut conn = dbhost(&engine, &copy.database).await;
        assert_eq!(
            psql(
                &mut conn,
                "SELECT string_agg(polname, ',' ORDER BY polname) FROM pg_policy"
            )
            .await
            .unwrap(),
            "everyone"
        );
        close(conn).await;
    }
    // The superuser gives the source's role CONNECT on the full copy: it reads nothing.
    if superuser(
        "postgres",
        &format!(
            "GRANT CONNECT ON DATABASE {} TO {}",
            lens::ident(&full.database.engine_name),
            lens::ident(&read.role_name)
        ),
    )
    .is_some()
    {
        let mut s = login(&engine, &cr, Some(&full.database.engine_name))
            .await
            .expect("CONNECT given by the superuser");
        // No USAGE on its schema: the name does not resolve, the qualified name is refused.
        for (sql, expected) in [
            ("SELECT count(*) FROM notes", "42P01"),
            ("SELECT count(*) FROM public.notes", "42501"),
            ("SELECT count(*) FROM public.note_bodies", "42501"),
        ] {
            assert_eq!(refused(&mut s, sql).await, expected, "{sql}");
        }
        close(s).await;
    }
    // The source's roles keep working.
    let mut s = login(&engine, &cr, None).await.unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    close(s).await;
    // The copies go first (the superuser's CONNECT on one of them names the role).
    for copy in [full, schema_only, restored] {
        engine.drop_database(&copy.database).await.unwrap();
    }
    // The roles drop while the restore point exists (they leave it too), with their default
    // privileges and policies.
    for role in [&read, &write] {
        engine
            .drop_app_role(&role.role_ref().unwrap())
            .await
            .expect("drop with a restore point");
        assert_eq!(mentions(&engine, f.db(), &role.role_name).await, "0");
    }
    let mut conn = dbhost(&engine, f.db()).await;
    assert_eq!(
        psql(
            &mut conn,
            "SELECT string_agg(polname, ',' ORDER BY polname) FROM pg_policy"
        )
        .await
        .unwrap(),
        "everyone"
    );
    close(conn).await;
}

/// A restore in place keeps the app roles of now (not those of the restore point), with their
/// grants; a role made after the restore point reads the restored tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_in_place_keeps_the_app_roles_of_now() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let early = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let point = engine.create_restore_point(f.db()).await.unwrap();
    let late = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO notes (body) VALUES ('after the point')",
        vec![],
    )
    .await
    .unwrap();
    engine
        .restore_in_place(f.db(), &point, &f.key)
        .await
        .unwrap();
    let mut names: Vec<_> = engine
        .app_roles(f.db())
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.role_name)
        .collect();
    names.sort();
    let mut expected = vec![early.role_name.clone(), late.role_name.clone()];
    expected.sort();
    assert_eq!(names, expected);
    for role in [&early, &late] {
        let mut s = login(
            &engine,
            &creds(&engine, role, Duration::from_secs(300)).await,
            None,
        )
        .await
        .unwrap();
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
        close(s).await;
    }
    // The restore makes the database again and grants CONNECT to its app roles only (backlog
    // T-269): an app role of another database logs in to its own database (the positive
    // control) and is refused on the restored one with 42501.
    let other = Fixture::new(&engine).await;
    let outsider = app_role(&other, RoleKind::AppRead, Uuid::now_v7()).await;
    let oc = creds(&engine, &outsider, Duration::from_secs(300)).await;
    let own = login(&engine, &oc, None)
        .await
        .expect("the other app role logs in to its own database");
    close(own).await;
    match login(&engine, &oc, Some(f.db().engine_name.as_str())).await {
        Ok(_) => panic!("an app role of another database logged in to the restored database"),
        Err(e) => assert_eq!(code(&e), "42501", "{e}"),
    }
}

/// `drop_database` leaves no app role of the database in the cluster; the seven roles of step 2
/// are made as before, and the platform never runs a statement as an app role.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drop_database_leaves_no_app_role() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let kinds: Vec<_> = f.created.roles.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, RoleKind::ALL);
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let c = creds(&engine, &role, Duration::from_secs(300)).await;
    let mut s = login(&engine, &c, None).await.unwrap();
    assert!(matches!(
        f.engine
            .execute(
                &role.role_ref().unwrap(),
                &f.key,
                &StatementRequest {
                    sql: "SELECT 1".into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(5),
                    max_rows: 1,
                    max_bytes: None,
                },
            )
            .await,
        Err(EngineError::InvalidRole(_))
    ));
    engine.drop_database(f.db()).await.unwrap();
    assert!(ended_within(&mut s, Duration::from_secs(5)).await);
    let mut admin = engine.admin().await.unwrap();
    assert_eq!(
        psql(
            &mut admin,
            &format!(
                "SELECT count(*) FROM pg_roles WHERE rolname = '{}'",
                role.role_name
            )
        )
        .await
        .unwrap(),
        "0"
    );
}

/// The password is in no log line: the tracing output of the engine while it makes a role,
/// issues passwords, logs in, suspends and drops never holds one, nor does an error or `Debug`.
#[tokio::test(flavor = "current_thread")]
async fn passwords_are_never_logged() {
    use std::io::Write;
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let mut passwords = Vec::new();
    for _ in 0..3 {
        let c = creds(&engine, &role, Duration::from_secs(300)).await;
        tracing::info!(credentials = ?c, shown = %c, "issued");
        let s = login(&engine, &c, None).await.unwrap();
        close(s).await;
        passwords.push(c.expose_password().to_string());
    }
    let r = role.role_ref().unwrap();
    engine.suspend_app_role(&r).await.unwrap();
    let refused = engine.app_credentials(&r, Duration::from_secs(60)).await;
    tracing::info!(error = ?refused, "refused while suspended");
    engine.resume_app_role(&r).await.unwrap();
    engine.drop_app_role(&r).await.unwrap();
    let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(out.contains("issued"), "the capture works: {out}");
    for pw in &passwords {
        assert!(!out.contains(pw.as_str()), "a password is in the log");
    }
}

/// How many roles named `name` the cluster has.
async fn role_count(engine: &PostgresEngine, name: &str) -> String {
    let mut admin = engine.admin().await.unwrap();
    psql(
        &mut admin,
        &format!("SELECT count(*) FROM pg_roles WHERE rolname = '{name}'"),
    )
    .await
    .unwrap()
}

/// The owner kind's role of a fixture.
fn owner_of<'a>(f: &'a Fixture<'_>) -> &'a str {
    &f.created
        .roles
        .iter()
        .find(|r| r.kind == RoleKind::Owner)
        .unwrap()
        .role_name
}

/// Large objects (review D-5, 1): an app role cannot make one (the cluster set-up revokes the
/// volatile `lo_*` functions from `PUBLIC`). One that the superuser gives it blocks neither a
/// copy nor the drop of the role: a copy gives it to its owner, a drop to the database's
/// owner, also in the restore point; a large-object grant to another app role leaves with that
/// role.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_objects_of_an_app_role_block_neither_copies_nor_the_drop() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let read = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let other = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let mut s = login(
        &engine,
        &creds(&engine, &read, Duration::from_secs(300)).await,
        None,
    )
    .await
    .unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    assert_eq!(refused(&mut s, "SELECT lo_create(0)").await, "42501");
    assert_eq!(
        refused(&mut s, "SELECT lo_from_bytea(0, decode('6869', 'hex'))").await,
        "42501"
    );
    close(s).await;
    let Some(made) = superuser(
        &f.db().engine_name,
        &format!(
            "SELECT lo_create(0) \\gset\n\
             SELECT lo_from_bytea(0, decode('6869', 'hex')) AS second \\gset\n\
             ALTER LARGE OBJECT :lo_create OWNER TO {r};\n\
             ALTER LARGE OBJECT :second OWNER TO {r};\n\
             GRANT SELECT ON LARGE OBJECT :lo_create TO {o};\n\
             SELECT count(*) FROM pg_largeobject_metadata;",
            r = lens::ident(&read.role_name),
            o = lens::ident(&other.role_name),
        ),
    ) else {
        return;
    };
    assert_eq!(made.trim(), "2", "{made}");
    assert_ne!(mentions(&engine, f.db(), &read.role_name).await, "0");
    assert_ne!(mentions(&engine, f.db(), &other.role_name).await, "0");
    let point = engine.create_restore_point(f.db()).await.unwrap();
    let new = || conformance::new_database(f.db().tenant_id);
    let full = engine
        .copy_database(f.db(), &f.key, &new(), &CopyData::Full, &f.key)
        .await
        .expect("a full copy");
    let schema_only = engine
        .copy_database(
            f.db(),
            &f.key,
            &new(),
            &CopyData::SchemaOnly(MaskPlan::default()),
            &f.key,
        )
        .await
        .expect("a schema-only copy");
    let restored = engine
        .restore_into_new(f.db(), &point, &new(), &f.key)
        .await
        .expect("a restore into a new database");
    for copy in [&full, &schema_only, &restored] {
        for role in [&read, &other] {
            assert_eq!(
                mentions(&engine, &copy.database, &role.role_name).await,
                "0"
            );
        }
    }
    for copy in [full, schema_only, restored] {
        engine.drop_database(&copy.database).await.unwrap();
    }
    engine
        .drop_app_role(&read.role_ref().unwrap())
        .await
        .expect("drop with large objects");
    assert_eq!(role_count(&engine, &read.role_name).await, "0");
    // The large objects stay, with the owner; the grant to the other role stays until it goes.
    let mut conn = dbhost(&engine, f.db()).await;
    assert_eq!(
        psql(
            &mut conn,
            &format!(
                "SELECT count(*) FROM pg_largeobject_metadata \
                 WHERE lomowner = (SELECT oid FROM pg_roles WHERE rolname = '{}')",
                owner_of(&f)
            )
        )
        .await
        .unwrap(),
        "2"
    );
    close(conn).await;
    assert_ne!(mentions(&engine, f.db(), &other.role_name).await, "0");
    engine
        .drop_app_role(&other.role_ref().unwrap())
        .await
        .expect("drop with a large-object grant");
    assert_eq!(role_count(&engine, &other.role_name).await, "0");
}

/// Another database's owner cannot block the drop of an app role (review D-5, 2): a grant and
/// policies of database B that name the role, also in a restore point of B, leave with it; B
/// keeps working and its restore point too. `drop_database` does the same for its app roles.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_database_cannot_block_the_drop() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let b = seeded(&engine).await;
    let doomed_db = seeded(&engine).await;
    let a = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let doomed = app_role(&doomed_db, RoleKind::AppWrite, Uuid::now_v7()).await;
    b.migrate(&format!(
        "GRANT SELECT ON notes TO {a}, {d}; \
         ALTER TABLE notes ENABLE ROW LEVEL SECURITY; \
         CREATE POLICY only_a ON notes FOR SELECT TO {a} USING (true); \
         CREATE POLICY a_and_public ON notes FOR SELECT TO {a}, {d}, public USING (true);",
        a = lens::ident(&a.role_name),
        d = lens::ident(&doomed.role_name),
    ))
    .await
    .expect("B names other databases' app roles");
    let point = engine.create_restore_point(b.db()).await.unwrap();
    assert_ne!(mentions(&engine, b.db(), &a.role_name).await, "0");
    engine
        .drop_app_role(&a.role_ref().unwrap())
        .await
        .expect("drop although B names the role");
    assert_eq!(role_count(&engine, &a.role_name).await, "0");
    let mut conn = dbhost(&engine, b.db()).await;
    assert_eq!(
        psql(
            &mut conn,
            "SELECT string_agg(polname, ',' ORDER BY polname) FROM pg_policy"
        )
        .await
        .unwrap(),
        "a_and_public"
    );
    close(conn).await;
    assert_eq!(
        b.run(
            RoleKind::Owner,
            StatementMode::Read,
            "SELECT count(*) FROM notes",
            vec![]
        )
        .await
        .expect("B works")
        .rows
        .len(),
        1
    );
    // The database goes with its app role, although B (and B's restore point) name it.
    engine.drop_database(doomed_db.db()).await.unwrap();
    assert_eq!(role_count(&engine, &doomed.role_name).await, "0");
    // B's restore point still restores.
    engine
        .restore_in_place(b.db(), &point, &b.key)
        .await
        .expect("restore B");
}

/// Backlog D5-13 (S-88): B's owner names the step 2 roles of A in a grant and a policy, also in a
/// restore point of B. `drop_database` of A still leaves none of its roles.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_database_cannot_keep_the_platform_roles() {
    let Some(engine) = engine().await else { return };
    let a = seeded(&engine).await;
    let b = seeded(&engine).await;
    let state = engine.resolve(a.db()).await.unwrap();
    let names: Vec<String> = state
        .meta
        .roles
        .iter()
        .map(|r| r.role_name.clone())
        .collect();
    assert_eq!(names.len(), 7);
    let list = names
        .iter()
        .map(|n| lens::ident(n))
        .collect::<Vec<_>>()
        .join(", ");
    b.migrate(&format!(
        "GRANT SELECT ON notes TO {list}; \
         ALTER TABLE notes ENABLE ROW LEVEL SECURITY; \
         CREATE POLICY theirs ON notes FOR SELECT TO {list} USING (true);"
    ))
    .await
    .expect("B names A's platform roles");
    engine.create_restore_point(b.db()).await.unwrap();
    engine.drop_database(a.db()).await.expect("drop A");
    for name in &names {
        assert_eq!(role_count(&engine, name).await, "0", "{name}");
    }
}

/// Backlog D5-13 (review-d5-2 N1): a live database that a drain closed is never opened to strip a
/// role out of it. The drop waits, then says "not ready", and the database stays closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_strip_never_opens_a_live_database_that_is_closed() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let b = seeded(&engine).await;
    let a = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    b.migrate(&format!(
        "GRANT SELECT ON notes TO {}",
        lens::ident(&a.role_name)
    ))
    .await
    .expect("B names A's app role");
    let name = b.db().engine_name.clone();
    // Whoever opens and closes it again is seen: the catalog row of B gets a new version.
    let mut admin = engine.admin().await.unwrap();
    let xmin = format!("SELECT xmin::text FROM pg_database WHERE datname = '{name}'");
    ok(
        &mut admin,
        &format!(
            "ALTER DATABASE {} ALLOW_CONNECTIONS false",
            lens::ident(&name)
        ),
    )
    .await;
    let before = psql(&mut admin, &xmin).await.unwrap();
    assert!(matches!(
        engine.drop_app_role(&a.role_ref().unwrap()).await,
        Err(EngineError::NotReady)
    ));
    assert_eq!(
        psql(&mut admin, &xmin).await.unwrap(),
        before,
        "the row of the database changed: somebody opened it"
    );
    ok(
        &mut admin,
        &format!(
            "ALTER DATABASE {} ALLOW_CONNECTIONS true",
            lens::ident(&name)
        ),
    )
    .await;
    engine
        .drop_app_role(&a.role_ref().unwrap())
        .await
        .expect("the retry after the drain");
}

/// The connection limit of a role (empty when it is gone).
async fn conn_limit(engine: &PostgresEngine, name: &str) -> String {
    let mut admin = engine.admin().await.unwrap();
    psql(
        &mut admin,
        &format!("SELECT rolconnlimit FROM pg_roles WHERE rolname = '{name}'"),
    )
    .await
    .unwrap()
}

/// A grant made again between the strip and `DROP ROLE` (Kimi run 15 on D-5, 1): another
/// database's owner names the app role again right before the drop, twice; the drop strips and
/// tries again, and the role goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_made_again_before_drop_role_does_not_block_it() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let b = seeded(&engine).await;
    let a = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let grant = format!("GRANT SELECT ON notes TO {}", lens::ident(&a.role_name));
    b.migrate(&grant).await.expect("B names A's app role");
    *engine.before_role_drop.lock() = Some((b.db().clone(), grant, 2));
    engine
        .drop_app_role(&a.role_ref().unwrap())
        .await
        .expect("the drop strips again after a grant made again");
    assert_eq!(engine.before_role_drop.lock().as_ref().unwrap().2, 0);
    assert_eq!(role_count(&engine, &a.role_name).await, "0");
    assert_eq!(mentions(&engine, b.db(), &a.role_name).await, "0");
}

/// A purge whose app role another database keeps naming (Kimi run 15 on D-5, 1): the first
/// `drop_database` drops the database but not the role; the role is out of the app budget
/// (connection limit 0) and the retry, which finds no database, drops it before it answers
/// `NotFound`, also in an engine of another process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_purge_is_finished_by_its_retry() {
    let Some(engine) = engine().await else { return };
    let doomed_db = seeded(&engine).await;
    let b = seeded(&engine).await;
    let doomed = app_role(&doomed_db, RoleKind::AppWrite, Uuid::now_v7()).await;
    let kept = app_role(&doomed_db, RoleKind::AppRead, Uuid::now_v7()).await;
    assert_ne!(conn_limit(&engine, &doomed.role_name).await, "0");
    let grant = format!(
        "GRANT SELECT ON notes TO {}",
        lens::ident(&doomed.role_name)
    );
    b.migrate(&grant).await.expect("B names the app role");
    let attempts = crate::postgres::app_roles::DROP_ATTEMPTS;
    *engine.before_role_drop.lock() = Some((b.db().clone(), grant, 2 + attempts));
    // The other app role goes first or second; each of its drops also runs the script.
    // An engine of another process that resolved the database before the purge.
    let stale = engine_with(|_| {}).await.expect("a second engine");
    stale.resolve(doomed_db.db()).await.expect("resolve");
    let first = engine.drop_database(doomed_db.db()).await;
    assert!(
        matches!(first, Err(EngineError::Internal(ref m)) if m.contains("2BP01")),
        "{first:?}"
    );
    assert_eq!(role_count(&engine, &doomed.role_name).await, "1");
    assert_eq!(conn_limit(&engine, &doomed.role_name).await, "0");
    *engine.before_role_drop.lock() = None;
    // A resume of another replica that read the role before the purge lets it in again late
    // (Kimi run 15, third round): the retry still takes it.
    let mut admin = engine.admin().await.unwrap();
    ok(
        &mut admin,
        &format!("ALTER ROLE {} LOGIN", lens::ident(&doomed.role_name)),
    )
    .await;
    drop(admin);
    // The retry in another process with the state of before (it finds the database gone at
    // its first read), then in a fresh one and in this one.
    assert!(matches!(
        stale.drop_database(doomed_db.db()).await,
        Err(EngineError::NotFound)
    ));
    assert_eq!(role_count(&engine, &doomed.role_name).await, "0");
    let other = engine_with(|_| {}).await.expect("a third engine");
    assert!(matches!(
        other.drop_database(doomed_db.db()).await,
        Err(EngineError::NotFound)
    ));
    assert_eq!(role_count(&engine, &doomed.role_name).await, "0");
    assert_eq!(role_count(&engine, &kept.role_name).await, "0");
    assert_eq!(mentions(&engine, b.db(), &doomed.role_name).await, "0");
    assert!(matches!(
        engine.drop_database(doomed_db.db()).await,
        Err(EngineError::NotFound)
    ));
}

/// A role made by another server replica while a purge runs never escapes it (Kimi run 15 on
/// D-5, third round): the create holds the database's lifecycle lock, so the purge of another
/// engine waits for it and then drops the new role with the database.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_role_made_during_a_purge_goes_with_it() {
    let Some(creator) = engine().await else {
        return;
    };
    let creator = Arc::new(creator);
    let purger = Arc::new(engine_with(|_| {}).await.expect("a second engine"));
    let f = seeded(&creator).await;
    let before = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    *creator.create_pause.lock() = Some((reached.clone(), go.clone()));
    let db = f.db().clone();
    let create = {
        let (engine, db) = (creator.clone(), db.clone());
        tokio::spawn(async move {
            engine
                .create_app_role(&db, RoleKind::AppWrite, Uuid::now_v7())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the create holds the lock");
    let purge = {
        let (engine, db) = (purger.clone(), db.clone());
        tokio::spawn(async move { engine.drop_database(&db).await })
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!purge.is_finished(), "the purge waits for the create");
    go.notify_one();
    let made = create.await.unwrap().expect("the create");
    purge.await.unwrap().expect("the purge");
    assert_eq!(role_count(&creator, &before.role_name).await, "0");
    assert_eq!(role_count(&creator, &made.role_name).await, "0");
}

/// A drop and a password of another server replica wait for a create of the same database
/// (Kimi run 17 B-1d, third re-check): without the lifecycle lock, a create that read the list
/// before the drop made the role again under the same name after it, with no row in
/// `ruum_meta.roles`, and a password could be set on it; no later drop by binding found it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drop_and_a_password_wait_for_a_create_of_another_replica() {
    let Some(creator) = engine().await else {
        return;
    };
    let creator = Arc::new(creator);
    let other = Arc::new(engine_with(|_| {}).await.expect("a second engine"));
    let f = seeded(&creator).await;
    let binding = Uuid::now_v7();
    let a = app_role(&f, RoleKind::AppRead, binding).await;
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    *creator.create_pause.lock() = Some((reached.clone(), go.clone()));
    let db = f.db().clone();
    let create = {
        let (engine, db) = (creator.clone(), db.clone());
        tokio::spawn(async move {
            engine
                .create_app_role(&db, RoleKind::AppRead, binding)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the create holds the lock");
    let role = a.role_ref().unwrap();
    let password = {
        let (engine, role) = (other.clone(), role.clone());
        tokio::spawn(async move {
            engine
                .app_credentials(&role, Duration::from_secs(60))
                .await
                .map(|c| c.role_name.clone())
        })
    };
    let dropped = {
        let (engine, role) = (other.clone(), role.clone());
        tokio::spawn(async move { engine.drop_app_role(&role).await })
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!password.is_finished(), "the password waits for the create");
    assert!(!dropped.is_finished(), "the drop waits for the create");
    go.notify_one();
    let made = create.await.unwrap().expect("the create");
    assert_eq!(made.role_name, a.role_name, "the create found the role");
    dropped.await.unwrap().expect("the drop");
    // The password came before or after the drop; after it, the role is gone.
    let _ = password.await.unwrap();
    assert_eq!(role_count(&creator, &a.role_name).await, "0");
    assert!(
        creator.app_roles(&db).await.unwrap().is_empty(),
        "no app role is left in the list"
    );
    creator.drop_database(&db).await.unwrap();
}

/// A read of the app roles that fails stops the purge (Kimi run 15 on D-5, second review): no
/// drop with a role left out, unmarked and inside the budget; the next try drops both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_of_the_app_roles_stops_the_purge() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    engine.fail_app_names.store(true, SeqCst);
    let first = engine.drop_database(f.db()).await;
    engine.fail_app_names.store(false, SeqCst);
    assert!(matches!(first, Err(EngineError::Internal(_))), "{first:?}");
    assert_eq!(role_count(&engine, &role.role_name).await, "1");
    assert_ne!(conn_limit(&engine, &role.role_name).await, "0");
    assert_eq!(
        f.run(
            RoleKind::Owner,
            StatementMode::Read,
            "SELECT count(*) FROM notes",
            vec![]
        )
        .await
        .expect("the database stays")
        .rows
        .len(),
        1
    );
    engine.drop_database(f.db()).await.expect("the next try");
    assert_eq!(role_count(&engine, &role.role_name).await, "0");
}

/// The mark of a purge is inert while its database exists (a drop that failed leaves it): the
/// sweep of a retry takes no role of a live database, and the role works again after a restore
/// from the trash.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mark_on_a_live_database_takes_nothing() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let name = f.db().engine_name.clone();
    crate::postgres::app_roles::mark_for_drop(
        &engine,
        &name,
        f.db().tenant_id,
        std::slice::from_ref(&role.role_name),
        &[],
    )
    .await
    .expect("mark");
    engine.suspend_app_access(f.db()).await.unwrap();
    crate::postgres::app_roles::drop_marked(&engine, &name)
        .await
        .expect("the sweep");
    assert_eq!(role_count(&engine, &role.role_name).await, "1");
    assert_ne!(conn_limit(&engine, &role.role_name).await, "0");
    engine.resume_app_access(f.db()).await.unwrap();
    let mut s = login(
        &engine,
        &creds(&engine, &role, Duration::from_secs(300)).await,
        None,
    )
    .await
    .expect("the role works");
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    close(s).await;
}

/// Card DATA-STG: a drop that fails leaves the app roles in their tenant's share and known to the
/// pooler, so after a restore from the trash they work again on staging too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_drop_keeps_the_tenant_of_the_app_roles() {
    let limit = |c: &mut PostgresConfig| c.app_tenant_share = Some(c.app_connection_limit);
    let Some(engine) = engine_with(limit).await else {
        return;
    };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    // Postgres refuses to drop a template database.
    let template = |on: bool| {
        format!(
            "ALTER DATABASE {} IS_TEMPLATE {on}",
            lens::ident(&f.db().engine_name)
        )
    };
    let mut admin = engine.admin().await.unwrap();
    ok(&mut admin, &template(true)).await;
    drop(admin);
    let failed = engine.drop_database(f.db()).await;
    let mut admin = engine.admin().await.unwrap();
    ok(&mut admin, &template(false)).await;
    failed.expect_err("a template database is not dropped");
    engine.resume_app_access(f.db()).await.unwrap();
    // The pooler's own condition (ruum_pooler.login() of the set-up script).
    let setup = include_str!("../../../../../deploy/dev/postgres-data/initdb/10-ruum-data.sh");
    let (_, rest) = setup
        .split_once("AND shobj_description(a.oid, 'pg_authid') ~ ")
        .expect("the condition of ruum_pooler.login()");
    let pattern = rest.lines().next().unwrap();
    let known = format!(
        "SELECT (rolcanlogin AND shobj_description(oid, 'pg_authid') ~ {pattern})::text \
           FROM pg_roles WHERE rolname = '{}'",
        role.role_name
    );
    assert_eq!(psql(&mut admin, &known).await.unwrap(), "true");
    drop(admin);
    // Its connections still count: the share is one role.
    assert!(matches!(
        engine
            .create_app_role(f.db(), RoleKind::AppRead, Uuid::now_v7())
            .await,
        Err(EngineError::PermissionDenied(m)) if m == "app_connection_budget"
    ));
    engine.drop_database(f.db()).await.expect("the next drop");
    assert_eq!(role_count(&engine, &role.role_name).await, "0");
}

/// A database in the trash (review D-5, 3 and 4): every app role is suspended and its
/// sessions end; a role made afterwards is made `NOLOGIN` and gets no password; the restore
/// lets them all in again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_in_the_trash_suspends_its_apps() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let early = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let c = creds(&engine, &early, Duration::from_secs(300)).await;
    let mut s = login(&engine, &c, None).await.unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
    engine.suspend_app_access(f.db()).await.unwrap();
    assert!(ended_within(&mut s, Duration::from_secs(1)).await);
    match login(&engine, &c, None).await {
        Ok(_) => panic!("an app of a database in the trash logged in"),
        Err(e) => assert_eq!(code(&e), "28000", "{e}"),
    }
    let late = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    assert!(late.suspended);
    let mut admin = engine.admin().await.unwrap();
    assert_eq!(
        psql(
            &mut admin,
            &format!(
                "SELECT rolcanlogin::text FROM pg_roles WHERE rolname = '{}'",
                late.role_name
            )
        )
        .await
        .unwrap(),
        "false"
    );
    drop(admin);
    for role in [&early, &late] {
        assert!(matches!(
            engine
                .app_credentials(&role.role_ref().unwrap(), Duration::from_secs(60))
                .await,
            Err(EngineError::PermissionDenied(m)) if m == "app_role_suspended"
        ));
    }
    engine.resume_app_access(f.db()).await.unwrap();
    for role in [&early, &late] {
        let mut s = login(
            &engine,
            &creds(&engine, role, Duration::from_secs(300)).await,
            None,
        )
        .await
        .expect("restored");
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
        close(s).await;
    }
}

/// While `ruum_dbhost` may not set `temp_file_limit`, no password is issued unless the
/// configuration accepts it (review D-5, 6; backlog D5-3).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_need_the_temp_file_limit() {
    let Some(strict) = engine_with(|c| c.app_require_temp_file_limit = true).await else {
        return;
    };
    let f = seeded(&strict).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let may = || async {
        let mut admin = strict.admin().await.unwrap();
        let out = psql(
            &mut admin,
            "SELECT has_parameter_privilege('temp_file_limit', 'SET')::text",
        )
        .await
        .unwrap();
        drop(admin);
        out
    };
    let before = may().await;
    let got = strict
        .app_credentials(&role.role_ref().unwrap(), Duration::from_secs(60))
        .await;
    if may().await != before {
        // Another test granted the right meanwhile.
        return;
    }
    match (before.as_str(), got) {
        ("false", Err(EngineError::PermissionDenied(m))) => {
            assert_eq!(m, "temp_file_limit_not_enforced")
        }
        ("true", Ok(c)) => {
            let mut s = login(&strict, &c, None).await.unwrap();
            assert_eq!(ok(&mut s, "SHOW temp_file_limit").await, "1GB");
            close(s).await;
        }
        (may, other) => panic!("SET on temp_file_limit: {may}; {:?}", other.map(|_| ())),
    }
}

// ------------------------------------------------------- two versions of an app (DB-RENEW)

async fn creds_for(
    engine: &PostgresEngine,
    role: &AppRole,
    holder: Uuid,
    valid_for: Duration,
) -> AppCredentials {
    engine
        .app_credentials_for(
            &role.role_ref().unwrap(),
            holder,
            &crate::NoFence,
            valid_for,
        )
        .await
        .expect("app_credentials_for")
}

/// Whether `creds` still log in; a refusal is a wrong or ended password (28P01), nothing else.
async fn logs_in(engine: &PostgresEngine, creds: &AppCredentials) -> bool {
    match login(engine, creds, None).await {
        Ok(s) => {
            close(s).await;
            true
        }
        Err(e) => {
            assert_eq!(code(&e), "28P01", "{e}");
            false
        }
    }
}

/// How many of the two roles of a binding the cluster has.
async fn cluster_roles(engine: &PostgresEngine, first: &str) -> String {
    let mut admin = engine.admin().await.unwrap();
    psql(
        &mut admin,
        &format!(
            "SELECT count(*) FROM pg_roles WHERE rolname IN ('{first}', '{}')",
            crate::postgres::app_roles::second_name(first)
        ),
    )
    .await
    .unwrap()
}

/// Card DB-RENEW: the password of a new version of an app does not take the one of the version
/// before it. Both read, write and see the tables of a later migration; the same version gets
/// its new password on its own role; a third version takes the place of the oldest password,
/// and the sessions of that oldest version end first (a role may change its own password).
/// A holder whose fence does not hold changes nothing.
/// The binding is still one role for the list, and its end takes both with their sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_versions_of_an_app_keep_a_password_each() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let (v1, v2, v3) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, v1, life).await;
    assert_eq!(
        one.role_name, role.role_name,
        "the first one needs no second role"
    );
    let mut held = login(&engine, &one, None).await.unwrap();
    let two = creds_for(&engine, &role, v2, life).await;
    assert_ne!(two.role_name, one.role_name);
    assert!(logs_in(&engine, &one).await, "the old version was cut off");
    f.migrate("CREATE TABLE later (id int)").await.unwrap();
    let mut s = login(&engine, &two, None).await.unwrap();
    for conn in [&mut held, &mut s] {
        ok(conn, "INSERT INTO notes (body) VALUES ('from an app')").await;
        ok(conn, "INSERT INTO later VALUES (1)").await;
        assert_eq!(refused(conn, "CREATE TABLE mine (id int)").await, "42501");
        assert_eq!(ok(conn, "SHOW search_path").await, "public, extensions");
        assert_eq!(ok(conn, "SHOW temp_file_limit").await, "1GB");
    }
    // One role per binding for the platform.
    let listed = engine.app_roles(f.db()).await.unwrap();
    assert_eq!(listed, std::slice::from_ref(&role));
    // A restart of the new version, also many times: only its own password changes.
    let mut last = two;
    for _ in 0..3 {
        let again = creds_for(&engine, &role, v2, life).await;
        assert_eq!(again.role_name, last.role_name);
        assert!(!logs_in(&engine, &last).await);
        last = again;
    }
    assert!(logs_in(&engine, &one).await && logs_in(&engine, &last).await);
    struct Ended;
    #[async_trait::async_trait]
    impl crate::Fence for Ended {
        async fn holds(&self) -> bool {
            false
        }
    }
    match engine
        .app_credentials_for(&role.role_ref().unwrap(), v3, &Ended, life)
        .await
    {
        Err(EngineError::PermissionDenied(m)) => assert_eq!(m, crate::HOLDER_ENDED),
        other => panic!("a holder that ended got a password: {other:?}"),
    }
    assert!(logs_in(&engine, &one).await && logs_in(&engine, &last).await);
    assert_eq!(ok(&mut held, "SELECT 1").await, "1");
    // The third version: the second one keeps its password. The role of the first one goes to it
    // under a new name.
    let three = creds_for(&engine, &role, v3, life).await;
    assert_eq!(role_count(&engine, &one.role_name).await, "0");
    assert!(login(&engine, &one, None).await.is_err());
    assert!(logs_in(&engine, &last).await && logs_in(&engine, &three).await);
    assert!(
        ended_within(&mut held, Duration::from_secs(1)).await,
        "a session of the first version stayed on the role of the third"
    );
    assert_eq!(
        ok(&mut s, "SELECT 1").await,
        "1",
        "the second keeps its session"
    );
    // In the trash and back.
    engine.suspend_app_access(f.db()).await.unwrap();
    for c in [&last, &three] {
        match login(&engine, c, None).await {
            Ok(_) => panic!("an app of a database in the trash logged in"),
            Err(e) => assert_eq!(code(&e), "28000", "{e}"),
        }
    }
    engine.resume_app_access(f.db()).await.unwrap();
    let mut a = login(&engine, &last, None).await.unwrap();
    let mut b = login(&engine, &three, None).await.unwrap();
    let both = [&last.role_name, &three.role_name];
    for name in both {
        assert_eq!(role_count(&engine, name).await, "1");
    }
    engine
        .drop_app_role(&role.role_ref().unwrap())
        .await
        .unwrap();
    assert!(ended_within(&mut a, Duration::from_secs(1)).await);
    assert!(ended_within(&mut b, Duration::from_secs(1)).await);
    for name in both {
        assert_eq!(role_count(&engine, name).await, "0");
    }
    let mut conn = dbhost(&engine, f.db()).await;
    assert_eq!(
        psql(
            &mut conn,
            "SELECT count(*) FROM ruum_meta.roles WHERE binding IS NOT NULL"
        )
        .await
        .unwrap(),
        "0"
    );
    close(conn).await;
}

/// Card DB-RENEW: once the new version is live, the password of the older one ends soon, its
/// open session goes on until the repair; a start of the old version that comes too late cannot
/// shorten the newer password.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_password_of_an_older_version_ends_soon() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let r = role.role_ref().unwrap();
    let (v1, v2) = (Uuid::now_v7(), Uuid::now_v7());
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, v1, life).await;
    let two = creds_for(&engine, &role, v2, life).await;
    let short = Duration::from_secs(2);
    // The older one, and one without a password, change nothing.
    engine
        .end_older_app_credentials(&r, v1, short)
        .await
        .unwrap();
    engine
        .end_older_app_credentials(&r, Uuid::now_v7(), short)
        .await
        .unwrap();
    tokio::time::sleep(short + Duration::from_millis(300)).await;
    assert!(logs_in(&engine, &one).await && logs_in(&engine, &two).await);
    let mut held = login(&engine, &one, None).await.unwrap();
    let mut new = login(&engine, &two, None).await.unwrap();
    engine
        .end_older_app_credentials(&r, v2, short)
        .await
        .unwrap();
    assert!(logs_in(&engine, &one).await, "it still works for a moment");
    // A longer time does not give it back.
    engine
        .end_older_app_credentials(&r, v2, life)
        .await
        .unwrap();
    tokio::time::sleep(short + Duration::from_millis(300)).await;
    assert!(!logs_in(&engine, &one).await);
    assert!(logs_in(&engine, &two).await);
    assert_eq!(ok(&mut held, "SELECT count(*) FROM notes").await, "2");
    // The repair asks for the role again.
    engine
        .create_app_role(f.db(), RoleKind::AppRead, role.binding)
        .await
        .unwrap();
    assert!(ended_within(&mut held, Duration::from_secs(1)).await);
    assert_eq!(ok(&mut new, "SELECT count(*) FROM notes").await, "2");
    close(new).await;
}

/// Card T-508 (Kimi review): the end of the role of one version ends its login in progress and not
/// the one of the other version, although the second role inherits the rights of the first. It
/// still inherits them afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_of_one_version_leaves_a_login_of_the_other() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let two = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    assert_eq!(one.role_name, role.role_name, "the first role");
    let stays = login_in_progress(&engine, &one, "20").await;
    let ends = login_in_progress(&engine, &two, "20").await;
    let mut admin = engine.admin().await.unwrap();
    ok(&mut admin, &format!("ALTER ROLE {} NOLOGIN", two.role_name)).await;
    drop(admin);
    crate::postgres::app_roles::end_sessions(&engine, std::slice::from_ref(&two.role_name), None)
        .await
        .unwrap();
    if let Ok(mut conn) = ends.await.unwrap() {
        assert!(psql(&mut conn, "SELECT 1").await.is_err());
    }
    let mut conn = stays.await.unwrap().expect("the other version logs in");
    assert_eq!(ok(&mut conn, "SELECT count(*) FROM notes").await, "2");
    close(conn).await;
    let mut admin = engine.admin().await.unwrap();
    assert_eq!(
        ok(
            &mut admin,
            &format!(
                "SELECT inherit_option::text FROM pg_auth_members \
                  WHERE member = '{}'::regrole AND roleid = '{}'::regrole",
                two.role_name, one.role_name
            )
        )
        .await,
        "true"
    );
}

/// Card T-508 (Kimi review): a login that gave its password before the password ended, and that is
/// still in progress when the repair looks, ends too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_in_progress_does_not_outlive_its_ended_password() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let v2 = Uuid::now_v7();
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    creds_for(&engine, &role, v2, life).await;
    let late = login_in_progress(&engine, &one, "20").await;
    let short = Duration::from_secs(1);
    engine
        .end_older_app_credentials(&role.role_ref().unwrap(), v2, short)
        .await
        .unwrap();
    tokio::time::sleep(short + Duration::from_millis(300)).await;
    engine
        .create_app_role(f.db(), RoleKind::AppRead, role.binding)
        .await
        .unwrap();
    if let Ok(mut conn) = late.await.unwrap() {
        assert!(
            psql(&mut conn, "SELECT 1").await.is_err(),
            "a login in progress outlived its password"
        );
    }
}

/// Card DB-RENEW: the second role works where the budget and the tenant's share are full, a
/// restore in place keeps it, and a second role that a crash left half made is no obstacle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_second_role_of_a_binding_needs_no_room_and_survives_a_restore() {
    let Some(engine) = engine_with(|c| c.app_tenant_share = Some(c.app_connection_limit)).await
    else {
        return;
    };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let (v1, v2) = (Uuid::now_v7(), Uuid::now_v7());
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, v1, life).await;
    // A crash after the row and before the role: a repair and a start both go on.
    let half = || async {
        let mut conn = dbhost(&engine, f.db()).await;
        psql(
            &mut conn,
            &format!(
                "INSERT INTO ruum_meta.roles (kind, binding, role_name) VALUES ('app_read', '{}', '{}')",
                role.binding,
                crate::postgres::app_roles::second_name(&role.role_name)
            ),
        )
        .await
        .unwrap();
        close(conn).await;
    };
    half().await;
    engine
        .create_app_role(f.db(), RoleKind::AppRead, role.binding)
        .await
        .unwrap();
    f.migrate("CREATE TABLE later (id int)").await.unwrap();
    half().await;
    let point = engine.create_restore_point(f.db()).await.unwrap();
    let two = creds_for(&engine, &role, v2, life).await;
    assert_eq!(cluster_roles(&engine, &role.role_name).await, "2");
    // The share is still full for another binding, and the pair counts once.
    match engine
        .create_app_role(f.db(), RoleKind::AppRead, Uuid::now_v7())
        .await
    {
        Err(EngineError::PermissionDenied(m)) => assert_eq!(m, "app_connection_budget"),
        other => panic!("a second binding over the share: {other:?}"),
    }
    engine
        .restore_in_place(f.db(), &point, &f.key)
        .await
        .unwrap();
    for c in [&one, &two] {
        let mut s = login(&engine, c, None).await.unwrap();
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "2");
        close(s).await;
    }
    engine.drop_database(f.db()).await.unwrap();
    assert_eq!(cluster_roles(&engine, &role.role_name).await, "0");
}

/// Card DB-RENEW (Kimi review, finding 2): a crash between the second role and its grants. The
/// next start gives it its rights, and so does the repair.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_role_without_its_rights_gets_them() {
    let Some(engine) = engine().await else { return };
    let life = Duration::from_secs(300);
    for repair in [false, true] {
        let f = seeded(&engine).await;
        let role = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
        creds_for(&engine, &role, Uuid::now_v7(), life).await;
        engine.fail_second_grant.store(true, SeqCst);
        let v2 = Uuid::now_v7();
        engine
            .app_credentials_for(&role.role_ref().unwrap(), v2, &crate::NoFence, life)
            .await
            .expect_err("the crash");
        assert_eq!(cluster_roles(&engine, &role.role_name).await, "2");
        let second = crate::postgres::app_roles::second_name(&role.role_name);
        if repair {
            engine
                .create_app_role(f.db(), RoleKind::AppWrite, role.binding)
                .await
                .unwrap();
            assert_ne!(mentions(&engine, f.db(), &second).await, "0");
        } else {
            assert_eq!(mentions(&engine, f.db(), &second).await, "0");
        }
        let two = creds_for(&engine, &role, v2, life).await;
        assert_eq!(two.role_name, second);
        let mut s = login(&engine, &two, None).await.unwrap();
        ok(&mut s, "INSERT INTO notes (body) VALUES ('two')").await;
        close(s).await;
    }
}

/// Card DB-RENEW (Kimi review 2, finding 2): while a role goes from an old version to a new one,
/// the old one cannot stay: its password logs in no more, a password that its open session sets
/// does not either, and the session ends. A crash in the middle is no obstacle for the next
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_changes_hands_without_the_old_holder() {
    let Some(engine) = engine().await else { return };
    let engine = Arc::new(engine);
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let two = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let v3 = Uuid::now_v7();
    for crash in [true, false] {
        let mut held = if crash {
            Some(login(&engine, &one, None).await.unwrap())
        } else {
            None
        };
        let reached = Arc::new(tokio::sync::Notify::new());
        let go = Arc::new(tokio::sync::Notify::new());
        *engine.empty_pause.lock() = Some((reached.clone(), go.clone()));
        let start = {
            let (engine, role) = (engine.clone(), role.clone());
            tokio::spawn(async move { creds_for(&engine, &role, v3, life).await })
        };
        tokio::time::timeout(Duration::from_secs(30), reached.notified())
            .await
            .expect("the role is emptied");
        let own = "a-password-of-the-old-version";
        if let Some(held) = &mut held {
            ok(held, &format!("ALTER ROLE CURRENT_USER PASSWORD '{own}'")).await;
        }
        let now = first_name(&engine, f.db()).await;
        for name in [&one.role_name, &now] {
            for password in [one.expose_password(), own] {
                match login_as(&engine, name, password, &one.database).await {
                    Ok(_) => panic!("the old version logged in to a role that changes hands"),
                    Err(e) => assert!(["28000", "28P01"].contains(&code(&e).as_str()), "{e}"),
                }
            }
        }
        if crash {
            start.abort();
            let _ = start.await;
            continue;
        }
        go.notify_one();
        let three = start.await.unwrap();
        assert_eq!(three.role_name, now);
        assert!(logs_in(&engine, &three).await && logs_in(&engine, &two).await);
        for name in [&one.role_name, &three.role_name] {
            for password in [one.expose_password(), own] {
                match login_as(&engine, name, password, &one.database).await {
                    Ok(_) => panic!("the old version came back"),
                    Err(e) => assert_eq!(code(&e), "28P01", "{e}"),
                }
            }
        }
        assert_eq!(live_sessions_of(&engine, &three.role_name).await, "0");
    }
}

/// The name that the first app role of a database has now.
async fn first_name(engine: &PostgresEngine, db: &DatabaseRef) -> String {
    let mut conn = dbhost(engine, db).await;
    let rows = crate::postgres::app_roles::read_rows(&mut conn)
        .await
        .unwrap();
    close(conn).await;
    let first = rows.into_iter().find(|r| !r.second);
    first.expect("a first role").role_name
}

/// The open sessions of a role.
async fn live_sessions_of(engine: &PostgresEngine, role: &str) -> String {
    let mut admin = engine.admin().await.unwrap();
    psql(
        &mut admin,
        &format!("SELECT count(*) FROM pg_stat_activity WHERE usename = '{role}'"),
    )
    .await
    .unwrap()
}

/// Card DB-RENEW (Kimi's fresh review, finding 3): what the owner of the database gave to the
/// role of the binding by hand (a right, a row policy) holds for both versions of the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_versions_have_the_rights_that_the_owner_added() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let other = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let life = Duration::from_secs(300);
    let name = lens::ident(&role.role_name);
    f.migrate(&format!(
        "GRANT UPDATE (body) ON notes TO {name}; \
         ALTER TABLE notes ENABLE ROW LEVEL SECURITY; \
         CREATE POLICY one ON notes TO {name} USING (body = 'first')"
    ))
    .await
    .unwrap();
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let two = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    assert_ne!(one.role_name, two.role_name);
    for c in [&one, &two] {
        let mut s = login(&engine, c, None).await.unwrap();
        assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "1");
        ok(&mut s, "UPDATE notes SET body = body").await;
        // It is no way into the other role.
        assert_eq!(
            refused(
                &mut s,
                &format!("SET ROLE {}", lens::ident(&other.role_name))
            )
            .await,
            "42501"
        );
        close(s).await;
    }
    let mut s = login(&engine, &two, None).await.unwrap();
    assert_eq!(refused(&mut s, &format!("SET ROLE {name}")).await, "42501");
    assert_eq!(
        refused(&mut s, &format!("ALTER ROLE {name} PASSWORD 'x'")).await,
        "42501"
    );
    close(s).await;
    // Another binding has none of it.
    let c = creds_for(&engine, &other, Uuid::now_v7(), life).await;
    let mut s = login(&engine, &c, None).await.unwrap();
    assert_eq!(ok(&mut s, "SELECT count(*) FROM notes").await, "0");
    assert_eq!(
        refused(&mut s, "UPDATE notes SET body = body").await,
        "42501"
    );
    close(s).await;
    engine
        .drop_app_role(&role.role_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(cluster_roles(&engine, &role.role_name).await, "0");
}

/// Card DB-RENEW (Kimi's fresh review, finding 2): the order of the passwords does not follow a
/// clock that goes back. The password of version 2 was issued by a clock an hour ahead; version 4
/// still takes the place of version 2, not the one of version 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_that_goes_back_does_not_change_the_order_of_versions() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let life = Duration::from_secs(300);
    let one = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let two = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let mut admin = engine.admin().await.unwrap();
    let comment = psql(
        &mut admin,
        &format!(
            "SELECT shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = '{}'",
            two.role_name
        ),
    )
    .await
    .unwrap();
    let (base, issued) = comment.rsplit_once(' ').unwrap();
    let ahead = issued.parse::<i64>().unwrap() + 3_600_000_000;
    psql(
        &mut admin,
        &format!(
            "COMMENT ON ROLE {} IS {}",
            lens::ident(&two.role_name),
            lens::literal(&format!("{base} {ahead}"))
        ),
    )
    .await
    .unwrap();
    drop(admin);
    let v3 = Uuid::now_v7();
    let three = creds_for(&engine, &role, v3, life).await;
    assert!(logs_in(&engine, &two).await, "version 2 was cut off");
    assert!(login(&engine, &one, None).await.is_err());
    // The live version 3 ends the older password, whatever the clock said.
    engine
        .end_older_app_credentials(&role.role_ref().unwrap(), v3, Duration::from_secs(60))
        .await
        .unwrap();
    let mut s = login(&engine, &two, None).await.unwrap();
    let short = "SELECT rolvaliduntil < now() + interval '2 minutes' FROM pg_roles WHERE rolname = current_user";
    assert_eq!(ok(&mut s, short).await, "t");
    close(s).await;
    creds_for(&engine, &role, Uuid::now_v7(), life).await;
    assert!(login(&engine, &two, None).await.is_err());
    assert!(logs_in(&engine, &three).await, "version 3 was cut off");
}

/// Card DB-RENEW (Kimi's independent review, finding 1): a drop of the database that failed
/// leaves its mark on both roles. The holders and their order stay behind it: the next release
/// takes the role of the oldest version, not of the one before it, and the older password ends
/// soon. The mark still finds both roles once the database is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_drop_keeps_who_holds_the_passwords() {
    use crate::postgres::app_roles::{drop_marked, mark_for_drop};
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let life = Duration::from_secs(300);
    creds_for(&engine, &role, Uuid::now_v7(), life).await;
    let two = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    // The newer password is on the first role, the older one on the second.
    let three = creds_for(&engine, &role, Uuid::now_v7(), life).await;
    assert_eq!(first_name(&engine, f.db()).await, three.role_name);
    let name = f.db().engine_name.clone();
    let both = [three.role_name.clone(), two.role_name.clone()];
    // Twice: a retry that fails too.
    for _ in 0..2 {
        mark_for_drop(&engine, &name, f.db().tenant_id, &both, &[])
            .await
            .expect("mark");
    }
    engine.suspend_app_access(f.db()).await.unwrap();
    engine.resume_app_access(f.db()).await.unwrap();
    let mut held = login(&engine, &three, None).await.unwrap();
    let v4 = Uuid::now_v7();
    let four = creds_for(&engine, &role, v4, life).await;
    assert_eq!(role_count(&engine, &two.role_name).await, "0");
    assert!(
        logs_in(&engine, &three).await,
        "the version before was cut off"
    );
    assert_eq!(ok(&mut held, "SELECT 1").await, "1");
    engine
        .end_older_app_credentials(&role.role_ref().unwrap(), v4, Duration::from_secs(60))
        .await
        .unwrap();
    let short = "SELECT rolvaliduntil < now() + interval '2 minutes' FROM pg_roles WHERE rolname = current_user";
    assert_eq!(ok(&mut held, short).await, "t");
    close(held).await;
    // The marks are still there, and do nothing while the database lives.
    let mut admin = engine.admin().await.unwrap();
    let marks = format!(
        "SELECT count(*) FROM pg_roles WHERE rolname IN ('{}', '{}')
            AND shobj_description(oid, 'pg_authid') LIKE 'ruum: app of % for %, dropped with {name}'",
        three.role_name, four.role_name
    );
    assert_eq!(psql(&mut admin, &marks).await.unwrap(), "2");
    drop(admin);
    drop_marked(&engine, &name).await.expect("the sweep");
    for name in [&three.role_name, &four.role_name] {
        assert_eq!(role_count(&engine, name).await, "1");
    }
    engine.drop_database(f.db()).await.expect("the next try");
    for name in [&three.role_name, &four.role_name] {
        assert_eq!(role_count(&engine, name).await, "0");
    }
}

/// Backlog D2-7: the end of a migration takes the rights of `PUBLIC` on the relations of the
/// schema and on the routines that run as the owner, and says so. An app that calls such a
/// routine goes on working after the next migration, and so does an app that comes later; a
/// routine that its author kept from `PUBLIC` stays closed to the apps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migration_closes_the_schema_to_public_and_the_app_goes_on() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let reader = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let hour = Duration::from_secs(3600);
    // The state that an earlier release left: nobody took the rights of PUBLIC away.
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    ok(
        &mut owner,
        "CREATE FUNCTION add_note(b text) RETURNS bigint LANGUAGE sql SECURITY DEFINER
           SET search_path = public AS
           $$ INSERT INTO notes (body) VALUES (b); SELECT count(*) FROM notes $$;
         CREATE FUNCTION wipe() RETURNS void LANGUAGE sql SECURITY DEFINER
           SET search_path = public AS $$ DELETE FROM notes $$;
         REVOKE EXECUTE ON FUNCTION wipe() FROM PUBLIC;
         CREATE FUNCTION plain() RETURNS int LANGUAGE sql AS $$ SELECT 7 $$;
         CREATE PROCEDURE \"odd Name\"() LANGUAGE sql SECURITY DEFINER AS $$ SELECT 1 $$;
         GRANT INSERT ON notes TO PUBLIC;
         GRANT UPDATE (body) ON note_bodies TO PUBLIC;
         GRANT UPDATE ON SEQUENCE notes_id_seq TO PUBLIC;",
    )
    .await;
    let mut app = login(&engine, &creds(&engine, &reader, hour).await, None)
        .await
        .expect("the app logs in");
    assert_eq!(ok(&mut app, "SELECT add_note('before')").await, "3");
    let mut reads = session(&engine, f.db(), RoleKind::SecretRead).await;
    assert_eq!(ok(&mut reads, "SELECT plain()").await, "7");
    ok(&mut reads, "SELECT add_note('x') WHERE false").await;
    ok(&mut app, "INSERT INTO notes (body) VALUES ('as PUBLIC')").await;

    // A dry run changes nothing and names nothing.
    let dry = f
        .migrate_with(
            "ALTER TABLE notes ADD COLUMN n int",
            true,
            &conformance::RecordingSync::new(),
        )
        .await
        .expect("dry run");
    assert!(dry.closed_to_public.is_empty());
    ok(&mut app, "INSERT INTO notes (body) VALUES ('as PUBLIC')").await;

    let out = f
        .migrate("ALTER TABLE notes ADD COLUMN n int")
        .await
        .expect("the next migration");
    assert_eq!(
        out.closed_to_public,
        [
            "routine public.\"odd Name\"()",
            "routine public.add_note(text)",
            "sequence public.notes_id_seq",
            "table public.notes",
            "view public.note_bodies",
        ]
    );
    let left = "SELECT count(*) FROM (
           SELECT 1 FROM pg_class c, aclexplode(c.relacl) a
            WHERE c.relnamespace = 'public'::regnamespace AND a.grantee = 0
           UNION ALL SELECT 1 FROM pg_attribute t, aclexplode(t.attacl) a
            WHERE t.attrelid = 'note_bodies'::regclass AND a.grantee = 0
           UNION ALL SELECT 1 FROM pg_proc p,
                aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
            WHERE p.pronamespace = 'public'::regnamespace AND p.prosecdef AND a.grantee = 0) x";
    assert_eq!(ok(&mut owner, left).await, "0");

    // The app still calls its routine, in the session it had; the right to write was PUBLIC's.
    assert_eq!(ok(&mut app, "SELECT add_note('after')").await, "6");
    assert_eq!(ok(&mut app, "SELECT plain()").await, "7");
    assert_eq!(
        refused(&mut app, "INSERT INTO notes (body) VALUES ('x')").await,
        "42501"
    );
    assert_eq!(refused(&mut app, "SELECT wipe()").await, "42501");
    // A person with `manage` reads on through a view that calls it, and a write goes on that runs it
    // in a check. A kind that only reads through a lens has no way to it, and no right
    // (below).
    ok(&mut reads, "SELECT add_note('x') WHERE false").await;
    assert_eq!(refused(&mut reads, "SELECT wipe()").await, "42501");
    close(reads).await;

    // A migration that takes the right from a kind by name: a write and a read by a person with
    // `manage` would stop, so the kind has it again at the end.
    let roles = engine.resolve(f.db()).await.unwrap().meta.clone();
    let write = roles.role(RoleKind::Write);
    let out = f
        .migrate(&format!(
            "REVOKE EXECUTE ON FUNCTION add_note(text) FROM {write}"
        ))
        .await
        .expect("a migration that takes a right");
    assert!(out.closed_to_public.is_empty());
    assert_eq!(
        ok(
            &mut owner,
            &format!("SELECT has_function_privilege('{write}', 'add_note(text)', 'execute')")
        )
        .await,
        "t"
    );

    // An app that comes later, also without a migration in between.
    let later = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let mut late = login(&engine, &creds(&engine, &later, hour).await, None)
        .await
        .expect("the later app logs in");
    assert_eq!(ok(&mut late, "SELECT add_note('late')").await, "7");
    assert_eq!(refused(&mut late, "SELECT wipe()").await, "42501");

    // The next migration has nothing to say; a routine that it makes is closed and works.
    let out = f
        .migrate(
            "CREATE FUNCTION count_notes() RETURNS bigint LANGUAGE sql SECURITY DEFINER
               SET search_path = public AS $$ SELECT count(*) FROM notes $$;",
        )
        .await
        .expect("a third migration");
    assert_eq!(out.closed_to_public, ["routine public.count_notes()"]);
    for conn in [&mut app, &mut late] {
        assert_eq!(ok(conn, "SELECT count_notes() >= 7").await, "t");
        assert_eq!(ok(conn, "SELECT add_note('x') > 0").await, "t");
    }
    close(app).await;
    close(late).await;
    close(owner).await;
    // The rights follow the kinds into a copy (which ends the sessions of the source).
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Full,
            &key,
        )
        .await
        .expect("a full copy");
    for (what, db) in [("source", f.db()), ("copy", &copy.database)] {
        let roles = engine.resolve(db).await.unwrap().meta.roles.clone();
        let mut conn = session(&engine, db, RoleKind::Owner).await;
        for role in roles.iter().filter(|r| r.binding.is_none()) {
            let may = ok(
                &mut conn,
                &format!(
                    "SELECT has_function_privilege('{r}', 'add_note(text)', 'execute')
                         || ' ' || has_function_privilege('{r}', 'wipe()', 'execute')",
                    r = role.role_name
                ),
            )
            .await;
            let want = match role.kind {
                RoleKind::Owner => "true true",
                RoleKind::SecretRead | RoleKind::Write | RoleKind::MaskedWrite => "true false",
                _ => "false false",
            };
            assert_eq!(may, want, "{what}: {:?}", role.kind);
        }
        close(conn).await;
    }
    // An app that is bound to the copy gets the right too: the mark went with the owner.
    let role = engine
        .create_app_role(&copy.database, RoleKind::AppWrite, Uuid::now_v7())
        .await
        .expect("an app role of the copy");
    let mut app = login(&engine, &creds(&engine, &role, hour).await, None)
        .await
        .expect("the app of the copy logs in");
    assert_eq!(ok(&mut app, "SELECT add_note('copy') > 0").await, "t");
    assert_eq!(refused(&mut app, "SELECT wipe()").await, "42501");
    close(app).await;
    // The rights by name do not keep a role from its end.
    engine
        .drop_app_role(&reader.role_ref().unwrap())
        .await
        .expect("the app role goes");
}

/// A deferred trigger runs when a migration ends: a right that it gives `PUBLIC` goes too, before
/// the migration commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_of_a_deferred_trigger_does_not_outlive_the_migration() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    // Without the look after the commit, which would take it too. Its failure fails nothing.
    engine.fail_close_again.store(true, SeqCst);
    let out = f
        .migrate(
            "CREATE TABLE t (id int);
             CREATE FUNCTION open_it() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN EXECUTE 'gr' || 'ant select on public.t to public'; RETURN NULL; END $$;
             CREATE CONSTRAINT TRIGGER late AFTER INSERT ON t DEFERRABLE INITIALLY DEFERRED
               FOR EACH ROW EXECUTE FUNCTION open_it();
             INSERT INTO t VALUES (1);",
        )
        .await
        .expect("migration");
    assert_eq!(out.closed_to_public, ["table public.t"]);
}

/// A migration whose deferred trigger puts off another one, which grants on `t` to `PUBLIC`.
const PUT_OFF: &str = "CREATE TABLE t (id int); CREATE TABLE u (id int);
             CREATE FUNCTION put_off() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN EXECUTE 'set constraints all deferred'; INSERT INTO public.u VALUES (1);
                  RETURN NULL; END $$;
             CREATE FUNCTION open_it() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN EXECUTE 'gr' || 'ant select on public.t to public'; RETURN NULL; END $$;
             CREATE CONSTRAINT TRIGGER first AFTER INSERT ON t DEFERRABLE INITIALLY DEFERRED
               FOR EACH ROW EXECUTE FUNCTION put_off();
             CREATE CONSTRAINT TRIGGER second AFTER INSERT ON u DEFERRABLE INITIALLY DEFERRED
               FOR EACH ROW EXECUTE FUNCTION open_it();
             INSERT INTO t VALUES (1);
             DO $$ BEGIN PERFORM set_config('default_transaction_read_only', 'on', false); END $$;";

async fn public_reads_t(engine: &PostgresEngine, f: &Fixture<'_>) -> bool {
    let mut owner = session(engine, f.db(), RoleKind::Owner).await;
    let count = ok(
        &mut owner,
        "SELECT count(*) FROM pg_class c, aclexplode(c.relacl) a
          WHERE c.oid = 'public.t'::regclass AND a.grantee = 0",
    )
    .await;
    close(owner).await;
    count != "0"
}

/// A deferred trigger can put off the triggers of its own changes: they run at `COMMIT`, after the
/// rights were taken away, and grant again. The engine looks once more after the commit, in a session
/// without the settings that the migration left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_of_a_trigger_that_was_put_off_does_not_outlive_the_migration() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let out = f.migrate(PUT_OFF).await.expect("migration");
    assert_eq!(out.closed_to_public, ["table public.t"]);
    assert!(!public_reads_t(&engine, &f).await);
    // The session ends after the commit and before its answer: nobody knows, and it is closed too.
    let f = Fixture::new(&engine).await;
    engine.lose_commit_answer.store(true, SeqCst);
    f.migrate(PUT_OFF).await.expect_err("no answer");
    engine.lose_commit_answer.store(false, SeqCst);
    assert!(!public_reads_t(&engine, &f).await);
}

/// A migration whose `COMMIT` is refused did nothing, so it takes no right of `PUBLIC` either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migration_that_is_refused_at_the_commit_takes_nothing() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE t (id int)").await.unwrap();
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    ok(&mut owner, "GRANT SELECT ON t TO PUBLIC").await;
    close(owner).await;
    f.migrate(
        "CREATE TABLE u (id int); CREATE TABLE w (id int);
         CREATE FUNCTION put_off() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN EXECUTE 'set constraints all deferred'; INSERT INTO public.w VALUES (1);
              RETURN NULL; END $$;
         CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN RAISE EXCEPTION 'no'; END $$;
         CREATE CONSTRAINT TRIGGER first AFTER INSERT ON u DEFERRABLE INITIALLY DEFERRED
           FOR EACH ROW EXECUTE FUNCTION put_off();
         CREATE CONSTRAINT TRIGGER second AFTER INSERT ON w DEFERRABLE INITIALLY DEFERRED
           FOR EACH ROW EXECUTE FUNCTION refuse();
         INSERT INTO u VALUES (1);",
    )
    .await
    .expect_err("the commit is refused");
    assert!(public_reads_t(&engine, &f).await);
}

/// A role with a grant option can pass its right on to `PUBLIC`. A `REVOKE` by the owner takes only
/// what the owner gave, so the grant option goes too. The role keeps its right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migration_takes_what_another_role_gave_to_public() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let app = app_role(&f, RoleKind::AppWrite, Uuid::now_v7()).await;
    let credentials = creds(&engine, &app, Duration::from_secs(300)).await;
    let write = credentials.role_name.clone();
    f.migrate(
        "CREATE TABLE t (id int, v text);
         CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS $$ SELECT 1 $$;",
    )
    .await
    .expect("migration");
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    ok(
        &mut owner,
        &format!(
            "GRANT SELECT ON t TO {write} WITH GRANT OPTION;
             GRANT UPDATE (v) ON t TO {write} WITH GRANT OPTION;
             GRANT EXECUTE ON FUNCTION f() TO {write} WITH GRANT OPTION"
        ),
    )
    .await;
    let mut writer = login(&engine, &credentials, None).await.expect("login");
    ok(
        &mut writer,
        "GRANT SELECT ON public.t TO PUBLIC; GRANT UPDATE (v) ON public.t TO PUBLIC;
         GRANT EXECUTE ON FUNCTION public.f() TO PUBLIC",
    )
    .await;
    close(writer).await;
    let left = "SELECT (SELECT count(*) FROM pg_class c, aclexplode(c.relacl) a
                         WHERE c.oid = 'public.t'::regclass AND a.grantee = 0)
                     + (SELECT count(*) FROM pg_attribute t, aclexplode(t.attacl) a
                         WHERE t.attrelid = 'public.t'::regclass AND a.grantee = 0)
                     + (SELECT count(*) FROM pg_proc p, aclexplode(p.proacl) a
                         WHERE p.oid = 'public.f()'::regprocedure AND a.grantee = 0)";
    assert_eq!(ok(&mut owner, left).await, "3");
    let out = f.migrate("SELECT 1").await.expect("the next migration");
    assert_eq!(
        out.closed_to_public,
        ["routine public.f()", "table public.t"]
    );
    assert_eq!(ok(&mut owner, left).await, "0");
    assert_eq!(
        ok(
            &mut owner,
            &format!(
                "SELECT has_table_privilege('{write}', 'public.t', 'select')
                    AND has_function_privilege('{write}', 'public.f()', 'execute')"
            )
        )
        .await,
        "t"
    );
    close(owner).await;
}

/// a suspended app role never gets a second login when a new holder asks
/// for credentials while the first role's password has not expired yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspended_app_role_refuses_new_holder_without_second_login() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let binding = Uuid::now_v7();
    let role = app_role(&f, RoleKind::AppRead, binding).await;
    let role_ref = role.role_ref().unwrap();
    let holder_1 = Uuid::now_v7();
    let holder_2 = Uuid::now_v7();

    let first = creds_for(&engine, &role, holder_1, Duration::from_secs(3600)).await;
    assert!(logs_in(&engine, &first).await);

    engine
        .suspend_app_role(&role_ref)
        .await
        .expect("suspend_app_role");
    assert!(login(&engine, &first, None).await.is_err());

    match engine
        .app_credentials_for(
            &role_ref,
            holder_2,
            &crate::NoFence,
            Duration::from_secs(3600),
        )
        .await
    {
        Err(EngineError::PermissionDenied(m)) => assert_eq!(m, "app_role_suspended"),
        other => panic!("suspended app role gave credentials to a new holder: {other:?}"),
    }

    // No second role row was created for the suspended binding.
    let mut host = dbhost(&engine, f.db()).await;
    let count = ok(
        &mut host,
        &format!("SELECT count(*) FROM ruum_meta.roles WHERE binding = '{binding}'"),
    )
    .await;
    close(host).await;
    assert_eq!(count, "1");

    // Resuming restores credential issuance.
    engine
        .resume_app_role(&role_ref)
        .await
        .expect("resume_app_role");
    let second = creds_for(&engine, &role, holder_2, Duration::from_secs(3600)).await;
    assert!(logs_in(&engine, &second).await);
}

/// `suspend_app_role` and credential give-out take the same database
/// lifecycle lock, so they serialize across servers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_app_role_waits_for_lifecycle_lock() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let binding = Uuid::now_v7();
    let role = app_role(&f, RoleKind::AppRead, binding).await;
    let role_ref = role.role_ref().unwrap();
    let first = creds_for(&engine, &role, Uuid::now_v7(), Duration::from_secs(3600)).await;

    let lock = crate::postgres::app_roles::lifecycle_lock(&engine, &f.db().engine_name)
        .await
        .expect("lifecycle lock");
    let Some(other) = super::engine().await else {
        crate::postgres::app_roles::unlock(lock).await;
        return;
    };
    // Warm, so without the lock the suspension would end long before the wait below.
    other.app_roles(f.db()).await.expect("app roles");
    let mut suspend = tokio::spawn(async move { other.suspend_app_role(&role_ref).await });
    assert!(
        tokio::time::timeout(Duration::from_secs(3), &mut suspend)
            .await
            .is_err(),
        "suspend_app_role must wait for the lifecycle lock"
    );
    assert!(logs_in(&engine, &first).await, "nothing changed yet");
    crate::postgres::app_roles::unlock(lock).await;
    suspend
        .await
        .expect("task")
        .expect("suspend finishes once lifecycle lock is released");
}

/// A role that a crash left between two holders is suspended with its binding too (card DBSAFE).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_between_two_holders_is_suspended_too() {
    let Some(engine) = engine().await else { return };
    let f = seeded(&engine).await;
    let role = app_role(&f, RoleKind::AppRead, Uuid::now_v7()).await;
    let role_ref = role.role_ref().unwrap();
    let long = Duration::from_secs(3600);
    let first = creds_for(&engine, &role, Uuid::now_v7(), long).await;
    // As `empty_role` leaves it when the server dies before the next password.
    let mut admin = engine.admin().await.unwrap();
    let comment = ok(
        &mut admin,
        &format!(
            "select shobj_description(oid, 'pg_authid') from pg_roles where rolname = '{}'",
            first.role_name
        ),
    )
    .await;
    let base = comment.split(" for ").next().unwrap().to_string();
    psql(
        &mut admin,
        &format!(
            "alter role {r} nologin password null valid until '-infinity'; \
             comment on role {r} is '{base} for - 0'",
            r = first.role_name
        ),
    )
    .await
    .unwrap();
    drop(admin);

    engine.suspend_app_role(&role_ref).await.unwrap();
    match engine
        .app_credentials_for(&role_ref, Uuid::now_v7(), &crate::NoFence, long)
        .await
    {
        Err(EngineError::PermissionDenied(m)) => assert_eq!(m, "app_role_suspended"),
        other => panic!("a suspended role gave a password: {other:?}"),
    }
    engine.resume_app_role(&role_ref).await.unwrap();
    let next = creds_for(&engine, &role, Uuid::now_v7(), long).await;
    assert!(logs_in(&engine, &next).await);
}
