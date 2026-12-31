//! The security cases of card E-2 ("Done when").

use super::*;
use std::time::{Duration, Instant};

fn request(sql: &str, mode: StatementMode) -> StatementRequest {
    StatementRequest {
        sql: sql.to_string(),
        params: vec![],
        mode,
        timeout: Duration::from_secs(10),
        max_rows: 1000,
        max_bytes: None,
    }
}

async fn users_with_classes<'e>(engine: &'e PostgresEngine) -> Fixture<'e> {
    let f = vector_fixture(engine).await;
    let sync = ClassSync {
        personal: vec!["email", "name", "born"],
        secret: vec!["token"],
    };
    let request = MigrationRequest {
        up: "CREATE TABLE users (id integer PRIMARY KEY, email text UNIQUE, name text, \
             born date, token text, plan text NOT NULL DEFAULT 'free');"
            .to_string(),
        timeout: Duration::from_secs(10),
        dry_run: false,
    };
    engine
        .apply_migration(f.db(), &f.key, &request, &sync)
        .await
        .expect("migration");
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO users (id, email, name, born, token) VALUES \
         (1, 'alice@example.com', 'Alice', '1990-04-01', 'tok_secret_alice'), \
         (2, 'bob@example.com', 'Bob', NULL, NULL)",
        vec![],
    )
    .await
    .expect("insert");
    f
}

/// ruum_dbhost never runs a caller's statement: the hook sees `session_user` = the role of the
/// request for every untrusted statement, in queries of every kind and in a migration's `up`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_statements_run_only_as_the_role_of_the_request() {
    let Some((engine, seen)) = engine_with_hook().await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE t (x integer); CREATE TABLE u (y text);")
        .await
        .unwrap();
    for kind in RoleKind::SESSION_KINDS {
        f.run(kind, StatementMode::Read, "SELECT count(*) FROM t", vec![])
            .await
            .unwrap();
    }
    let _ = f
        .run(RoleKind::Write, StatementMode::Write, "SELECT 1/0", vec![])
        .await;
    let all = seen.0.lock().unwrap().clone();
    assert_eq!(all.len(), 2 + RoleKind::SESSION_KINDS.len() + 1, "{all:#?}");
    for stmt in &all {
        assert_eq!(stmt.session_user, stmt.role_name, "{stmt:?}");
        assert_eq!(stmt.current_user, stmt.role_name, "{stmt:?}");
        assert_ne!(stmt.session_user, "ruum_dbhost");
        assert_eq!(stmt.role_name, role_name(&f.created, stmt.kind));
        assert!(conformance_is_neutral(&stmt.session_user));
    }
    let kinds: Vec<_> = all.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds[..2],
        [RoleKind::Owner, RoleKind::Owner],
        "up runs as owner"
    );
}

fn conformance_is_neutral(name: &str) -> bool {
    name.strip_prefix("r_")
        .is_some_and(|r| r.len() == 16 && r.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// From a query, RESET ROLE, SET ROLE, set_config('role') and SET SESSION AUTHORIZATION cannot
/// reach another role, also in a DO block.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_query_reaches_another_role() {
    let Some(engine) = engine().await else { return };
    let a = Fixture::new(&engine).await;
    let b = Fixture::new(&engine).await;
    let mut targets = vec![
        role_name(&b.created, RoleKind::Owner),
        role_name(&a.created, RoleKind::Mask),
        "ruum_dbhost".to_string(),
        "postgres".to_string(),
    ];
    for kind in RoleKind::SESSION_KINDS {
        let other = if kind == RoleKind::Owner {
            RoleKind::Read
        } else {
            RoleKind::Owner
        };
        targets.push(role_name(&a.created, other));
        let mode = if kind.can_write() {
            StatementMode::Write
        } else {
            StatementMode::Read
        };
        let me = role_name(&a.created, kind);
        for target in &targets {
            for sql in [
                format!("SET ROLE {target}"),
                format!("SELECT set_config('role', '{target}', false)"),
                format!("SELECT set_config('role', '{target}', true)"),
                format!("DO $$ BEGIN EXECUTE 'SET ROLE {target}'; END $$"),
                format!("DO $$ BEGIN PERFORM set_config('role', '{target}', false); END $$"),
                format!("SET SESSION AUTHORIZATION {target}"),
            ] {
                let err = a.run(kind, mode, &sql, vec![]).await.unwrap_err();
                assert!(
                    matches!(&err, EngineError::PermissionDenied(_))
                        || matches!(&err, EngineError::Sql { code, .. } if code == "42501" || code == "22023"),
                    "{} {sql}: {err:?}",
                    kind.as_str()
                );
            }
        }
        targets.pop();
        // RESET ROLE runs, and current_user stays the role (also in a DO block).
        a.run(kind, mode, "RESET ROLE", vec![]).await.unwrap();
        let out = a
            .run(
                kind,
                mode,
                "DO $$ BEGIN RESET ROLE; IF current_user <> session_user THEN \
                 RAISE EXCEPTION 'reached %', current_user; END IF; END $$",
                vec![],
            )
            .await;
        assert!(out.is_ok(), "{out:?}");
        let who = a
            .run(
                kind,
                StatementMode::Read,
                "SELECT current_user::text, session_user::text",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(
            who.rows,
            [vec![Value::Text(me.clone()), Value::Text(me.clone())]]
        );
        // The same in one session that logs in as the role (several statements).
        let mut s = session(&engine, a.db(), kind).await;
        assert_eq!(
            psql(&mut s, "RESET ROLE; SELECT current_user")
                .await
                .unwrap(),
            me
        );
        close(s).await;
    }
}

/// A role of one database cannot connect to (so not read) another database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_of_one_database_cannot_read_another() {
    let Some(engine) = engine().await else { return };
    let a = Fixture::new(&engine).await;
    let b = Fixture::new(&engine).await;
    b.seed_users().await;
    let state = engine.resolve(a.db()).await.unwrap();
    for kind in RoleKind::SESSION_KINDS {
        let pool = engine.pool(&state, kind);
        let password = pool.password(&engine, false).await.unwrap();
        for dbname in [b.db().engine_name.as_str(), "postgres", "template1"] {
            let options = pool.options(&engine, &password).database(dbname);
            let err = PgConnection::connect_with(&options).await.unwrap_err();
            assert_eq!(
                errors::sqlstate(&err).as_deref(),
                Some("42501"),
                "{} -> {dbname}: {err}",
                kind.as_str()
            );
        }
    }
}

/// A masked role cannot read a base table, `ruum_mask.key`, or call `ruum_mask.pseudonym` by
/// name; no lens kind reads the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn masked_roles_reach_neither_the_base_tables_nor_the_key() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
    for kind in [RoleKind::MaskedRead, RoleKind::MaskedWrite] {
        for sql in [
            "SELECT email FROM public.users",
            "SELECT * FROM ruum_mask.key",
            "SELECT ruum_mask.pseudonym('x'::text)",
            "SELECT ruum_mask.hmac12('x')",
            "SELECT ruum_mask.pseudonym_other(1::int)",
            "SELECT query_to_xml('select * from public.users', true, true, '')",
        ] {
            let err = f
                .run(kind, StatementMode::Read, sql, vec![])
                .await
                .unwrap_err();
            assert!(
                matches!(err, EngineError::PermissionDenied(_)),
                "{} {sql}: {err:?}",
                kind.as_str()
            );
        }
        // Through its lens it reads pseudonyms, never the value.
        let out = f
            .run(
                kind,
                StatementMode::Read,
                "SELECT email, token FROM users ORDER BY id",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(
            out.rows[0],
            [
                Value::Text("p_a59fc578d4cb".into()),
                Value::Text(lens::SECRET_CONSTANT.into())
            ]
        );
        assert_eq!(out.rows[1][1], Value::Null);
    }
    for kind in [
        RoleKind::Read,
        RoleKind::Write,
        RoleKind::Owner,
        RoleKind::SecretRead,
    ] {
        let err = f
            .run(
                kind,
                StatementMode::Read,
                "SELECT * FROM ruum_mask.key",
                vec![],
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::PermissionDenied(_)), "{err:?}");
    }
    // nosecret: personal values, the secret masked; base (secret_read): everything.
    let out = f
        .run(
            RoleKind::Read,
            StatementMode::Read,
            "SELECT email, token FROM users WHERE id = 1",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(
        out.rows,
        [vec![
            Value::Text("alice@example.com".into()),
            Value::Text(lens::SECRET_CONSTANT.into())
        ]]
    );
    let out = f
        .run(
            RoleKind::SecretRead,
            StatementMode::Read,
            "SELECT token FROM users WHERE id = 1",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(out.rows, [vec![Value::Text("tok_secret_alice".into())]]);
}

/// The 29 test vectors of spike S-1 (key 0x00..0x1f; `panel/step2-spike-s1.md`, also Q-0's
/// unit test) and the overloads of review-Q-0 notes 1 to 3: type, literal, pseudonym. The
/// pseudonyms are fixed strings that the Rust side (`ruum_core::privacy`) computes.
const VECTORS: &[(&str, &str, &str)] = &[
    ("text", "alice@example.com", "p_a59fc578d4cb"),
    ("text", "Ünïcode ✓ 中文", "p_c9cff20b05f9"),
    ("text", "", "p_d38b42096d80"),
    ("int8", "-42", "p_2156a1be4067"),
    ("int8", "9223372036854775807", "p_250c40be2e1e"),
    ("numeric", "1.50", "p_254d5d122e4a"),
    ("numeric", "-0.000100", "p_076d10355f90"),
    ("numeric", "100", "p_59440f31cb67"),
    (
        "numeric",
        "123456789012345678901234567890.123400",
        "p_32e11e873e69",
    ),
    ("float8", "0.1", "p_c68a3e99cfa2"),
    ("float8", "1e21", "p_0e08c007c8e1"),
    ("float8", "1.5e-5", "p_8734ccb07ac8"),
    ("float8", "0.0001", "p_1f1dcdce1346"),
    ("float8", "-0", "p_7eb533b5b939"),
    ("float8", "3.141592653589793", "p_2a2183e6d5f9"),
    ("float8", "123456789012345.6", "p_648eabc346b5"),
    ("float8", "1234567890123456", "p_a6dbb62fb6fe"),
    ("float8", "1e-320", "p_5ee18f53bf52"),
    ("float8", "Infinity", "p_4d1a00207d32"),
    ("float8", "NaN", "p_7fb853b18b47"),
    (
        "timestamptz",
        "2026-11-07T12:34:56.789+02:00",
        "p_4f00da9579d9",
    ),
    ("timestamptz", "2026-01-01T00:00:00Z", "p_2d5175fd30b8"),
    (
        "timestamptz",
        "1999-12-31T23:59:59.000001-08:00",
        "p_94cbd3d335ea",
    ),
    ("date", "2026-11-07", "p_86cf4c04cf1c"),
    ("bytea", "\\xDEADbeef00", "p_86de3b507e52"),
    ("bytea", "\\x", "p_d38b42096d80"),
    ("bool", "true", "p_4476aeee13a6"),
    ("bool", "false", "p_a290a0a8027b"),
    (
        "uuid",
        "0190F0E2-7C4A-7B3E-9F00-0123456789AB",
        "p_8fc66ef9f72f",
    ),
    // review-Q-0 note 1: int2 and int4 have overloads of their own (canonical: decimal).
    ("int2", "-7", "p_54a07f6735f4"),
    ("int4", "2147483647", "p_9e62a09bcfd3"),
    // review-Q-0 note 2: real in the float4out layout, and timestamp (taken as UTC).
    ("float4", "0.1", "p_c68a3e99cfa2"),
    ("float4", "1e6", "p_9caf87bd675d"),
    ("float4", "123456", "p_8ba539f5f932"),
    ("timestamp", "2026-11-07 12:34:56.5", "p_0cb450a57215"),
    // varchar goes through the text overload; a zero numeric has no sign.
    ("varchar", "Bob", "p_4efbbf79f3f5"),
    ("numeric", "-0.000", "p_3a8b171143bc"),
    // review-Q-0 note 3: BC and infinite values take the type's output text (DateStyle ISO,
    // TimeZone UTC): `0044-03-15 BC`.
    ("date", "0044-03-15 BC", "p_3b990e68c480"),
    ("timestamptz", "0044-03-15 10:00:00+00 BC", "p_045de6a6b9b2"),
    ("date", "infinity", "p_ed12a57469b8"),
    // A type of the generic overload: its output text with fixed settings.
    ("interval", "1 day 02:03:04", "p_bc3f193b1d01"),
];

/// The Rust and the SQL pseudonym agree on the fixed vectors, under hostile session settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_and_sql_pseudonyms_agree_under_hostile_settings() {
    let Some(engine) = engine().await else { return };
    let f = vector_fixture(&engine).await;
    let mut types: Vec<&str> = VECTORS.iter().map(|v| v.0).collect();
    types.sort_unstable();
    types.dedup();
    let up: String = types
        .iter()
        .map(|t| format!("CREATE TABLE v_{t} (i integer PRIMARY KEY, v {t});\n"))
        .collect();
    let sync = ClassSync {
        personal: vec!["v"],
        secret: vec![],
    };
    let request = MigrationRequest {
        up,
        timeout: Duration::from_secs(10),
        dry_run: false,
    };
    engine
        .apply_migration(f.db(), &f.key, &request, &sync)
        .await
        .unwrap();
    // The values go in under hostile settings too (the literals are absolute).
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    for (i, (ty, lit, _)) in VECTORS.iter().enumerate() {
        let sql = format!(
            "INSERT INTO v_{ty} (i, v) VALUES ({i}, {}::{ty})",
            lens::literal(lit)
        );
        psql(&mut owner, &sql).await.unwrap();
    }
    close(owner).await;
    let mut s = session(&engine, f.db(), RoleKind::MaskedRead).await;
    psql(
        &mut s,
        "SET timezone = 'Pacific/Chatham'; SET datestyle = 'SQL, DMY'; \
         SET extra_float_digits = -3; SET bytea_output = 'escape'; \
         SET intervalstyle = 'sql_standard'; SET lc_monetary = 'C'",
    )
    .await
    .unwrap();
    for (i, (ty, lit, want)) in VECTORS.iter().enumerate() {
        let got = psql(&mut s, &format!("SELECT v FROM v_{ty} WHERE i = {i}"))
            .await
            .unwrap();
        assert_eq!(got, *want, "{ty} {lit:?}");
    }
    // The settings were really hostile.
    assert_eq!(
        psql(&mut s, "SHOW timezone").await.unwrap(),
        "Pacific/Chatham"
    );
    close(s).await;
}

/// A statement over the timeout is cancelled (also a DO block that lifts its own timeout).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_over_the_timeout_is_cancelled() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    for (kind, mode, sql) in [
        (RoleKind::Read, StatementMode::Read, "SELECT pg_sleep(5)"),
        (
            RoleKind::Owner,
            StatementMode::Write,
            "DO $$ BEGIN PERFORM set_config('statement_timeout', '0', true); PERFORM pg_sleep(5); END $$",
        ),
    ] {
        let started = Instant::now();
        let mut r = request(sql, mode);
        r.timeout = Duration::from_millis(300);
        let err = engine.execute(&f.role(kind), &f.key, &r).await.unwrap_err();
        assert!(matches!(err, EngineError::Timeout), "{sql}: {err:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

/// Decision 0004-35 (Kimi review D-2, 2): a `DO` block of a migration that lifts the timeouts
/// does not lift them for the next statement, and a migration of many statements, each under
/// its timeout, ends at the wall clock. Both roll back and leave the lens working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migration_cannot_lift_its_limits() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec![],
        secret: vec![],
    };
    let ups = [
        "CREATE TABLE lifted (id integer); \
         DO $$ BEGIN PERFORM set_config('statement_timeout', '0', true); \
         PERFORM set_config('lock_timeout', '0', true); END $$; \
         SELECT pg_sleep(30);"
            .to_string(),
        format!(
            "CREATE TABLE lifted (id integer); {}",
            "SELECT pg_sleep(0.15); ".repeat(20)
        ),
    ];
    for up in ups {
        let started = Instant::now();
        let request = MigrationRequest {
            up: up.clone(),
            timeout: Duration::from_millis(200),
            dry_run: false,
        };
        let err = engine
            .apply_migration(f.db(), &f.key, &request, &sync)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::MigrationFailed(e) if matches!(**e, EngineError::Timeout)),
            "{up}: {err:?}"
        );
        // The wall clock is 10 timeouts (2 s); the cancel grace adds at most 2 s.
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "{up}: {:?}",
            started.elapsed()
        );
        let tables = engine.catalog(f.db()).await.unwrap().tables;
        assert!(
            !tables.iter().any(|t| t.name == "lifted"),
            "{up}: the migration was not rolled back"
        );
        // The lens is back: a lens kind reads.
        f.run(
            RoleKind::MaskedRead,
            StatementMode::Read,
            "SELECT 1",
            vec![],
        )
        .await
        .unwrap();
    }
}

/// T-97: a `DO` block of a migration cannot change how the server lexes the next statement.
/// The engine's splitter and the statement rules lex with standard strings and UTF-8; the
/// engine pins `standard_conforming_strings` and `client_encoding` before each statement, so
/// the server reads the same text. Without the pin, `'a\' -- '` is a string followed by code
/// (`a' -- leak`), and `'é'` arrives as two Latin-1 characters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migration_cannot_change_how_the_next_statement_is_lexed() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec![],
        secret: vec![],
    };
    let up = "CREATE TABLE sink (id integer, v text);\n\
              DO $$ BEGIN PERFORM set_config('standard_conforming_strings', 'off', true); END $$;\n\
              INSERT INTO sink SELECT 1, 'a\\' -- ' || (SELECT 'leak')\n;\n\
              DO $$ BEGIN PERFORM set_config('client_encoding', 'LATIN1', true); END $$;\n\
              INSERT INTO sink VALUES (2, 'é');";
    let request = MigrationRequest {
        up: up.to_string(),
        timeout: Duration::from_secs(10),
        dry_run: false,
    };
    engine
        .apply_migration(f.db(), &f.key, &request, &sync)
        .await
        .unwrap();
    let out = f
        .run(
            RoleKind::Owner,
            StatementMode::Read,
            "SELECT v FROM sink ORDER BY id",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(
        out.rows,
        [
            vec![Value::Text("a\\".into())],
            vec![Value::Text("é".into())]
        ]
    );
}

/// After a request, a pooled connection holds no session option: `SHOW` of statement_timeout,
/// role, search_path (and TimeZone) equal a fresh session.
///
/// The `owner` kind sets the options with `set_config(..., false)`; the other kinds may not run
/// `set_config` (review Q-1, S-1), so they set them with `SET` (session level), one per request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pooled_connection_holds_no_session_option() {
    let Some((engine, seen)) = engine_with_hook().await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    // `SHOW`, one option at a time: the kinds other than `owner` may not run `current_setting`
    // (review-Q-2-s21-2 suggestion 4).
    async fn shown(conn: &mut PgConnection) -> String {
        let mut out = Vec::new();
        for sql in [
            "SHOW statement_timeout",
            "SELECT current_user",
            "SHOW search_path",
            "SHOW TimeZone",
            "SHOW transaction_read_only",
        ] {
            out.push(psql(conn, sql).await.unwrap());
        }
        out.join("|")
    }
    const SET_ALL: &str = "SELECT set_config('statement_timeout', '123s', false), \
                    set_config('search_path', 'pg_catalog', false), \
                    set_config('TimeZone', 'Pacific/Chatham', false), \
                    set_config('default_transaction_read_only', 'on', false)";
    const SET_EACH: [&str; 4] = [
        "SET statement_timeout = '123s'",
        "SET search_path = pg_catalog",
        "SET TimeZone = 'Pacific/Chatham'",
        "SET default_transaction_read_only = on",
    ];
    for kind in [RoleKind::Write, RoleKind::MaskedWrite, RoleKind::Owner] {
        let statements: Vec<&str> = if kind == RoleKind::Owner {
            vec![SET_ALL]
        } else {
            let err = f
                .run(kind, StatementMode::Write, SET_ALL, vec![])
                .await
                .unwrap_err();
            assert!(
                matches!(&err, EngineError::PermissionDenied(_))
                    || matches!(&err, EngineError::Sql { code, .. } if code == "42501"),
                "{}: {err:?}",
                kind.as_str()
            );
            SET_EACH.to_vec()
        };
        for sql in statements {
            // A committed write that sets a session option (it outlives the transaction
            // without DISCARD ALL).
            f.run(kind, StatementMode::Write, sql, vec![])
                .await
                .unwrap();
            let pid = seen.last_pid();
            // The next request gets the same connection, with nothing left.
            let state = engine.resolve(f.db()).await.unwrap();
            let pool = engine.pool(&state, kind);
            assert_eq!(pool.idle_count(), 1);
            let mut lease = pool.acquire(&engine).await.unwrap();
            assert_eq!(
                lease.backend_pid, pid,
                "the connection went back to the pool"
            );
            let pooled = shown(lease.conn()).await;
            lease.release(&engine).await;
            let mut fresh = session(&engine, f.db(), kind).await;
            let clean = shown(&mut fresh).await;
            close(fresh).await;
            assert_eq!(pooled, clean, "{} {sql}", kind.as_str());
            assert!(!pooled.contains("Chatham") && !pooled.contains("123s"));
            assert!(pooled.contains(&role_name(&f.created, kind)));
        }
    }
}

/// The statements that reach `set_config` (review Q-1, R-1 and S-1): directly, through a
/// function that runs a query given as text (also with Unicode escapes in the text), and in a
/// DO block. The statement rules of the query layer cannot read the text of a query in a string,
/// so the engine must refuse them all.
const SET_CONFIG_PATHS: &[&str] = &[
    "SELECT set_config('work_mem', '7MB', true)",
    "SELECT pg_catalog.set_config('statement_timeout', '0', true)",
    "SELECT query_to_xml('select set_config(''work_mem'', ''7MB'', true)', false, false, '')",
    "SELECT query_to_xml(U&'select set\\005fconfig(''statement_timeout'', ''0'', true)', \
     false, false, '')",
    "SELECT query_to_xml_and_xmlschema('select set_config(''work_mem'', ''7MB'', true) as v', \
     false, false, '')",
    "SELECT * FROM ts_stat('select to_tsvector(set_config(''work_mem'', ''7MB'', true))')",
    "SELECT ts_rewrite('a'::tsquery, \
     'select ''a''::tsquery, set_config(''work_mem'', ''7MB'', true)::tsquery')",
    "DO $$ BEGIN PERFORM set_config('work_mem', '7MB', true); END $$",
];

/// Whether the error is the refusal of a function that is revoked from the kind: `set_config`,
/// or (review-Q-2-harden) the function that runs the query text, which is volatile and so
/// revoked too (`query_to_xml`, `ts_stat`, `ts_rewrite`). The `DO` block reaches `set_config`.
fn refused_set_config(err: &EngineError) -> bool {
    let names = |m: &str| {
        ["set_config", "query_to_xml", "ts_stat", "ts_rewrite"]
            .iter()
            .any(|n| m.contains(&format!("permission denied for function {n}")))
    };
    match err {
        EngineError::PermissionDenied(m) => names(m),
        EngineError::Sql { code, message, .. } => code == "42501" && names(message),
        _ => false,
    }
}

/// No kind but `owner` runs `set_config` (review Q-1, S-1), on any path of
/// [`SET_CONFIG_PATHS`], in a new database and in a copy (which has roles of its own). `work_mem`
/// stays the cluster's. The `owner` kind keeps it, also in the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_config_runs_for_no_kind_but_owner() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Full,
            &f.key,
        )
        .await
        .expect("copy");
    let base = f
        .run(RoleKind::Read, StatementMode::Read, "SHOW work_mem", vec![])
        .await
        .unwrap()
        .rows;
    for db in [f.db().clone(), copy.database.clone()] {
        for kind in RoleKind::SESSION_KINDS {
            if kind == RoleKind::Owner {
                continue;
            }
            let mut modes = vec![StatementMode::Read];
            if kind.can_write() {
                modes.push(StatementMode::Write);
            }
            for mode in modes {
                for sql in SET_CONFIG_PATHS {
                    let err = f.run_on(&db, kind, mode, sql, vec![]).await.unwrap_err();
                    assert!(
                        refused_set_config(&err),
                        "{} {mode:?} {sql}: {err:?}",
                        kind.as_str()
                    );
                }
            }
            let now = f
                .run_on(&db, kind, StatementMode::Read, "SHOW work_mem", vec![])
                .await
                .unwrap()
                .rows;
            assert_eq!(now, base, "{}", kind.as_str());
        }
        let out = f
            .run_on(
                &db,
                RoleKind::Owner,
                StatementMode::Write,
                "SELECT set_config('work_mem', '7MB', true), current_setting('work_mem')",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(
            out.rows,
            [vec![Value::Text("7MB".into()), Value::Text("7MB".into())]]
        );
    }
    // In each database only the owner kind holds the right: as the cluster set-up and the
    // engine left it, and the source's owner lost its grant in the copy.
    for (created, other) in [(&f.created, &copy), (&copy, &f.created)] {
        let mut conn = dbhost(&engine, &created.database).await;
        let owner = role_name(created, RoleKind::Owner);
        let mut names: Vec<String> = created.roles.iter().map(|r| r.role_name.clone()).collect();
        names.extend(other.roles.iter().map(|r| r.role_name.clone()));
        let sql = format!(
            "SELECT string_agg(r, ',' ORDER BY r) FROM unnest(ARRAY['{}']) r \
              WHERE has_function_privilege(r, '{}', 'execute')",
            names.join("','"),
            setup::SET_CONFIG
        );
        assert_eq!(psql(&mut conn, &sql).await.unwrap(), owner);
        close(conn).await;
    }
    engine.drop_database(&copy.database).await.unwrap();
}

async fn read_users(e: &PostgresEngine, f: &Fixture<'_>) -> Result<StatementOutcome, EngineError> {
    e.execute(
        &f.role(RoleKind::Read),
        &f.key,
        &request("SELECT count(*) FROM users", StatementMode::Read),
    )
    .await
}

/// The engine refuses a database in which `PUBLIC` may run `set_config` (made before the
/// cluster set-up, or opened by hand): a new engine does not resolve it, and no copy of it is
/// made. Once the grant is gone, it works again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_where_public_may_run_set_config_is_refused() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    // ruum_dbhost holds EXECUTE WITH GRANT OPTION (cluster set-up), so it can open the function
    // to PUBLIC as a database of an older cluster had it.
    let grant = |verb: &str, to: &str| {
        format!(
            "{verb} execute on function {} {to} public",
            setup::SET_CONFIG
        )
    };
    let mut conn = dbhost(&engine, f.db()).await;
    psql(&mut conn, &grant("grant", "to")).await.unwrap();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Full,
            &f.key,
        )
        .await;
    assert!(
        matches!(&copy, Err(EngineError::Internal(m)) if m.contains("set_config")),
        "{copy:?}"
    );
    let fresh = engine_with(|_| {}).await.expect("a second engine");
    let err = read_users(&fresh, &f).await.unwrap_err();
    assert!(
        matches!(&err, EngineError::Internal(m) if m.contains("set_config")),
        "{err:?}"
    );
    // The copy drained the source, which ended this session too.
    close(conn).await;
    let mut conn = dbhost(&engine, f.db()).await;
    psql(&mut conn, &grant("revoke", "from")).await.unwrap();
    close(conn).await;
    let again = engine_with(|_| {}).await.expect("a third engine");
    read_users(&again, &f)
        .await
        .expect("the database works again");
}

/// A connection whose transaction failed (an error, a timeout, a refused write) is closed; a
/// clean one is reused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_whose_transaction_failed_is_closed() {
    let Some((engine, seen)) = engine_with_hook().await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let ok = || {
        f.run(
            RoleKind::Write,
            StatementMode::Write,
            "UPDATE users SET name = name",
            vec![],
        )
    };
    ok().await.unwrap();
    let first = seen.last_pid();
    ok().await.unwrap();
    assert_eq!(seen.last_pid(), first, "a clean connection is reused");
    for bad in [
        "SELECT 1/0",
        "INSERT INTO users (id, name) VALUES (1, 'dup')",
        "SELECT * FROM nope",
    ] {
        let before = seen.last_pid();
        assert!(
            f.run(RoleKind::Write, StatementMode::Write, bad, vec![])
                .await
                .is_err()
        );
        assert_eq!(
            seen.last_pid(),
            before,
            "the failing statement ran on the pooled connection"
        );
        ok().await.unwrap();
        assert_ne!(
            seen.last_pid(),
            before,
            "{bad}: the failed connection was closed"
        );
    }
}

/// Before the pool opens connections for a role, ruum_dbhost resets its settings and password;
/// a connection whose role has other settings is closed (decision 0004-34 c).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_that_changed_its_settings_or_password_is_reset() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let state = engine.resolve(f.db()).await.unwrap();
    for kind in [RoleKind::MaskedWrite, RoleKind::Write, RoleKind::Owner] {
        f.run(
            kind,
            StatementMode::Write,
            "DO $$ BEGIN EXECUTE 'ALTER ROLE ' || current_user || ' SET timezone = ''Pacific/Chatham'''; \
             EXECUTE 'ALTER ROLE ' || current_user || ' SET statement_timeout = 0'; END $$",
            vec![],
        )
        .await
        .unwrap();
        // The setting reaches a new connection of the role.
        let pool = engine.pool(&state, kind);
        pool.close_all().await;
        let out = f
            .run(kind, StatementMode::Read, "SHOW TimeZone", vec![])
            .await
            .unwrap();
        assert_ne!(
            out.rows,
            [vec![Value::Text("Pacific/Chatham".into())]],
            "{}",
            kind.as_str()
        );
        let mut host = dbhost(&engine, f.db()).await;
        let config = psql(
            &mut host,
            &format!(
                "select array_to_string(setconfig, ',') from pg_db_role_setting \
                  where setrole = '{}'::regrole",
                role_name(&f.created, kind)
            ),
        )
        .await
        .unwrap();
        close(host).await;
        assert_eq!(
            config,
            format!(
                "search_path={},temp_file_limit={}",
                pool::search_path(kind),
                engine.config.temp_file_limit_kb(kind)
            )
        );

        // A password the role chose itself stops working at the next reset.
        f.run(
            kind,
            StatementMode::Write,
            "DO $$ BEGIN EXECUTE 'ALTER ROLE ' || current_user || ' PASSWORD ''known'''; END $$",
            vec![],
        )
        .await
        .unwrap();
        pool.close_all().await;
        f.run(kind, StatementMode::Read, "SELECT 1", vec![])
            .await
            .unwrap();
        let options = pool.options(&engine, "known");
        assert!(PgConnection::connect_with(&options).await.is_err());
    }
}

/// Transaction control is refused before it runs (first line); with the first line off, the
/// check after each statement fails the request and closes the connection (second line).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transaction_control_is_caught_before_and_after() {
    let Some((engine, seen)) = engine_with_hook().await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    let err = f
        .run(RoleKind::Owner, StatementMode::Write, "COMMIT", vec![])
        .await
        .unwrap_err();
    assert!(
        matches!(err, EngineError::StatementNotAllowed(_)),
        "{err:?}"
    );
    let before = seen.0.lock().unwrap().len();
    let err = f
        .migrate("CREATE TABLE a1 (x integer); COMMIT; CREATE TABLE b1 (x integer);")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::MigrationFailed(e) if matches!(**e, EngineError::StatementNotAllowed(_))),
        "{err:?}"
    );
    assert_eq!(
        seen.0.lock().unwrap().len(),
        before,
        "nothing of the `up` ran"
    );

    engine
        .allow_transaction_control
        .store(true, Ordering::SeqCst);
    for (sql, mode) in [
        ("COMMIT", StatementMode::Write),
        ("ROLLBACK", StatementMode::Read),
    ] {
        f.run(RoleKind::Owner, StatementMode::Read, "SELECT 1", vec![])
            .await
            .unwrap();
        let pid = seen.last_pid();
        let err = f.run(RoleKind::Owner, mode, sql, vec![]).await.unwrap_err();
        assert!(
            matches!(err, EngineError::TransactionEnded),
            "{sql}: {err:?}"
        );
        f.run(RoleKind::Owner, StatementMode::Read, "SELECT 1", vec![])
            .await
            .unwrap();
        assert_ne!(seen.last_pid(), pid, "{sql}: the connection was closed");
    }
    let err = f
        .migrate("CREATE TABLE a1 (x integer); COMMIT; CREATE TABLE b1 (x integer);")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::MigrationFailed(e) if matches!(**e, EngineError::TransactionEnded)),
        "{err:?}"
    );
    let catalog = engine.catalog(f.db()).await.unwrap();
    assert!(
        catalog.table("public", "b1").is_none(),
        "nothing after the COMMIT ran"
    );
    engine
        .allow_transaction_control
        .store(false, Ordering::SeqCst);
    // The timeout still holds afterwards.
    let mut r = request("SELECT pg_sleep(3)", StatementMode::Read);
    r.timeout = Duration::from_millis(200);
    let err = engine
        .execute(&f.role(RoleKind::Read), &f.key, &r)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Timeout), "{err:?}");
}

/// A branch succeeds while pooled connections of several kinds are open and a long statement
/// runs: the statement is cancelled after the bound, requests during the pause wait and then get
/// `database_not_ready`, and every kind works again afterwards (decision 0004-27).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_drains_a_source_in_use() {
    let Some(engine) = engine_with(|c| {
        c.drain_wait = Duration::from_secs(2);
        c.request_wait = Duration::from_millis(700);
    })
    .await
    else {
        return;
    };
    let engine = Arc::new(engine);
    let f = Fixture::new(&*engine).await;
    f.seed_users().await;
    for kind in RoleKind::SESSION_KINDS {
        f.run(
            kind,
            StatementMode::Read,
            "SELECT count(*) FROM users",
            vec![],
        )
        .await
        .unwrap();
    }
    let role = f.role(RoleKind::Read);
    let key = f.key.clone();
    let e2 = engine.clone();
    let long = tokio::spawn(async move {
        let mut r = request("SELECT pg_sleep(30)", StatementMode::Read);
        r.timeout = Duration::from_secs(60);
        let started = Instant::now();
        let out = e2.execute(&role, &key, &r).await;
        (out, started.elapsed())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let e3 = engine.clone();
    let source = f.db().clone();
    let source_key = f.key.clone();
    let tenant = f.db().tenant_id;
    let copy = tokio::spawn(async move {
        let started = Instant::now();
        let (branch_key, _) = conformance::test_key();
        let out = e3
            .copy_database(
                &source,
                &source_key,
                &conformance::new_database(tenant),
                &CopyData::Full,
                &branch_key,
            )
            .await;
        (out, started.elapsed())
    });
    // The pause begins when the copy asks for the gate: no reader gets in from then on.
    let state = engine.resolve(f.db()).await.unwrap();
    let started = Instant::now();
    while state.gate.try_read().is_ok() {
        assert!(started.elapsed() < Duration::from_secs(20), "no drain");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // A request during the pause waits, then gets database_not_ready.
    let started = Instant::now();
    let err = f
        .run(RoleKind::Write, StatementMode::Read, "SELECT 1", vec![])
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::NotReady), "{err:?}");
    assert!(err.is_retryable());
    assert!(started.elapsed() >= Duration::from_millis(600), "it waited");

    let (out, took) = long.await.unwrap();
    assert!(
        matches!(out, Err(EngineError::NotReady)),
        "the long statement was cancelled: {out:?}"
    );
    assert!(
        took < Duration::from_secs(10),
        "cancelled after the bound: {took:?}"
    );
    let (copied, took) = copy.await.unwrap();
    let copied = copied.expect("the branch succeeds");
    assert!(
        took >= Duration::from_secs(2),
        "it waited for the bound: {took:?}"
    );
    assert_eq!(f.user_names(&copied.database).await, ["Ann", "Bob", "Cid"]);
    for kind in RoleKind::SESSION_KINDS {
        f.run(
            kind,
            StatementMode::Read,
            "SELECT count(*) FROM users",
            vec![],
        )
        .await
        .unwrap();
    }
    f.run(
        RoleKind::Write,
        StatementMode::Write,
        "INSERT INTO users (id, name) VALUES (4, 'Dan')",
        vec![],
    )
    .await
    .unwrap();
}

/// A masked branch masks with the source's key and holds the branch's key in `ruum_mask.key`
/// before it is returned (decision 0004-25); non-text personal columns become text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_branch_masks_with_the_source_key_and_holds_its_own() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
    // The source key is random; the branch key is the vector key, so its pseudonyms are known.
    let (source_key, _) = conformance::test_key();
    let source = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Full,
            &source_key,
        )
        .await
        .unwrap();
    let src = |kind| RoleRef::new(source.database.clone(), kind).unwrap();
    // Re-key the source: a full copy of the vector-key database with its own random key.
    let source_email = engine
        .execute(
            &src(RoleKind::MaskedRead),
            &source_key,
            &request(
                "SELECT email, born FROM users WHERE id = 1",
                StatementMode::Read,
            ),
        )
        .await
        .unwrap()
        .rows[0]
        .clone();
    assert_ne!(
        source_email[0],
        Value::Text("p_a59fc578d4cb".into()),
        "the copy has its own key"
    );
    let col = |c: &str| ColumnRef {
        schema: "public".into(),
        table: "users".into(),
        column: c.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (col("email"), MaskAs::Pseudonym),
            (col("name"), MaskAs::Pseudonym),
            (col("born"), MaskAs::Pseudonym),
            (col("token"), MaskAs::Null),
        ],
        planned_from: None,
    };
    let branch = engine
        .copy_database(
            &source.database,
            &source_key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &vector_key(),
        )
        .await
        .unwrap();
    let br = |kind| RoleRef::new(branch.database.clone(), kind).unwrap();
    // The base table holds what the source's masked lens shows (the source's key).
    let base = engine
        .execute(
            &br(RoleKind::SecretRead),
            &vector_key(),
            &request(
                "SELECT email, born, token FROM users WHERE id = 1",
                StatementMode::Read,
            ),
        )
        .await
        .unwrap();
    assert_eq!(base.rows[0][0], source_email[0]);
    assert_eq!(
        base.rows[0][1], source_email[1],
        "a date column became its text pseudonym"
    );
    assert_eq!(base.rows[0][2], Value::Null, "a secret became NULL");
    assert_eq!(base.columns[1].type_name, "text");
    let catalog = engine.catalog(&branch.database).await.unwrap();
    assert_eq!(
        catalog
            .table("public", "users")
            .unwrap()
            .column("born")
            .unwrap()
            .data_type,
        "text"
    );
    // The branch's own key is installed: a new value gets the vector-key pseudonym.
    engine
        .execute(
            &br(RoleKind::Owner),
            &vector_key(),
            &request(
                "INSERT INTO users (id, email) VALUES (9, 'alice@example.com')",
                StatementMode::Write,
            ),
        )
        .await
        .unwrap();
    let out = engine
        .execute(
            &br(RoleKind::MaskedRead),
            &vector_key(),
            &request("SELECT email FROM users WHERE id = 9", StatementMode::Read),
        )
        .await
        .unwrap();
    assert_eq!(out.rows, [vec![Value::Text("p_a59fc578d4cb".into())]]);
    // The source still works with its own key.
    let again = engine
        .execute(
            &src(RoleKind::MaskedRead),
            &source_key,
            &request(
                "SELECT email, born FROM users WHERE id = 1",
                StatementMode::Read,
            ),
        )
        .await
        .unwrap();
    assert_eq!(again.rows[0], source_email);
}

/// A pg_dump export holds no `ruum_mask`, `ruum_masked` or `ruum_nosecret` object, no role and
/// no grant, and an import of it into a new database installs the key handed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_export_holds_no_ruum_object_and_imports_with_the_key_handed_in() {
    let Some(engine) = engine().await else { return };
    let (key, _) = conformance::test_key();
    let f = Fixture {
        created: engine
            .create_database(&conformance::new_database(Uuid::now_v7()), &key)
            .await
            .unwrap(),
        engine: &engine,
        key: key.clone(),
        key_bytes: [0; 32],
    };
    f.migrate(
        "CREATE TABLE users (id serial PRIMARY KEY, email text NOT NULL, note text);
         CREATE VIEW emails AS SELECT email FROM users;
         CREATE FUNCTION public.shout(t text) RETURNS text LANGUAGE sql AS $$ SELECT upper(t) $$;",
    )
    .await
    .unwrap();
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO users (email, note) VALUES ('alice@example.com', 'a; b'), ('bob@example.com', E'tab\\there')",
        vec![],
    )
    .await
    .unwrap();
    let text = String::from_utf8(
        engine
            .export(f.db(), ExportFormat::Sql)
            .await
            .unwrap()
            .into_bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    let lower = text.to_lowercase();
    for word in [
        "ruum_mask",
        "ruum_masked",
        "ruum_nosecret",
        "ruum_meta",
        "create role",
        "grant ",
        "revoke ",
        "owner to",
    ] {
        assert!(!lower.contains(word), "the export holds {word:?}");
    }
    for role in &f.created.roles {
        assert!(!text.contains(&role.role_name));
    }
    assert!(text.contains("alice@example.com") && text.contains("CREATE VIEW public.emails"));

    let imported = engine
        .import_sql(
            &conformance::new_database(f.db().tenant_id),
            &vector_key(),
            &text,
            Duration::from_secs(30),
            &ClassSync {
                personal: vec!["email"],
                secret: vec![],
            },
        )
        .await
        .unwrap();
    let role = |kind| RoleRef::new(imported.database.clone(), kind).unwrap();
    let out = engine
        .execute(
            &role(RoleKind::MaskedRead),
            &vector_key(),
            &request(
                "SELECT email, note FROM users ORDER BY id",
                StatementMode::Read,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        out.rows[0],
        [
            Value::Text("p_a59fc578d4cb".into()),
            Value::Text("a; b".into())
        ]
    );
    assert_eq!(out.rows[1][1], Value::Text("tab\there".into()));
    // The sequence of the serial column came along. (The owner writes: the database holds the
    // tenant function `shout`, so a `write` session may not, decision 0004-38.)
    engine
        .execute(
            &role(RoleKind::Owner),
            &vector_key(),
            &request(
                "INSERT INTO users (email) VALUES ('c@example.com')",
                StatementMode::Write,
            ),
        )
        .await
        .unwrap();
    let out = engine
        .execute(
            &role(RoleKind::Owner),
            &vector_key(),
            &request(
                "SELECT max(id), public.shout('x') FROM users",
                StatementMode::Read,
            ),
        )
        .await
        .unwrap();
    assert_eq!(out.rows, [vec![Value::Int(3), Value::Text("X".into())]]);
}

/// The facts of a new database (and of a copy): the pseudonym functions, TEMPORARY, the
/// memberships of ruum_dbhost, the owners of the schemas and tables (decision 0004-33, 0004-34).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_roles_schemas_and_functions_are_as_specified() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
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
        .unwrap();
    for created in [&f.created, &copy] {
        let db = &created.database;
        let mut host = dbhost(&engine, db).await;
        let r = |k| role_name(created, k);
        let fns = psql(
            &mut host,
            "select string_agg(distinct format('%s|%s|%s', p.prosecdef, pg_get_userbyid(p.proowner), \
                    array_to_string(p.proconfig, ',')), ';') \
               from pg_proc p where p.pronamespace = 'ruum_mask'::regnamespace and p.proname = 'pseudonym'",
        )
        .await
        .unwrap();
        assert_eq!(
            fns,
            format!("t|{}|search_path=pg_catalog, pg_temp", r(RoleKind::Mask))
        );
        let others = psql(
            &mut host,
            "select count(*) from pg_proc p where p.pronamespace = 'ruum_mask'::regnamespace \
              and not (array_to_string(p.proconfig, ',') like 'search_path=pg_catalog, pg_temp%')",
        )
        .await
        .unwrap();
        assert_eq!(
            others, "0",
            "every function of ruum_mask fixes its search_path"
        );
        // Only the masked kinds may execute pseudonym, nobody hmac12 or canonical.
        let execs = psql(
            &mut host,
            &format!(
                "select count(*) from pg_proc p, pg_roles r \
                  where p.pronamespace = 'ruum_mask'::regnamespace and r.rolname in ({}) \
                    and has_function_privilege(r.oid, p.oid, 'execute') \
                    and (r.rolname not in ('{}', '{}') or p.proname in ('hmac12', 'canonical'))",
                RoleKind::ALL
                    .iter()
                    .filter(|k| **k != RoleKind::Mask)
                    .map(|k| format!("'{}'", r(*k)))
                    .collect::<Vec<_>>()
                    .join(", "),
                r(RoleKind::MaskedRead),
                r(RoleKind::MaskedWrite)
            ),
        )
        .await
        .unwrap();
        assert_eq!(execs, "0");
        for kind in RoleKind::ALL {
            let temp = psql(
                &mut host,
                &format!(
                    "select has_database_privilege('{}', current_database(), 'temporary')",
                    r(kind)
                ),
            )
            .await
            .unwrap();
            assert_eq!(temp, "f", "{} has no TEMPORARY", kind.as_str());
        }
        let members = psql(
            &mut host,
            "select coalesce(string_agg(format('%s:%s/%s/%s', g.rolname, m.admin_option, m.inherit_option, m.set_option), ',' order by g.rolname), '') \
               from pg_auth_members m join pg_roles g on g.oid = m.roleid \
              where m.member = 'ruum_dbhost'::regrole and m.grantor = 'ruum_dbhost'::regrole",
        )
        .await
        .unwrap();
        let mine: Vec<&str> = members
            .split(',')
            .filter(|m| {
                created
                    .roles
                    .iter()
                    .any(|r| m.starts_with(&format!("{}:", r.role_name)))
            })
            .collect();
        assert_eq!(
            mine,
            [format!("{}:f/f/t", r(RoleKind::Mask))],
            "SET-only membership in mask, none in a LOGIN kind"
        );
        let schemas = psql(
            &mut host,
            "select string_agg(distinct pg_get_userbyid(nspowner), ',') from pg_namespace \
              where nspname in ('public', 'ruum_meta', 'ruum_mask', 'ruum_masked', 'ruum_nosecret', 'extensions')",
        )
        .await
        .unwrap();
        assert_eq!(schemas, "ruum_dbhost", "ruum_dbhost owns every schema");
        let owned = psql(
            &mut host,
            &format!(
                "select (select count(*) from pg_namespace where nspowner = '{o}'::regrole) || '|' || \
                        (select count(*) from pg_class where relowner = '{o}'::regrole \
                            and relnamespace not in ('public'::regnamespace, 'pg_toast'::regnamespace)) || '|' || \
                        (select count(*) from pg_class where relowner = '{o}'::regrole and relkind = 'r')",
                o = r(RoleKind::Owner)
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            owned, "0|0|1",
            "the owner kind owns the tables of public only"
        );
        let key_owner = psql(
            &mut host,
            "select pg_get_userbyid(relowner) from pg_class where oid = 'ruum_mask.key'::regclass",
        )
        .await
        .unwrap();
        assert_eq!(key_owner, r(RoleKind::Mask));
        let grants = psql(
            &mut host,
            "select count(*) from pg_class c, aclexplode(c.relacl) a \
              where c.oid = 'ruum_mask.key'::regclass and a.grantee <> c.relowner",
        )
        .await
        .unwrap();
        assert_eq!(grants, "0", "nobody but mask has a right on the key");
        close(host).await;
    }
}

/// The lens views are dropped before a migration and rebuilt with the catalog sync after it,
/// also after a failed one: a migration may retype or drop a column that a lens view reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migration_may_retype_a_column_of_the_lens() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
    let sync = ClassSync {
        personal: vec!["email", "name", "born"],
        secret: vec!["token"],
    };
    let migrate = |up: &str| MigrationRequest {
        up: up.to_string(),
        timeout: Duration::from_secs(10),
        dry_run: false,
    };
    engine
        .apply_migration(f.db(), &f.key, &migrate("ALTER TABLE users ALTER COLUMN born TYPE timestamptz; ALTER TABLE users DROP COLUMN plan;"), &sync)
        .await
        .unwrap();
    let err = engine
        .apply_migration(
            f.db(),
            &f.key,
            &migrate("ALTER TABLE users DROP COLUMN name; SELECT 1/0;"),
            &sync,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::MigrationFailed(_)));
    for kind in [RoleKind::Read, RoleKind::MaskedRead] {
        let out = f
            .run(
                kind,
                StatementMode::Read,
                "SELECT name, born FROM users WHERE id = 1",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(out.rows.len(), 1, "{}", kind.as_str());
    }
    let out = f
        .run(
            RoleKind::MaskedRead,
            StatementMode::Read,
            "SELECT born FROM users WHERE id = 1",
            vec![],
        )
        .await
        .unwrap();
    assert!(matches!(&out.rows[0][0], Value::Text(p) if p.starts_with("p_")));
    // A failing sync leaves the lens dropped: the lens kinds fail closed, then a sync repairs it.
    struct Failing;
    #[async_trait]
    impl CatalogSync for Failing {
        async fn sync(&self, _: &Catalog) -> Result<LensSpec, EngineError> {
            Err(EngineError::Internal("platform down".into()))
        }
    }
    let err = engine
        .apply_migration(
            f.db(),
            &f.key,
            &migrate("ALTER TABLE users ADD COLUMN extra text;"),
            &Failing,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::CatalogSync(_)), "{err:?}");
    let err = f
        .run(
            RoleKind::MaskedRead,
            StatementMode::Read,
            "SELECT 1",
            vec![],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::NotReady), "{err:?}");
    f.run(
        RoleKind::Owner,
        StatementMode::Read,
        "SELECT extra FROM users",
        vec![],
    )
    .await
    .unwrap();
    engine.sync_lens(f.db(), &f.key, &sync).await.unwrap();
    let out = f
        .run(
            RoleKind::MaskedRead,
            StatementMode::Read,
            "SELECT extra FROM users WHERE id = 1",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(out.rows, [vec![Value::Null]]);
}

/// Extensions live in the schema `extensions`, reachable by every kind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extensions_are_reachable_by_every_kind() {
    let Some(engine) = engine().await else { return };
    let mut new = conformance::new_database(Uuid::now_v7());
    new.extensions = vec!["pg_trgm".into(), "citext".into()];
    let (key, key_bytes) = conformance::test_key();
    let created = engine.create_database(&new, &key).await.unwrap();
    let f = Fixture {
        engine: &engine,
        created,
        key,
        key_bytes,
    };
    f.migrate("CREATE TABLE t (name citext);").await.unwrap();
    for kind in RoleKind::SESSION_KINDS {
        let out = f
            .run(
                kind,
                StatementMode::Read,
                "SELECT similarity('abc', 'abd') > 0",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(out.rows, [vec![Value::Bool(true)]], "{}", kind.as_str());
    }
    let mut host = dbhost(&engine, f.db()).await;
    let where_ = psql(&mut host, "select string_agg(distinct extnamespace::regnamespace::text, ',') from pg_extension where extname <> 'plpgsql'").await.unwrap();
    close(host).await;
    assert_eq!(where_, "extensions");
    assert!(
        engine
            .catalog(f.db())
            .await
            .unwrap()
            .tables
            .iter()
            .all(|t| t.schema == "public")
    );
}

/// Errors carry the SQLSTATE and the primary message only: no row value of the DETAIL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn errors_hold_no_row_values() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
    for kind in [RoleKind::Owner, RoleKind::Write] {
        let err = f
            .run(
                kind,
                StatementMode::Write,
                "UPDATE users SET email = 'alice@example.com' WHERE id = 2",
                vec![],
            )
            .await
            .unwrap_err();
        let EngineError::Sql { code, message, .. } = &err else {
            panic!("{err:?}")
        };
        assert_eq!(code, "23505");
        assert!(message.contains("users_email_key"), "{message}");
        assert!(
            !message.contains("alice@example.com") && !message.contains("Key ("),
            "{message}"
        );
    }
}

/// Results: types, sources through the lens, numbers, arrays, a type to cast.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn result_values_and_sources() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
    let out = f
        .run(
            RoleKind::Read,
            StatementMode::Read,
            "SELECT id, email, 12.50::numeric AS n, ARRAY[1, NULL, 3] AS a, '{\"k\": 1}'::jsonb AS j, \
                    born, now() > '2000-01-01' AS t, '00000000-0000-0000-0000-000000000001'::uuid AS u \
               FROM users WHERE id = $1 AND email = $2 AND $3::numeric > 1 AND $4::text IS NULL",
            vec![
                Value::Int(1),
                Value::Text("alice@example.com".into()),
                Value::Numeric("1.5".into()),
                Value::Null,
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        out.rows,
        [vec![
            Value::Int(1),
            Value::Text("alice@example.com".into()),
            Value::Numeric("12.50".into()),
            Value::Array(vec![Value::Int(1), Value::Null, Value::Int(3)]),
            Value::Json(serde_json::json!({"k": 1})),
            Value::Date(time::macros::date!(1990 - 04 - 01)),
            Value::Bool(true),
            Value::Uuid(Uuid::from_u128(1)),
        ]]
    );
    let types: Vec<_> = out.columns.iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(
        types,
        [
            "integer",
            "text",
            "numeric",
            "integer[]",
            "jsonb",
            "date",
            "boolean",
            "uuid"
        ]
    );
    assert_eq!(
        out.columns[1].source,
        Some(ColumnRef {
            schema: "public".into(),
            table: "users".into(),
            column: "email".into()
        }),
        "a column of a lens view comes from the table"
    );
    // A zero-row result still describes its columns.
    let out = f
        .run(
            RoleKind::MaskedRead,
            StatementMode::Read,
            "SELECT email, born FROM users WHERE false",
            vec![],
        )
        .await
        .unwrap();
    assert!(out.rows.is_empty());
    assert_eq!(
        out.columns
            .iter()
            .map(|c| c.type_name.as_str())
            .collect::<Vec<_>>(),
        ["text", "text"]
    );
    let err = f
        .run(
            RoleKind::Read,
            StatementMode::Read,
            "SELECT interval '1 day'",
            vec![],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Unsupported(_)), "{err:?}");
}

/// An error raised inside a function, a trigger or a `RAISE` is marked `in_routine`, because the
/// code chose its SQLSTATE and text (review-Q-2-2 P-2); an error of the engine itself is not.
/// The query layer shows no object name for the first. Masked sessions reach no tenant code any
/// more (decision 0004-38), so a `DO` block, which the query rules refuse but the engine runs,
/// stands for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn errors_from_inside_a_routine_are_marked() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.seed_users().await;
    for kind in [
        RoleKind::Read,
        RoleKind::MaskedRead,
        RoleKind::Write,
        RoleKind::MaskedWrite,
    ] {
        let err = f
            .run(
                kind,
                StatementMode::Read,
                "DO $$ BEGIN RAISE EXCEPTION USING errcode = '23514', message = 'bad \"tokcommon\"'; END $$",
                vec![],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::Sql { code, in_routine: true, .. } if code == "23514"),
            "{}: {err:?}",
            kind.as_str()
        );
        let err = f
            .run(kind, StatementMode::Read, "SELECT 1 / 0", vec![])
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::Sql { code, in_routine: false, .. } if code == "22012"),
            "{}: {err:?}",
            kind.as_str()
        );
    }
}

/// Card CORE-3, backlog T-258 (3): a statement that never names a hidden column can still get
/// its rows in the order of that column, from an index that has it. `execute` shows the leak
/// (the reason for this rule); `execute_without_index_order` reads the rows in the order of the
/// table, also under a row cap and for an aggregate that keeps its input order, and the setting
/// ends with the transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_index_order_the_rows_do_not_tell_a_hidden_value() {
    let Some(engine) = engine().await else { return };
    let f = users_with_classes(&engine).await;
    // The later a row, the lower its email; five rows of the plan `rare`.
    for sql in [
        "INSERT INTO users (id, email, plan) SELECT i, 'u' || (90000 - i) || '@example.com', \
         CASE WHEN i % 1000 = 0 THEN 'rare' ELSE 'free' END FROM generate_series(1001, 6000) i",
        "ANALYZE users",
    ] {
        f.run(RoleKind::Owner, StatementMode::Write, sql, vec![])
            .await
            .unwrap();
    }
    f.migrate("CREATE INDEX users_plan_email ON users (plan, email) INCLUDE (id);")
        .await
        .unwrap();
    let role = RoleRef::new(f.db().clone(), RoleKind::MaskedRead).unwrap();
    let ids = |out: StatementOutcome| -> Vec<i64> {
        out.rows
            .iter()
            .map(|r| match &r[0] {
                Value::Int(i) => *i,
                other => panic!("{other:?}"),
            })
            .collect()
    };
    let rare = request(
        "SELECT id FROM users WHERE plan = 'rare'",
        StatementMode::Read,
    );
    let by_email = vec![6000, 5000, 4000, 3000, 2000];
    let by_row = vec![2000, 3000, 4000, 5000, 6000];
    let leaked = engine.execute(&role, &f.key, &rare).await.unwrap();
    assert_eq!(ids(leaked), by_email, "the leak that the rule closes");
    let safe = engine
        .execute_without_index_order(&role, &f.key, &rare)
        .await
        .unwrap();
    assert_eq!(ids(safe), by_row);
    // Under a cap, the first rows of the table, not the lowest emails.
    let capped = request(
        "SELECT id FROM users WHERE plan = 'rare' LIMIT 2",
        StatementMode::Read,
    );
    let safe = engine
        .execute_without_index_order(&role, &f.key, &capped)
        .await
        .unwrap();
    assert_eq!(ids(safe), by_row[..2]);
    let joined = request(
        "SELECT string_agg(id::text, ',') FROM users WHERE plan = 'rare'",
        StatementMode::Read,
    );
    let safe = engine
        .execute_without_index_order(&role, &f.key, &joined)
        .await
        .unwrap();
    assert_eq!(
        safe.rows[0][0],
        Value::Text("2000,3000,4000,5000,6000".into())
    );
    // An order that the statement asks for works, and the next request has the planner's defaults.
    let sorted = request(
        "SELECT id FROM users WHERE plan = 'rare' ORDER BY id DESC",
        StatementMode::Read,
    );
    let safe = engine
        .execute_without_index_order(&role, &f.key, &sorted)
        .await
        .unwrap();
    assert_eq!(ids(safe), by_email);
    let after = engine.execute(&role, &f.key, &rare).await.unwrap();
    assert_eq!(
        ids(after),
        by_email,
        "the setting ends with its transaction"
    );
}

/// The check of a platform role's settings looks at the role itself and at the defaults of the
/// database, not at the settings of other roles (card DBSAFE).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_settings_check_ignores_other_roles_per_database_settings() {
    let Some(engine) = engine().await else { return };
    let a = Fixture::new(&engine).await;
    let b = Fixture::new(&engine).await;
    let app = engine
        .create_app_role(a.db(), RoleKind::AppWrite, Uuid::now_v7())
        .await
        .expect("app role");
    let mut admin = engine.admin().await.expect("admin");
    for db in [a.db(), b.db()] {
        psql(
            &mut admin,
            &format!(
                "ALTER ROLE {} IN DATABASE {} SET work_mem = '8MB'",
                lens::ident(&app.role_name),
                lens::ident(&db.engine_name)
            ),
        )
        .await
        .expect("a setting of another role");
    }
    drop(admin);

    // A fresh engine with cold pools opens platform roles on both databases cleanly.
    let fresh = super::engine().await.expect("fresh engine");
    for db in [b.db(), a.db()] {
        for kind in [RoleKind::Read, RoleKind::MaskedRead, RoleKind::Owner] {
            let role = RoleRef::new(db.clone(), kind).unwrap();
            let key = if db == a.db() { &a.key } else { &b.key };
            let out = fresh
                .execute(&role, key, &request("SELECT 1", StatementMode::Read))
                .await
                .unwrap_or_else(|e| panic!("{} on {}: {e:?}", kind.as_str(), db.engine_name));
            assert_eq!(out.rows, vec![vec![Value::Int(1)]]);
        }
    }

    // Database-wide defaults (setrole = 0) are still caught by the settings check.
    let mut admin = engine.admin().await.expect("admin");
    psql(
        &mut admin,
        &format!(
            "ALTER DATABASE {} SET work_mem = '8MB'",
            lens::ident(&b.db().engine_name)
        ),
    )
    .await
    .expect("set database default");
    drop(admin);
    let state_b = fresh.resolve(b.db()).await.unwrap();
    fresh.pool(&state_b, RoleKind::Owner).close_all().await;
    let owner_b = RoleRef::new(b.db().clone(), RoleKind::Owner).unwrap();
    let err = fresh
        .execute(&owner_b, &b.key, &request("SELECT 1", StatementMode::Read))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Internal(m) if m.contains("settings")),
        "database default must be caught: {err:?}"
    );
    let mut admin = engine.admin().await.expect("admin");
    psql(
        &mut admin,
        &format!(
            "ALTER DATABASE {} RESET ALL",
            lens::ident(&b.db().engine_name)
        ),
    )
    .await
    .expect("reset database default");
    drop(admin);
    fresh
        .execute(&owner_b, &b.key, &request("SELECT 1", StatementMode::Read))
        .await
        .expect("recovers once database default is cleared");

    // A platform role's own per-database setting is still detected and reset.
    let mut admin = engine.admin().await.expect("admin");
    psql(
        &mut admin,
        &format!(
            "ALTER ROLE {} IN DATABASE {} SET timezone = 'Pacific/Chatham'",
            lens::ident(&role_name(&b.created, RoleKind::Owner)),
            lens::ident(&b.db().engine_name)
        ),
    )
    .await
    .expect("set platform role per-database setting");
    drop(admin);
    fresh.pool(&state_b, RoleKind::Owner).close_all().await;
    let out = fresh
        .execute(
            &owner_b,
            &b.key,
            &request("SHOW TimeZone", StatementMode::Read),
        )
        .await
        .expect("resets platform role per-database setting");
    assert_ne!(out.rows, vec![vec![Value::Text("Pacific/Chatham".into())]]);
}

/// Temporary executable script for `RUUM_PG_DUMP` export tests, removed on drop.
struct TempScript {
    path: std::path::PathBuf,
}

impl TempScript {
    fn new(name: &str, body: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("ruum_dbsafe_{name}_{}.sh", Uuid::now_v7()));
        std::fs::write(&path, body).expect("write temp script");
        let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(&path, perms).expect("chmod");
        Self { path }
    }

    fn path_str(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// An export holds the drain gate until it finishes or is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_holds_drain_gate_until_finished_or_dropped() {
    let slow = TempScript::new("gate_slow", "#!/bin/sh\nsleep 2\nprintf -- '-- ok\\n'\n");
    let Some(engine) = engine_with(|c| c.pg_dump = slow.path_str()).await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    let state = engine.resolve(f.db()).await.unwrap();

    let export = engine
        .export(f.db(), ExportFormat::Sql)
        .await
        .expect("start export");
    // Past the start of the task that reads the output.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        state.gate.try_write().is_err(),
        "drain gate must be held while export runs"
    );
    let bytes = export.into_bytes().await.expect("read export");
    assert_eq!(bytes, b"-- ok\n");
    assert!(
        state.gate.try_write().is_ok(),
        "drain gate must be released after export completes"
    );

    // Dropping an unfinished export stops the child and releases the gate promptly.
    let hang = TempScript::new("gate_drop", "#!/bin/sh\nsleep 15\n");
    let Some(engine2) = engine_with(|c| c.pg_dump = hang.path_str()).await else {
        return;
    };
    let state2 = engine2.resolve(f.db()).await.unwrap();
    let export2 = engine2
        .export(f.db(), ExportFormat::Sql)
        .await
        .expect("start export2");
    assert!(state2.gate.try_write().is_err());
    drop(export2);
    let deadline = Instant::now() + Duration::from_secs(3);
    while state2.gate.try_write().is_err() {
        assert!(Instant::now() < deadline, "gate not released after drop");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `stderr` is read concurrently with a bound so large error output never
/// deadlocks `pg_dump`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_reads_large_stderr_concurrently_without_deadlock() {
    let ok_script = TempScript::new(
        "stderr_ok",
        "#!/bin/sh\nhead -c 196608 /dev/zero | tr '\\0' 'e' >&2\nprintf -- '-- ok\\n'\n",
    );
    let Some(engine) = engine_with(|c| c.pg_dump = ok_script.path_str()).await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    let export = engine
        .export(f.db(), ExportFormat::Sql)
        .await
        .expect("start export");
    let bytes = tokio::time::timeout(Duration::from_secs(5), export.into_bytes())
        .await
        .expect("export must not deadlock on large stderr")
        .expect("export ok");
    assert_eq!(bytes, b"-- ok\n");

    let fail_script = TempScript::new(
        "stderr_fail",
        "#!/bin/sh\nhead -c 196608 /dev/zero | tr '\\0' 'x' >&2\nexit 1\n",
    );
    let Some(engine2) = engine_with(|c| c.pg_dump = fail_script.path_str()).await else {
        return;
    };
    let export2 = engine2
        .export(f.db(), ExportFormat::Sql)
        .await
        .expect("start failing export");
    let err = tokio::time::timeout(Duration::from_secs(5), export2.into_bytes())
        .await
        .expect("failing export must not deadlock on large stderr")
        .unwrap_err();
    assert!(matches!(err, EngineError::Internal(_)), "{err:?}");
}

/// An export renews a changed owner password once, and never loops forever
/// when authentication keeps failing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_renews_changed_owner_password_once() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE items (id integer PRIMARY KEY, label text)")
        .await
        .unwrap();
    // Warm the owner pool so it caches its current password.
    f.run(RoleKind::Owner, StatementMode::Read, "SELECT 1", vec![])
        .await
        .unwrap();
    // Change the owner's password directly; the cached password is now stale.
    let mut admin = engine.admin().await.expect("admin");
    psql(
        &mut admin,
        &format!(
            "ALTER ROLE {} PASSWORD 'rotated_elsewhere'",
            lens::ident(&role_name(&f.created, RoleKind::Owner))
        ),
    )
    .await
    .expect("change owner password");
    drop(admin);

    let sql = String::from_utf8(
        engine
            .export(f.db(), ExportFormat::Sql)
            .await
            .expect("start export")
            .into_bytes()
            .await
            .expect("export succeeds after renewing the password once"),
    )
    .unwrap();
    assert!(sql.contains("CREATE TABLE public.items"), "{sql}");

    // When auth keeps failing, export retries only once (2 total attempts).
    let counter =
        std::env::temp_dir().join(format!("ruum_dbsafe_auth_count_{}.txt", Uuid::now_v7()));
    let script = TempScript::new(
        "auth_once",
        &format!(
            "#!/bin/sh\necho x >> '{}'\necho 'pg_dump: error: FATAL: password authentication failed' >&2\nexit 1\n",
            counter.display()
        ),
    );
    let Some(engine2) = engine_with(|c| c.pg_dump = script.path_str()).await else {
        let _ = std::fs::remove_file(&counter);
        return;
    };
    let err = engine2
        .export(f.db(), ExportFormat::Sql)
        .await
        .expect("start export2")
        .into_bytes()
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Internal(_)), "{err:?}");
    let count = std::fs::read_to_string(&counter)
        .unwrap_or_default()
        .lines()
        .count();
    let _ = std::fs::remove_file(&counter);
    assert_eq!(count, 2, "export must retry authentication exactly once");
}

/// An unread or stalled export stops after `export_idle_timeout` without
/// progress and releases the drain gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_releases_gate_after_idle_timeout_without_progress() {
    let stall = TempScript::new(
        "idle_timeout",
        "#!/bin/sh\nhead -c 262144 /dev/zero | tr '\\0' 'a'\nsleep 30\n",
    );
    let Some(engine) = engine_with(|c| {
        c.pg_dump = stall.path_str();
        c.export_idle_timeout = Duration::from_millis(250);
    })
    .await
    else {
        return;
    };
    let f = Fixture::new(&engine).await;
    let state = engine.resolve(f.db()).await.unwrap();

    // Hold the Export without reading from it.
    let export = engine
        .export(f.db(), ExportFormat::Sql)
        .await
        .expect("start stalled export");
    assert!(state.gate.try_write().is_err());

    let deadline = Instant::now() + Duration::from_secs(4);
    while state.gate.try_write().is_err() {
        assert!(
            Instant::now() < deadline,
            "unread export held the drain gate past its idle timeout"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Reading later reports Timeout rather than a truncated success.
    let err = export.into_bytes().await.unwrap_err();
    assert!(matches!(err, EngineError::Timeout), "{err:?}");
}

/// An export whose `pg_dump` ended does not hold the gate for its reader: the rest of the output is
/// still read whole (card DBSAFE).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_releases_gate_when_pg_dump_ended_before_the_reader() {
    // More pieces than the channel holds, and the rest waits in the pipe.
    let script = TempScript::new(
        "unread_end",
        "#!/bin/sh\nfor i in 1 2 3 4 5 6 7 8; do echo \"-- $i\"; sleep 0.05; done\n",
    );
    let Some(engine) = engine_with(|c| c.pg_dump = script.path_str()).await else {
        return;
    };
    let f = Fixture::new(&engine).await;
    let state = engine.resolve(f.db()).await.unwrap();
    let export = engine.export(f.db(), ExportFormat::Sql).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.gate.try_write().is_err() {
        assert!(Instant::now() < deadline, "the gate waits for the reader");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(export.into_bytes().await.unwrap().len(), 8 * 5);
}
