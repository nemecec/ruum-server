//! The shared report store on Postgres (card GW-SHARED, backlog T-235; migration 0045): two
//! [`PgReportStore`]s on two pools of one database stand for two gateway replicas. They run the
//! conformance suite of `reports::store`, as the gateway's role `ruum_gateway` when the cluster
//! has it (CI: `RUUM_REQUIRE_GATEWAY_ROLE=1`). The table holds no code, cookie, secret or visit,
//! and the gateway's role reads no table. `#[sqlx::test]`: one database per test
//! (`DATABASE_URL`).

use ruum_core::TenantId;
use ruum_gateway::host::{AppHost, HostLookup, PgHostLookup};
use ruum_gateway::reports::store::{REPORT_POOL_SIZE, conformance};
use ruum_gateway::reports::{AdmitOutcome, Kind, PgReportStore, ReportStore};
use ruum_gateway::token::UserTokenSigner;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use std::time::{Duration, Instant};

fn require_role() -> bool {
    std::env::var("RUUM_REQUIRE_GATEWAY_ROLE").is_ok_and(|v| v == "1")
}

/// A second pool of the test database; with `as_gateway`, its connections act as
/// `ruum_gateway`. `None` when the role cannot be used (and it is not required).
async fn pool_of(pool: &PgPool, as_gateway: bool) -> Option<PgPool> {
    if as_gateway {
        // A quick probe: can this test role act as the gateway's role at all?
        let mut tx = pool.begin().await.unwrap();
        let probe = sqlx::query("set local role ruum_gateway")
            .execute(&mut *tx)
            .await;
        tx.rollback().await.unwrap();
        if let Err(e) = probe {
            assert!(
                !require_role(),
                "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
            );
            return None;
        }
    }
    let options = PgPoolOptions::new().max_connections(4);
    let options = if as_gateway {
        options.after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("set role ruum_gateway").execute(conn).await?;
                Ok(())
            })
        })
    } else {
        options
    };
    match options
        .connect_with((*pool.connect_options()).clone())
        .await
    {
        Ok(p) => {
            if as_gateway {
                // The first connection is made here: a role that cannot be used fails now.
                if let Err(e) = sqlx::query("select 1").execute(&p).await {
                    assert!(
                        !require_role(),
                        "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
                    );
                    return None;
                }
            }
            Some(p)
        }
        Err(e) => {
            assert!(
                !require_role(),
                "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
            );
            None
        }
    }
}

/// Two replicas: two pools, two stores, one key (the same user-token key file).
async fn replicas(pool: &PgPool) -> (PgReportStore, PgReportStore, bool) {
    let tokens = UserTokenSigner::from_seed("https://ruum.localhost", [9u8; 32]).unwrap();
    let (a, b, as_gateway) = match (pool_of(pool, true).await, pool_of(pool, true).await) {
        (Some(a), Some(b)) => (a, b, true),
        _ => {
            println!(
                "the role ruum_gateway is not usable on this cluster; the stores use the test role"
            );
            (
                pool_of(pool, false).await.unwrap(),
                pool_of(pool, false).await.unwrap(),
                false,
            )
        }
    };
    (
        PgReportStore::new(a, &tokens),
        PgReportStore::new(b, &tokens),
        as_gateway,
    )
}

/// A pool that reads across row-level security (the owner with the system flag).
async fn system_pool(pool: &PgPool) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("select set_config('ruum.system', 'on', false)")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn two_replicas_share_the_report_state(pool: PgPool) {
    let (a, b, _) = replicas(&pool).await;
    conformance::all(&a, &b).await;
}

/// The rows hold hashes and sealed payloads only; a payload moved to another row does not open;
/// the gateway's role executes the functions and reads, writes or deletes no row itself.
#[sqlx::test(migrations = "../../migrations")]
async fn the_store_keeps_no_value_and_the_role_no_table(pool: PgPool) {
    let (a, b, as_gateway) = replicas(&pool).await;
    let t = TenantId::new();
    let code = "the-code-value-never-stored";
    let key = ruum_gateway::core_api::credential_key(code);
    let payload = "{\"session\":\"app-session-secret-xyz\",\"visit\":\"visit-cookie-abc\"}";
    assert!(
        a.put(
            Kind::Code,
            key,
            t,
            payload.into(),
            Duration::from_secs(60),
            100,
            10
        )
        .await
        .unwrap()
    );
    let system = system_pool(&pool).await;
    let rows: Vec<(Vec<u8>, String, uuid::Uuid, Vec<u8>)> =
        sqlx::query_as("select key, kind, tenant_id, payload from gateway_report_pending")
            .fetch_all(&system)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    let (k, kind, tenant, sealed) = &rows[0];
    assert_eq!(k.as_slice(), &key[..], "the key is the hash of the code");
    assert_eq!(kind, "code");
    assert_eq!(*tenant, t.0);
    let text = String::from_utf8_lossy(sealed);
    for value in [
        code,
        "app-session-secret-xyz",
        "visit-cookie-abc",
        "session",
    ] {
        assert!(!text.contains(value), "the row holds {value:?}");
    }
    // The payload of the row moved to another key does not open there.
    let other = ruum_gateway::core_api::credential_key("another-code");
    sqlx::query("update gateway_report_pending set key = $1 where key = $2")
        .bind(&other[..])
        .bind(&key[..])
        .execute(&system)
        .await
        .unwrap();
    assert_eq!(b.take_code(other).await.unwrap(), None);
    // Without the system flag and a tenant, nobody reads the rows (forced row-level security).
    a.put(
        Kind::Session,
        key,
        t,
        payload.into(),
        Duration::from_secs(60),
        100,
        10,
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let seen: i64 = sqlx::query_scalar("select count(*) from gateway_report_pending")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(seen, 0, "a transaction without a tenant reads report state");
    tx.rollback().await.unwrap();
    // As the gateway's role: no table of the report state (or any other) to read or write.
    if as_gateway {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local role ruum_gateway")
            .execute(&mut *tx)
            .await
            .unwrap();
        for sql in [
            "select 1 from gateway_report_pending limit 1",
            "select 1 from gateway_report_windows limit 1",
            "delete from gateway_report_pending",
            "update gateway_report_windows set count = 0",
            "insert into gateway_report_windows (tenant_id, kind, bucket, map, window_start, count) \
             values (gen_random_uuid(), 1, '\\x00', 0, now(), 0)",
            "select 1 from tenants limit 1",
        ] {
            sqlx::query("savepoint t").execute(&mut *tx).await.unwrap();
            let r = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
                .execute(&mut *tx)
                .await;
            assert!(r.is_err(), "the gateway's role ran: {sql}");
            sqlx::query("rollback to savepoint t")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.rollback().await.unwrap();
    }
    // PUBLIC may execute none of the functions.
    for f in [
        "ruum_gateway_report_put(text, bytea, uuid, bytea, integer, integer, integer)",
        "ruum_gateway_report_take(bytea)",
        "ruum_gateway_report_session(bytea)",
        "ruum_gateway_report_preview(bytea, integer)",
        "ruum_gateway_report_claim(bytea)",
        "ruum_gateway_report_release(bytea)",
        "ruum_gateway_report_end(bytea)",
        "ruum_gateway_report_admit(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer)",
        "ruum_gateway_report_admit_v2(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer)",
        "ruum_gateway_report_sweep(integer)",
    ] {
        let public: bool =
            sqlx::query_scalar("select has_function_privilege('public', $1, 'execute')")
                .bind(f)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!public, "PUBLIC may execute {f}");
    }
    // The functions put the caller's system flag back.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select ruum_gateway_report_session($1)")
        .bind(&key[..])
        .execute(&mut *tx)
        .await
        .unwrap();
    let flag: Option<String> = sqlx::query_scalar("select current_setting('ruum.system', true)")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_ne!(flag.as_deref(), Some("on"));
    tx.rollback().await.unwrap();
}

/// The functions bound their inputs: a caller cannot ask for more than 100,000 entries of a
/// kind, a life over an hour, a payload over 4 KiB or a bucket that is not a hash.
#[sqlx::test(migrations = "../../migrations")]
async fn the_functions_bound_their_inputs(pool: PgPool) {
    let t = uuid::Uuid::now_v7();
    let key = vec![1u8; 32];
    let put = |payload: Vec<u8>, ttl: i32, key: Vec<u8>| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, bool>(
                "select ruum_gateway_report_put('code', $1, $2, $3, $4, 1000000, 1000000)",
            )
            .bind(key)
            .bind(t)
            .bind(payload)
            .bind(ttl)
            .fetch_one(&pool)
            .await
        }
    };
    assert!(put(vec![1; 10], 3_600_001, key.clone()).await.is_err());
    assert!(put(vec![1; 4097], 1000, key.clone()).await.is_err());
    assert!(put(vec![1; 10], 1000, vec![1u8; 31]).await.is_err());
    assert!(put(vec![1; 10], 0, key.clone()).await.is_err());
    assert!(put(vec![1; 10], 1000, key.clone()).await.unwrap());
    let admit = |buckets: Vec<Vec<u8>>, window: i32| {
        let pool = pool.clone();
        async move {
            let n = buckets.len();
            sqlx::query_scalar::<_, bool>(
                "select ruum_gateway_report_admit($1, $2, $3, $4, $5, $6, 1000000, 1000000)",
            )
            .bind(t)
            .bind(vec![1i16; n])
            .bind(buckets)
            .bind(vec![5i32; n])
            .bind(vec![1i16; n])
            .bind(window)
            .fetch_one(&pool)
            .await
        }
    };
    assert!(admit(vec![vec![2u8; 16]], 1000).await.is_err());
    assert!(admit(vec![vec![2u8; 32]; 9], 1000).await.is_err());
    assert!(admit(vec![vec![2u8; 32]], 0).await.is_err());
    // No window over an hour (the sweep keeps none longer; review of GW-SHARED, note 4).
    assert!(admit(vec![vec![2u8; 32]], 3_600_001).await.is_err());
    // One bucket once per request.
    assert!(admit(vec![vec![2u8; 32]; 2], 1000).await.is_err());
    assert!(admit(vec![vec![2u8; 32]], 1000).await.unwrap());
    // Mismatched arrays are refused.
    let r = sqlx::query_scalar::<_, bool>(
        "select ruum_gateway_report_admit($1, array[1, 2]::smallint[], array[$2]::bytea[], \
         array[5]::int[], array[0]::smallint[], 1000, 10, 10)",
    )
    .bind(t)
    .bind(vec![3u8; 32])
    .fetch_one(&pool)
    .await;
    assert!(r.is_err());
}

/// Review of GW-SHARED, finding 1: a report waits at most a few seconds for the advisory lock
/// of its map or for a connection of the store's own pool, so a flood of handoffs fails fast
/// (the visitor gets `503`) and never holds the connections of the host lookups, which are in
/// another pool. The functions that take the locks set their own `lock_timeout`, so they end
/// even on a connection without the store's settings.
#[sqlx::test(migrations = "../../migrations")]
async fn a_held_lock_fails_reports_fast_and_leaves_the_lookups_alone(pool: PgPool) {
    let tokens = UserTokenSigner::from_seed("https://ruum.localhost", [9u8; 32]).unwrap();
    let report_pool = PgReportStore::pool_options()
        .connect_with(PgReportStore::connect_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let store = std::sync::Arc::new(PgReportStore::new(report_pool, &tokens));
    let lookups = PgHostLookup::new(pool.clone());
    let t = TenantId::new();
    let window = Duration::from_secs(60);
    let key = |i: u32| ruum_gateway::core_api::credential_key(&format!("flood-{i}"));
    // Another session holds the lock of the windows and of the codes (a stuck writer).
    let mut holder = pool.acquire().await.unwrap();
    sqlx::query("select pg_advisory_lock(7262401, 3), pg_advisory_lock(7262401, 1)")
        .execute(&mut *holder)
        .await
        .unwrap();
    // A flood of three times the store's pool at once.
    let started = Instant::now();
    let flood: Vec<_> = (0..3 * ruum_gateway::reports::store::REPORT_POOL_SIZE)
        .map(|i| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .admit(t, &[], Some((1u8, key(i), 5)), window, 100, 100)
                    .await
            })
        })
        .collect();
    // Meanwhile the lookups answer at once from their own pool.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let lookup_started = Instant::now();
    let found = lookups
        .lookup(&AppHost {
            tenant_slug: "nobody".into(),
            app_slug: "nothing".into(),
            short_id: None,
        })
        .await
        .unwrap();
    assert!(found.is_none());
    assert!(
        lookup_started.elapsed() < Duration::from_secs(1),
        "a host lookup waited {:?} during a report flood",
        lookup_started.elapsed()
    );
    for f in flood {
        let r = tokio::time::timeout(Duration::from_secs(10), f).await;
        assert!(
            matches!(r, Ok(Ok(Err(_)))),
            "a report passed or waited out a held lock"
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "the flood held the store for {:?}",
        started.elapsed()
    );
    // The function's own lock_timeout: a pool without the store's settings ends too.
    let plain = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let plain = PgReportStore::new(plain, &tokens);
    let started = Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        plain.put(
            Kind::Code,
            key(1000),
            t,
            "p".into(),
            Duration::from_secs(60),
            100,
            10,
        ),
    )
    .await;
    assert!(
        matches!(r, Ok(Err(_))),
        "a put passed or waited out a held lock"
    );
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        plain.admit(t, &[], Some((1u8, key(1001), 5)), window, 100, 100),
    )
    .await;
    assert!(
        matches!(r, Ok(Err(_))),
        "an admit passed or waited out a held lock"
    );
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "the functions waited {:?} for their locks",
        started.elapsed()
    );
    // Released: reports work again.
    sqlx::query("select pg_advisory_unlock_all()")
        .execute(&mut *holder)
        .await
        .unwrap();
    assert!(
        store
            .admit(t, &[], Some((1u8, key(0), 5)), window, 100, 100)
            .await
            .unwrap()
    );
    assert!(
        plain
            .put(
                Kind::Code,
                key(1000),
                t,
                "p".into(),
                Duration::from_secs(60),
                100,
                10
            )
            .await
            .unwrap()
    );
}

/// Backlog T-340: `ruum_gateway_report_put`, `ruum_gateway_report_admit` and
/// `ruum_gateway_report_admit_v2` refuse transactions whose isolation level is not `read committed`
/// (SQLSTATE `25001`), because under repeatable read or serializable their counts before writes
/// see a snapshot older than the advisory lock.
#[sqlx::test(migrations = "../../migrations")]
async fn report_put_and_admit_refuse_non_read_committed(pool: PgPool) {
    let t = uuid::Uuid::now_v7();
    let k = vec![7u8; 32];
    let sqlstate = |err: sqlx::Error| match err {
        sqlx::Error::Database(d) => d.code().map(|c| c.into_owned()),
        other => panic!("expected database error, got {other:?}"),
    };
    for level in ["repeatable read", "serializable"] {
        // ruum_gateway_report_put
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "set transaction isolation level {level}"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        let r = sqlx::query_scalar::<_, bool>(
            "select ruum_gateway_report_put('code', $1, $2, $3, 1000, 100, 10)",
        )
        .bind(&k)
        .bind(t)
        .bind(vec![1u8; 8])
        .fetch_one(&mut *tx)
        .await;
        assert_eq!(
            sqlstate(r.unwrap_err()).as_deref(),
            Some("25001"),
            "put {level}"
        );
        tx.rollback().await.unwrap();

        // ruum_gateway_report_admit
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "set transaction isolation level {level}"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        let r = sqlx::query_scalar::<_, bool>(
            "select ruum_gateway_report_admit($1, array[1]::smallint[], array[$2]::bytea[], \
             array[5]::int[], array[1]::smallint[], 1000, 100, 10)",
        )
        .bind(t)
        .bind(&k)
        .fetch_one(&mut *tx)
        .await;
        assert_eq!(
            sqlstate(r.unwrap_err()).as_deref(),
            Some("25001"),
            "admit {level}"
        );
        tx.rollback().await.unwrap();

        // ruum_gateway_report_admit_v2
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "set transaction isolation level {level}"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        let r = sqlx::query_as::<_, (bool, Option<i16>, Option<Vec<u8>>, Option<i32>)>(
            "select admitted, full_kind, full_bucket, full_until_ms \
             from ruum_gateway_report_admit_v2($1, array[1]::smallint[], array[$2]::bytea[], \
             array[5]::int[], array[1]::smallint[], 1000, 100, 10)",
        )
        .bind(t)
        .bind(&k)
        .fetch_one(&mut *tx)
        .await;
        assert_eq!(
            sqlstate(r.unwrap_err()).as_deref(),
            Some("25001"),
            "admit_v2 {level}"
        );
        tx.rollback().await.unwrap();
    }
}

/// Backlog T-344: `ruum_gateway_report_admit_v2` (and `_admit`) check live buckets for room
/// BEFORE taking the global advisory lock `pg_advisory_xact_lock(7262401, 3)`. So while another
/// session holds that lock, a request whose bucket is already full is refused immediately with
/// the full bucket and its remaining window time, while a request with room still waits for the
/// lock (positive control).
#[sqlx::test(migrations = "../../migrations")]
async fn a_full_bucket_refuses_without_waiting_for_the_global_lock(pool: PgPool) {
    let tokens = UserTokenSigner::from_seed("https://ruum.localhost", [9u8; 32]).unwrap();
    let report_pool = PgReportStore::pool_options()
        .connect_with(PgReportStore::connect_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let store = PgReportStore::new(report_pool, &tokens);
    let t = TenantId::new();
    let window = Duration::from_secs(60);
    let full_key = ruum_gateway::core_api::credential_key("t344-full");
    let open_key = ruum_gateway::core_api::credential_key("t344-open");

    // Fill `full_key` up to its limit of 2.
    assert_eq!(
        store
            .admit_checked(t, &[], &[(7, full_key, 2)], window, 100, 100)
            .await
            .unwrap(),
        AdmitOutcome::Admitted
    );
    assert_eq!(
        store
            .admit_checked(t, &[], &[(7, full_key, 2)], window, 100, 100)
            .await
            .unwrap(),
        AdmitOutcome::Admitted
    );

    // Hold the global advisory lock on another session.
    let mut holder = pool.acquire().await.unwrap();
    sqlx::query("select pg_advisory_lock(7262401, 3)")
        .execute(&mut *holder)
        .await
        .unwrap();

    // Refused via the lock-free pre-check: fast, returns the full bucket and remaining window.
    let started = Instant::now();
    let outcome = store
        .admit_checked(t, &[], &[(7, full_key, 2)], window, 100, 100)
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "full bucket waited for the global lock: {:?}",
        started.elapsed()
    );
    match outcome {
        AdmitOutcome::Refused(Some(fb)) => {
            assert_eq!(fb.kind, 7);
            assert_eq!(fb.bucket, full_key);
            assert!(fb.until > Duration::ZERO && fb.until <= window);
        }
        other => panic!("expected Refused(Some(full)), got {other:?}"),
    }

    // Legacy boolean wrapper also refuses lock-free.
    let started = Instant::now();
    let legacy: bool = sqlx::query_scalar(
        "select ruum_gateway_report_admit($1, array[7]::smallint[], array[$2]::bytea[], \
         array[2]::int[], array[1]::smallint[], 60000, 100, 100)",
    )
    .bind(t.0)
    .bind(&full_key[..])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!legacy);
    assert!(started.elapsed() < Duration::from_secs(1));

    // Positive control: a bucket with room still needs the lock and times out while held.
    let r = store
        .admit_checked(t, &[], &[(7, open_key, 2)], window, 100, 100)
        .await;
    assert!(r.is_err(), "open bucket bypassed the global lock: {r:?}");

    sqlx::query("select pg_advisory_unlock(7262401, 3)")
        .execute(&mut *holder)
        .await
        .unwrap();
    assert_eq!(
        store
            .admit_checked(t, &[], &[(7, open_key, 2)], window, 100, 100)
            .await
            .unwrap(),
        AdmitOutcome::Admitted
    );
}

/// Backlog T-344: "full" ends with the window. The time that the store gives is never past the
/// window's end (so a replica that keeps "full" for that time refuses nobody after it), and after
/// the end the check before the lock lets the visitor in, also when the old row is still there.
#[sqlx::test(migrations = "../../migrations")]
async fn a_full_bucket_has_room_again_when_its_window_ends(pool: PgPool) {
    let tokens = UserTokenSigner::from_seed("https://ruum.localhost", [9u8; 32]).unwrap();
    let store = PgReportStore::new(pool.clone(), &tokens);
    let t = TenantId::new();
    // Not a whole number of seconds: a time rounded up to one would be past the end.
    let window = Duration::from_millis(1400);
    let bucket = [(
        7,
        ruum_gateway::core_api::credential_key("t344-window"),
        1u32,
    )];
    let admit = async || {
        store
            .admit_checked(t, &[], &bucket, window, 100, 100)
            .await
            .unwrap()
    };
    assert_eq!(admit().await, AdmitOutcome::Admitted);
    let started_by = Instant::now();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let asked = Instant::now();
    let AdmitOutcome::Refused(Some(full)) = admit().await else {
        panic!("the bucket is full");
    };
    assert!(full.until > Duration::ZERO);
    assert!(
        full.until <= window - (asked - started_by),
        "{:?} is past the end of the window",
        full.until
    );
    tokio::time::sleep_until((started_by + window + Duration::from_millis(20)).into()).await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("select count(*) from gateway_report_windows")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(rows, 1, "the old row is still there");
    assert_eq!(admit().await, AdmitOutcome::Admitted);
}

/// The store has all its connections before it needs them, with the pool that `main.rs` takes (the
/// only way to one from the address of a database): while a flood keeps the gateway busy, a new one can take longer than the store waits.
#[sqlx::test(migrations = "../../migrations")]
async fn the_report_store_opens_all_its_connections_at_the_start(pool: PgPool) {
    use sqlx::ConnectOptions;
    let url = pool.connect_options().to_url_lossy();
    let report_pool = PgReportStore::pool(url.as_str()).await.unwrap();
    assert_eq!(
        report_pool.options().get_min_connections(),
        REPORT_POOL_SIZE
    );
    // `pool` waits 2 s at most; on a busy machine the rest comes after that. Nothing here asks the
    // pool for a connection.
    for _ in 0..300 {
        if report_pool.size() == REPORT_POOL_SIZE {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(report_pool.size(), REPORT_POOL_SIZE);
}
