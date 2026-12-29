//! The limits of one statement (card SQL-SAFE, deep review 1): the length of a server message
//! (SQL-2), the temporary files of the platform roles (SQL-6), JSON that the platform cannot read
//! (SQL-9), and the classes of children and partitions in the lens (SQL-3).

use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn request(sql: &str, mode: StatementMode, max_bytes: Option<u64>) -> StatementRequest {
    StatementRequest {
        sql: sql.to_string(),
        params: vec![],
        mode,
        timeout: Duration::from_secs(20),
        max_rows: 1000,
        max_bytes,
    }
}

/// A server that speaks just enough of the protocol: it accepts the session, reads one query and
/// answers with the header of a 900 MB message of the type `format` and 1 kB of its body, then
/// waits. A driver without a limit asks for the rest and never ends.
async fn half_a_large_message(format: u8) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // The startup message: its length (with these four bytes), then the parameters.
        let len = socket.read_u32().await.unwrap() as usize;
        let mut startup = vec![0; len - 4];
        socket.read_exact(&mut startup).await.unwrap();
        // AuthenticationOk, then ReadyForQuery (idle).
        socket
            .write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
            .await
            .unwrap();
        let mut query = [0; 5];
        socket.read_exact(&mut query).await.unwrap();
        let mut answer = vec![format];
        answer.extend(900_000_000u32.to_be_bytes());
        answer.extend([0; 1000]);
        socket.write_all(&answer).await.unwrap();
        // Keep the socket open until the client goes.
        let mut rest = Vec::new();
        let _ = socket.read_to_end(&mut rest).await;
    });
    port
}

/// SQL-2: the driver refuses a message over the limit by its header; it does not wait for the
/// body, and the connection stays unusable. Needs no data cluster.
#[tokio::test]
async fn a_large_message_is_refused_by_its_header() {
    for (format, row) in [(b'D', true), (b'E', false)] {
        let port = half_a_large_message(format).await;
        let options = PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(port)
            .username("nobody")
            .database("nothing")
            .ssl_mode(sqlx::postgres::PgSslMode::Disable);
        let mut conn = PgConnection::connect_with(&options).await.unwrap();
        conn.set_max_message_len(Some(session::message_limit(Some(256 * 1024))));
        for _ in 0..2 {
            let err = tokio::time::timeout(
                Duration::from_secs(10),
                sqlx::raw_sql("select 1").execute(&mut conn),
            )
            .await
            .expect("the driver waits for the body of a message over the limit")
            .unwrap_err();
            assert_eq!(errors::is_large_row(&err), row, "{err:?}");
            assert!(
                matches!(errors::untrusted(err), EngineError::Sql { code, .. } if code == "54000")
            );
        }
        drop(conn);
    }
}

/// SQL-2 on the data cluster: a read whose row is over the limit ends as `truncated` and gives up
/// its connection; a write and an error text over the limit fail, and the write changes nothing.
/// 4 MB: enough for the limit, harmless for the cluster.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_large_cell_never_reaches_the_platform() {
    const LARGE: &str = "repeat(repeat('x', 1000), 4000)";
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let state = engine.resolve(f.db()).await.unwrap();
    let cap = Some(256 * 1024);
    for kind in [RoleKind::MaskedRead, RoleKind::Read, RoleKind::Owner] {
        let role = f.role(kind);
        let pool = engine.pool(&state, kind);
        pool.close_all().await;
        let sql = format!("select 1 as n, 'small' as v union all select 2, {LARGE}");
        let out = engine
            .execute(&role, &f.key, &request(&sql, StatementMode::Read, cap))
            .await
            .unwrap();
        assert!(out.truncated, "{}", kind.as_str());
        assert_eq!(
            out.rows,
            [vec![Value::Int(1), Value::Text("small".into())]],
            "{}",
            kind.as_str()
        );
        assert_eq!(
            pool.idle_count(),
            0,
            "the rest of the row was read: the connection went back to the pool"
        );
        // The engine's text of a failed cast holds the whole value.
        let err = engine
            .execute(
                &role,
                &f.key,
                &request(
                    &format!("select ({LARGE})::integer"),
                    StatementMode::Read,
                    cap,
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::Sql { code, .. } if code == "54000"),
            "{}: {err:?}",
            kind.as_str()
        );
        // The next request gets a new connection.
        let out = engine
            .execute(
                &role,
                &f.key,
                &request("select 1", StatementMode::Read, cap),
            )
            .await
            .unwrap();
        assert_eq!(out.rows, [vec![Value::Int(1)]]);
    }
    let err = engine
        .execute(
            &f.role(RoleKind::Owner),
            &f.key,
            &request(
                &format!("update users set email = 'x' returning {LARGE}"),
                StatementMode::Write,
                cap,
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Sql { code, .. } if code == "54000"),
        "{err:?}"
    );
    let left = f
        .run(
            RoleKind::Owner,
            StatementMode::Read,
            "select count(*) from users where email = 'x'",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(left.rows, [vec![Value::Int(0)]], "the write rolled back");
    // A deferred trigger raises its error at `COMMIT`.
    f.migrate(&format!(
        "create table late (id integer); \
         create function late_error() returns trigger language plpgsql as \
         $$ begin raise exception '%', {LARGE}; end $$; \
         create constraint trigger late_error after insert on late \
         deferrable initially deferred for each row execute function late_error()"
    ))
    .await
    .unwrap();
    let err = engine
        .execute(
            &f.role(RoleKind::Owner),
            &f.key,
            &request("insert into late values (1)", StatementMode::Write, cap),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Sql { code, .. } if code == "54000"),
        "{err:?}"
    );
}

/// Kimi review of SQL-SAFE, second review, 1: rows that are small on the wire and large in memory
/// (arrays of `NULL`s, very long numbers) end the result as `truncated`; an ordinary array does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_that_grow_in_memory_end_the_result() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let role = f.role(RoleKind::MaskedRead);
    let cap = Some(256 * 1024);
    let run = async |sql: &str| {
        engine
            .execute(&role, &f.key, &request(sql, StatementMode::Read, cap))
            .await
            .unwrap()
    };
    for (sql, most) in [
        // 800 kB on the wire and about 13 MB in memory for each row.
        (
            "select array_fill(null::text, array[200000]) from generate_series(1, 100)",
            0,
        ),
        // 80 kB on the wire for each row, 1.3 MB in memory.
        (
            "select array_fill(null::text, array[20000]) from generate_series(1, 100)",
            10,
        ),
        // 1.4 kB on the wire, 10 MB of digits.
        ("select array_fill(10::numeric ^ 100000, array[100])", 0),
    ] {
        let out = run(sql).await;
        assert!(out.truncated, "{sql}");
        assert!(out.rows.len() <= most, "{sql}: {} rows", out.rows.len());
    }
    let out = run("select array[1, null, 3], 1.5::numeric from generate_series(1, 1000)").await;
    assert!(!out.truncated);
    assert_eq!(out.rows.len(), 1000);
}

/// SQL-6: every platform role has a limit on its temporary files that its session cannot raise;
/// the owner's is higher, so a migration can still sort a large table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_platform_role_has_a_temp_file_limit() {
    let Some(engine) = engine_with(|c| {
        c.query_temp_file_limit_kb = 1024;
        c.owner_temp_file_limit_kb = 512 * 1024;
    })
    .await
    else {
        return;
    };
    let f = Fixture::new(&engine).await;
    // About 20 MB of sorted text: more than `work_mem`, so the sort goes to disk.
    let sort = "select count(distinct md5(g::text)) from generate_series(1, 300000) g";
    for kind in RoleKind::SESSION_KINDS {
        let owner = kind == RoleKind::Owner;
        let mut s = session(&engine, f.db(), kind).await;
        assert_eq!(
            psql(&mut s, "show temp_file_limit").await.unwrap(),
            if owner { "512MB" } else { "1MB" },
            "{}",
            kind.as_str()
        );
        let err = psql(&mut s, "set temp_file_limit = -1").await.unwrap_err();
        assert!(err.contains("42501"), "{}: {err}", kind.as_str());
        close(s).await;
        let out = f.run(kind, StatementMode::Read, sort, vec![]).await;
        if owner {
            assert_eq!(out.unwrap().rows, [vec![Value::Int(300_000)]]);
        } else {
            assert!(
                matches!(&out, Err(EngineError::Sql { code, .. }) if code == "53400"),
                "{}: {out:?}",
                kind.as_str()
            );
        }
    }
}

/// SQL-9: JSON that Postgres holds and the platform cannot read is a refusal that says what to
/// do, not a failure of the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_json_is_refused_and_its_text_can_be_read() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let deep = format!("'{}{}'", "[".repeat(200), "]".repeat(200));
    for value in [
        "'1e400'::jsonb",
        &format!("{deep}::jsonb"),
        &format!("{deep}::json"),
    ] {
        let err = f
            .run(
                RoleKind::Read,
                StatementMode::Read,
                &format!("select {value}"),
                vec![],
            )
            .await
            .unwrap_err();
        assert!(matches!(&err, EngineError::Unsupported(_)), "{err:?}");
        f.run(
            RoleKind::Read,
            StatementMode::Read,
            &format!("select ({value})::text"),
            vec![],
        )
        .await
        .unwrap();
    }
}

/// A catalog sync that answers fixed classes by table and column; others `normal`.
struct TableSync(Vec<(&'static str, &'static str, DataClass)>);

#[async_trait]
impl CatalogSync for TableSync {
    async fn sync(&self, catalog: &Catalog) -> Result<LensSpec, EngineError> {
        let mut columns = Vec::new();
        for t in &catalog.tables {
            for c in &t.columns {
                let class = self
                    .0
                    .iter()
                    .find(|(table, column, _)| *table == t.name && *column == c.name)
                    .map_or(DataClass::Normal, |(_, _, class)| *class);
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

/// SQL-3: the lens view of a parent masks a column as strictly as the strictest child or
/// partition, two levels deep; the views of the children keep their own classes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lens_of_a_parent_is_as_strict_as_its_descendants() {
    let Some(engine) = engine().await else { return };
    let f = vector_fixture(&engine).await;
    let sync = TableSync(vec![
        ("people", "email", DataClass::Personal),
        ("people", "name", DataClass::Secret),
        ("part_b_1", "email", DataClass::Personal),
    ]);
    let migrate = async |up: &str| {
        engine
            .apply_migration(
                f.db(),
                &f.key,
                &MigrationRequest {
                    up: up.to_string(),
                    timeout: Duration::from_secs(10),
                    dry_run: false,
                },
                &sync,
            )
            .await
            .expect("migration")
    };
    migrate(
        "create table directory (id integer, name text, email text); \
         create table people (id integer, name text, email text); \
         insert into people values (1, 'Carol', 'carol@example.test'); \
         create table parts (id integer, email text) partition by range (id); \
         create table part_a partition of parts for values from (0) to (10); \
         create table part_b (id integer, email text) partition by range (id); \
         create table part_b_1 partition of part_b for values from (10) to (20); \
         insert into part_b values (10, 'dave@example.test')",
    )
    .await;
    let out = migrate(
        "alter table people inherit directory; \
         alter table parts attach partition part_b for values from (10) to (20)",
    )
    .await;
    let rel = |t: &str| {
        out.catalog.table("public", t).unwrap().columns[0]
            .identity
            .unwrap()
            .rel_oid
    };
    let parents = |t: &str| out.catalog.table("public", t).unwrap().parents.clone();
    assert_eq!(parents("people"), [rel("directory")]);
    assert_eq!(parents("part_b_1"), [rel("part_b")]);
    assert!(parents("directory").is_empty());

    let read = async |kind: RoleKind, sql: &str| -> String {
        let out = f.run(kind, StatementMode::Read, sql, vec![]).await.unwrap();
        match &out.rows[0][0] {
            Value::Text(t) => t.clone(),
            other => panic!("{sql}: {other:?}"),
        }
    };
    for kind in [RoleKind::MaskedRead, RoleKind::Read] {
        let name = read(kind, "select name from directory").await;
        assert_eq!(name, lens::SECRET_CONSTANT, "{}", kind.as_str());
    }
    for sql in [
        "select email from directory",
        "select email from parts",
        "select email from part_b",
    ] {
        let masked = read(RoleKind::MaskedRead, sql).await;
        assert!(masked.starts_with("p_"), "{sql}: {masked}");
        // `personal` is plain for a person with `view`.
        let plain = read(RoleKind::Read, sql).await;
        assert!(plain.contains('@'), "{sql}: {plain}");
    }
}

/// Backlog T-401: the private memory of one session has a hard limit in the cluster (RLIMIT_DATA,
/// `ruum-data-entrypoint.sh` and `deploy/images/ruum-postgres-data/postgres`). A statement that
/// raises `work_mem` and sorts in memory, and one that builds a huge value, end with "out of
/// memory"; another session of the cluster goes on, and the postmaster did not restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_session_cannot_take_the_memory_of_the_cluster() {
    let Some(engine) = engine().await else { return };
    let f = vector_fixture(&engine).await;
    let mut other = engine.admin().await.unwrap();
    let started = "SELECT pg_catalog.pg_postmaster_start_time()::text";
    let before = psql(&mut other, started).await.unwrap();
    let state = engine.resolve(f.db()).await.unwrap();
    let (mut conn, _) = engine
        .pool(&state, RoleKind::Owner)
        .open(&engine)
        .await
        .unwrap();
    // The session may ask for any work_mem: the limit does not depend on a setting.
    psql(&mut conn, "SET work_mem = '2GB'").await.unwrap();
    for sql in [
        "SELECT count(*) FROM (SELECT g FROM generate_series(1, 20000000) g ORDER BY md5(g::text)) s",
        "SELECT length(string_agg(repeat('x', 1000000), '')) FROM generate_series(1, 700)",
    ] {
        let err = psql(&mut conn, sql).await.expect_err(sql);
        assert!(err.contains("out of memory"), "{sql}: {err}");
        // The same session works on.
        assert_eq!(psql(&mut conn, "SELECT 1").await.unwrap(), "1");
    }
    close(conn).await;
    assert_eq!(psql(&mut other, started).await.unwrap(), before);
}

/// T-481: the numbers behind the limits of one statement, on the data cluster of the machine. Prints a
/// table and checks nothing; the results are in docs/STEP2.md, "The numbers of SQL-SAFE". By hand:
/// `cargo test --release -p ruum-dbengine measure_ -- --ignored --nocapture`. The process keeps memory
/// that it freed, so the memory is right only for the first statement of a process: `MEASURE_LINE=<n>`
/// runs the n-th line alone (from 0).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement, by hand"]
async fn measure_the_memory_and_the_margin_of_a_result() {
    /// The most memory of this process so far, in bytes, after the mark was put back.
    fn peak() -> u64 {
        let s = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = s.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
        let kb: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        kb * 1024
    }
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let role = f.role(RoleKind::Owner);
    let wide = |cell: &str, n: usize| vec![cell; n].join(", ");
    let rows = |cells: &str| format!("select {cells} from generate_series(1, 10000) g");
    let long = |cell: &str, n: u64| format!("select {cell} from generate_series(1, {n}) g");
    let only = std::env::var("MEASURE_LINE").ok();
    let only: Option<usize> = only.map(|n| n.parse().unwrap());
    let mut line = 0;
    println!("cap kB | result kB | rows | truncated | peak MB | ms | statement");
    for (what, sql) in [
        ("1 int", rows("g")),
        ("20 int", rows(&wide("g", 20))),
        ("100 int", rows(&wide("g", 100))),
        ("20 null", rows(&wide("null::text", 20))),
        ("50 null", rows(&wide("null::text", 50))),
        ("100 null", rows(&wide("null::text", 100))),
        ("20 bool", rows(&wide("true", 20))),
        ("20 text of 1", rows(&wide("'x'::text", 20))),
        ("20 text of 20", rows(&wide("repeat('x', 20)", 20))),
        ("1 text of 400", rows("repeat('x', 400)")),
        ("20 numeric", rows(&wide("(g * 1.01)", 20))),
        ("20 uuid", rows(&wide("gen_random_uuid()", 20))),
        ("20 timestamptz", rows(&wide("now()", 20))),
        (
            "10 jsonb of 4 keys",
            rows(&wide(
                "jsonb_build_object('a', g, 'b', 'x', 'c', null, 'd', true)",
                10,
            )),
        ),
        ("int[] of 20", rows("array_fill(g, array[20])")),
        // One cell near the cap: what a message has on top.
        ("one text, 4000 kB", long("repeat('x', 4096000)", 1)),
        (
            "one bytea, 4000 kB",
            long("decode(repeat('00', 4096000), 'hex')", 1),
        ),
        (
            "one int[] of 400 000",
            long("array_fill(7, array[400000])", 1),
        ),
        (
            "one int[] of 600 000",
            long("array_fill(7, array[600000])", 1),
        ),
        (
            "one int[] of 700 000",
            long("array_fill(7, array[700000])", 1),
        ),
        (
            "one text[] of 800 000",
            long("array_fill('x'::text, array[800000])", 1),
        ),
        (
            "one jsonb, 200 000 keys",
            "select jsonb_object_agg(g, g) from generate_series(1, 200000) g".into(),
        ),
        ("1600 int", format!("select {}", wide("1", 1600))),
    ] {
        for cap in [256 * 1024, 4 * 1024 * 1024] {
            line += 1;
            if only.is_some_and(|n| n + 1 != line) {
                continue;
            }
            let mut request = request(&sql, StatementMode::Read, Some(cap));
            request.max_rows = 10_000;
            std::fs::write("/proc/self/clear_refs", "5").unwrap();
            let before = peak();
            let start = std::time::Instant::now();
            let out = engine.execute(&role, &f.key, &request).await;
            let ms = start.elapsed().as_millis();
            let more = peak().saturating_sub(before) as f64 / 1e6;
            match out {
                Ok(o) => {
                    let bytes: u64 = o.rows.iter().flatten().map(Value::size_bytes).sum();
                    println!(
                        "{} | {} | {} | {} | {more:.0} | {ms} | {what}",
                        cap / 1024,
                        bytes / 1024,
                        o.rows.len(),
                        o.truncated,
                    );
                }
                Err(e) => println!("{} | {e} | {what}", cap / 1024),
            }
        }
    }
}
