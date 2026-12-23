//! The shared visit map on Postgres (card REPORT-5, backlog T-325; migration 0046): two
//! [`PgVisitStore`]s on two pools of one database stand for two gateway replicas. They run the
//! conformance suite of `visit_store`, as the gateway's role `ruum_gateway` when the cluster has
//! it (CI: `RUUM_REQUIRE_GATEWAY_ROLE=1`). The table holds no visit, session, trace or record,
//! a payload opens only in its own visit, and the gateway's role reads no table.
//! `#[sqlx::test]`: one database per test (`DATABASE_URL`).

use ruum_core::telemetry::raw_copy::RecordId;
use ruum_core::{NodeId, TenantId};
use ruum_gateway::session::{VisitSite, Visits, random_value};
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::visit_store::{PgVisitStore, SharedVisits, conformance};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn require_role() -> bool {
    std::env::var("RUUM_REQUIRE_GATEWAY_ROLE").is_ok_and(|v| v == "1")
}

/// A second pool of the test database; with `as_gateway`, its connections act as
/// `ruum_gateway`. `None` when the role cannot be used (and it is not required).
async fn pool_of(pool: &PgPool, as_gateway: bool) -> Option<PgPool> {
    if as_gateway {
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
            if as_gateway && let Err(e) = sqlx::query("select 1").execute(&p).await {
                assert!(
                    !require_role(),
                    "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
                );
                return None;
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

fn tokens() -> UserTokenSigner {
    UserTokenSigner::from_seed("https://ruum.localhost", [9u8; 32]).unwrap()
}

/// Two replicas: two pools, two stores, one key.
async fn replicas(pool: &PgPool) -> (PgVisitStore, PgVisitStore, bool) {
    let t = tokens();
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
        PgVisitStore::new(a, &t),
        PgVisitStore::new(b, &t),
        as_gateway,
    )
}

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
async fn two_replicas_share_the_visit_map(pool: PgPool) {
    let (a, b, _) = replicas(&pool).await;
    conformance::all(&a, &b).await;
}

/// A replica's trace and locator reach the other replica; the rows hold hashes and sealed
/// payloads only; a payload moved to another visit does not open there; the gateway's role
/// executes the functions and reads, writes or deletes no row itself; PUBLIC executes none.
#[sqlx::test(migrations = "../../migrations")]
async fn the_shared_map_keeps_no_value_and_the_role_no_table(pool: PgPool) {
    let (a, b, as_gateway) = replicas(&pool).await;
    let t = tokens();
    let (sa, sb) = (
        SharedVisits::new(Arc::new(a), &t),
        SharedVisits::new(Arc::new(b), &t),
    );
    let site = VisitSite {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
    };
    let cookie = random_value();
    let session = "app-session-secret-xyz-0123456789";
    let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    let record = RecordId {
        id: uuid::Uuid::now_v7(),
        time: time::OffsetDateTime::now_utc(),
        trace_id: None,
        available_fields: vec!["order".into()],
    };
    let visits = Visits::default();
    visits.share();
    visits.record(&cookie, Some(session), site, trace.into(), true);
    visits.record_raw(&cookie, Some(session), site, vec![record.clone()], true);
    assert_eq!(sa.flush(&visits).await.unwrap(), 2);
    let (traces, records) = sb.fetch(&cookie, site.tenant).await.unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].trace_id, trace);
    assert_eq!(traces[0].site, site);
    assert_eq!(
        traces[0].session,
        Some(ruum_gateway::core_api::credential_key(session))
    );
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].record, record);

    let system = system_pool(&pool).await;
    let rows: Vec<(uuid::Uuid, Vec<u8>, i16, Vec<u8>)> = sqlx::query_as(
        "select tenant_id, visit, kind, payload from gateway_visit_entries order by seq",
    )
    .fetch_all(&system)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    let cookie_hash = ruum_gateway::core_api::credential_key(&cookie);
    let session_hash = ruum_gateway::core_api::credential_key(session);
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    for (tenant, visit, _, sealed) in &rows {
        assert_eq!(*tenant, site.tenant.0);
        assert_ne!(visit.as_slice(), &cookie_hash[..], "the row key is keyed");
        let text = String::from_utf8_lossy(sealed);
        for value in [
            cookie.as_str(),
            session,
            trace,
            &record.id.to_string(),
            "order",
            &hex(&cookie_hash),
            &hex(&session_hash),
            &site.app.0.to_string(),
        ] {
            assert!(!text.contains(value), "a row holds {value:?}");
        }
    }
    let (owner, hash): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("select visit, trace from gateway_trace_owners")
            .fetch_one(&system)
            .await
            .unwrap();
    assert_eq!(owner, rows[0].1, "the claim names the visit's row key");
    assert_ne!(hash, blake3::hash(trace.as_bytes()).as_bytes());
    // The payloads moved to another visit's row do not open there.
    let other = random_value();
    let probe = Visits::default();
    probe.share();
    probe.record(&other, None, site, format!("{:032x}", 1), true);
    sa.flush(&probe).await.unwrap();
    let other_key: Vec<u8> =
        sqlx::query_scalar("select visit from gateway_visit_entries order by seq desc limit 1")
            .fetch_one(&system)
            .await
            .unwrap();
    sqlx::query("update gateway_visit_entries set visit = $1 where visit = $2")
        .bind(&other_key)
        .bind(&rows[0].1)
        .execute(&system)
        .await
        .unwrap();
    let (t2, r2) = sb.fetch(&other, site.tenant).await.unwrap();
    assert_eq!(t2.len(), 1, "only the probe's own trace opens: {t2:?}");
    assert_eq!(t2[0].trace_id, format!("{:032x}", 1));
    assert!(r2.is_empty());
    // ... nor in another tenant.
    sqlx::query("update gateway_visit_entries set tenant_id = $1")
        .bind(uuid::Uuid::now_v7())
        .execute(&system)
        .await
        .unwrap();
    // Without the system flag and a tenant, nobody reads the rows (forced row-level security).
    let mut tx = pool.begin().await.unwrap();
    let seen: i64 = sqlx::query_scalar("select count(*) from gateway_visit_entries")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        seen, 0,
        "a transaction without a tenant reads the visit map"
    );
    tx.rollback().await.unwrap();
    if as_gateway {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local role ruum_gateway")
            .execute(&mut *tx)
            .await
            .unwrap();
        for sql in [
            "select 1 from gateway_visit_entries limit 1",
            "delete from gateway_visit_entries",
            "select 1 from gateway_trace_owners limit 1",
            "delete from gateway_trace_owners",
            "update gateway_visit_entries set kind = 1",
            "insert into gateway_visit_entries (tenant_id, visit, kind, expires_at, payload) \
             values (gen_random_uuid(), '\\x00', 1, now(), '\\x00')",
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
    for f in [
        "ruum_gateway_visit_put(uuid[], bytea[], smallint[], bytea[], integer, integer, integer)",
        "ruum_gateway_visit_get(uuid, bytea)",
        "ruum_gateway_visit_sweep()",
        "ruum_gateway_trace_claim(uuid[], bytea[], bytea[], bigint[], integer, integer)",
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
    sqlx::query("select * from ruum_gateway_visit_get($1, $2)")
        .bind(site.tenant.0)
        .bind(vec![1u8; 32])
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

/// The put bounds its inputs: at most 512 entries, visits of 32 bytes, kinds 1 and 2, payloads
/// up to 4 KiB, a life up to an hour, arrays of one length.
#[sqlx::test(migrations = "../../migrations")]
async fn the_visit_put_bounds_its_inputs(pool: PgPool) {
    let t = uuid::Uuid::now_v7();
    let put = |n: usize, visit: Vec<u8>, kind: i16, payload: Vec<u8>, ttl: i32| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i32>(
                "select ruum_gateway_visit_put($1, $2, $3, $4, $5, 1000000, 1000000)",
            )
            .bind(vec![t; n])
            .bind(vec![visit; n])
            .bind(vec![kind; n])
            .bind(vec![payload; n])
            .bind(ttl)
            .fetch_one(&pool)
            .await
        }
    };
    let v = vec![1u8; 32];
    let code = |r: Result<i32, sqlx::Error>| match r {
        Err(sqlx::Error::Database(d)) => d.code().map(|c| c.into_owned()),
        other => panic!("refused, not {other:?}"),
    };
    assert_eq!(
        code(put(513, v.clone(), 1, vec![1; 8], 1000).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(0, v.clone(), 1, vec![1; 8], 1000).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(1, vec![1u8; 31], 1, vec![1; 8], 1000).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(1, v.clone(), 3, vec![1; 8], 1000).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(1, v.clone(), 1, vec![1; 4097], 1000).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(1, v.clone(), 1, vec![], 1000).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(1, v.clone(), 1, vec![1; 8], 0).await).as_deref(),
        Some("22023")
    );
    assert_eq!(
        code(put(1, v.clone(), 1, vec![1; 8], 3_600_001).await).as_deref(),
        Some("22023")
    );
    let r = sqlx::query_scalar::<_, i32>(
        "select ruum_gateway_visit_put(array[$1]::uuid[], array[$2, $2]::bytea[], \
         array[1]::smallint[], array['\\x01'::bytea], 1000, 10, 10)",
    )
    .bind(t)
    .bind(vec![2u8; 32])
    .fetch_one(&pool)
    .await;
    assert!(r.is_err(), "mismatched arrays");
    // Kimi review of REPORT-5, finding 2: only under read committed, where each count sees the
    // rows of the writer before (an older snapshot would let the bounds slip).
    for level in ["repeatable read", "serializable"] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "set transaction isolation level {level}"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        let r = sqlx::query_scalar::<_, i32>(
            "select ruum_gateway_visit_put(array[$1]::uuid[], array[$2]::bytea[], \
             array[1]::smallint[], array['\\x01'::bytea], 1000, 10, 10)",
        )
        .bind(t)
        .bind(vec![4u8; 32])
        .fetch_one(&mut *tx)
        .await;
        assert_eq!(code(r).as_deref(), Some("25001"), "{level}");
        tx.rollback().await.unwrap();
    }
    assert_eq!(put(512, v.clone(), 1, vec![1; 8], 1000).await.unwrap(), 512);
    // The visit kept its newest 64 traces only.
    let n: i64 = sqlx::query_scalar("select count(*) from ruum_gateway_visit_get($1, $2)")
        .bind(t)
        .bind(&v)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 64);
}

/// The claim bounds its inputs, and its counts hold under read committed only. The sweep deletes a
/// claim five minutes after the end of its proof.
#[sqlx::test(migrations = "../../migrations")]
async fn the_trace_claim_bounds_its_inputs(pool: PgPool) {
    let claim = |n: usize, trace: usize, visit: usize, end: i64| {
        let pool = pool.clone();
        async move {
            let r = sqlx::query_scalar::<_, Vec<bool>>(
                "select ruum_gateway_trace_claim($1, $2, $3, $4, 1000000, 1000000)",
            )
            .bind(vec![uuid::Uuid::now_v7(); n])
            .bind(vec![vec![1u8; trace]; n])
            .bind(vec![vec![1u8; visit]; n])
            .bind(vec![end; n])
            .fetch_one(&pool)
            .await;
            match r {
                Ok(all) => Ok(all.len()),
                Err(sqlx::Error::Database(d)) => Err(d.code().map(|c| c.into_owned())),
                Err(e) => panic!("refused, not {e:?}"),
            }
        }
    };
    let end = ruum_core::now().unix_timestamp() + 60;
    let bad = Err(Some("22023".to_string()));
    for (n, trace, visit, at) in [
        (0, 32, 32, end),
        (513, 32, 32, end),
        (1, 31, 32, end),
        (1, 32, 33, end),
        (1, 32, 32, -1),
        (1, 32, 32, i64::MAX),
    ] {
        assert_eq!(claim(n, trace, visit, at).await, bad, "{n} {trace} {visit}");
    }
    assert_eq!(claim(512, 32, 32, end).await, Ok(512));
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *tx)
        .await
        .unwrap();
    let r = sqlx::query(
        "select ruum_gateway_trace_claim(array[$1]::uuid[], array[$2]::bytea[], \
         array[$2]::bytea[], array[1]::bigint[], 10, 10)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(vec![2u8; 32])
    .execute(&mut *tx)
    .await;
    let code = r.unwrap_err().into_database_error().unwrap();
    assert_eq!(code.code().as_deref(), Some("25001"));
    tx.rollback().await.unwrap();

    let system = system_pool(&pool).await;
    let left = async || -> i64 {
        sqlx::query_scalar("select count(*) from gateway_trace_owners")
            .fetch_one(&system)
            .await
            .unwrap()
    };
    let (a, _, _) = replicas(&pool).await;
    for (ago, stays) in [("4 minutes", 1), ("6 minutes", 0)] {
        sqlx::query("update gateway_trace_owners set proof_end = now() - $1::interval")
            .bind(ago)
            .execute(&system)
            .await
            .unwrap();
        ruum_gateway::visit_store::VisitStore::sweep(&a)
            .await
            .unwrap();
        assert_eq!(left().await, stays, "{ago}");
    }
}

/// A held lock of the visit map (another writer stuck) fails a flush within a few seconds, and a
/// report's read (no lock) still answers: the flusher never holds the report pool long.
#[sqlx::test(migrations = "../../migrations")]
async fn a_held_lock_fails_the_flush_fast_and_reads_go_on(pool: PgPool) {
    let t = tokens();
    // The visit store's own pool, as `main.rs` makes it (`PgVisitStore::pool`).
    let store_pool = PgVisitStore::pool_options()
        .connect_with(ruum_gateway::reports::PgReportStore::connect_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let shared = SharedVisits::new(Arc::new(PgVisitStore::new(store_pool, &t)), &t);
    let mut holder = pool.acquire().await.unwrap();
    sqlx::query("select pg_advisory_lock(7262401, 4)")
        .execute(&mut *holder)
        .await
        .unwrap();
    let visits = Visits::default();
    visits.share();
    let site = VisitSite {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
    };
    let cookie = random_value();
    visits.record(&cookie, None, site, format!("{:032x}", 5), true);
    let started = Instant::now();
    assert!(shared.flush(&visits).await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    let started = Instant::now();
    let (traces, _) = shared.fetch(&cookie, site.tenant).await.unwrap();
    assert!(traces.is_empty());
    assert!(started.elapsed() < Duration::from_secs(1));
    sqlx::query("select pg_advisory_unlock(7262401, 4)")
        .execute(&mut *holder)
        .await
        .unwrap();
    visits.record(&cookie, None, site, format!("{:032x}", 6), true);
    assert_eq!(shared.flush(&visits).await.unwrap(), 1);
}

/// The visit store has a pool of its own (Kimi's final re-check of run 39): while its one
/// connection is busy (a slow flush, the sweep, a burst of report reads), its reads and flushes
/// fail within the pool's wait, and every connection of the report state's pool stays free, so
/// the admissions, codes and sessions of other tenants never wait for the visit map.
#[sqlx::test(migrations = "../../migrations")]
async fn the_visit_store_never_takes_the_report_state_connections(pool: PgPool) {
    use ruum_gateway::reports::PgReportStore;
    use ruum_gateway::reports::store::REPORT_POOL_SIZE;
    use ruum_gateway::visit_store::{VISIT_POOL_SIZE, VISIT_POOL_WAIT};
    let t = tokens();
    let base = (*pool.connect_options()).clone();
    let report_pool = PgReportStore::pool_options()
        .connect_lazy_with(PgReportStore::connect_options(base.clone()));
    let visit_pool =
        PgVisitStore::pool_options().connect_lazy_with(PgReportStore::connect_options(base));
    assert_eq!(visit_pool.options().get_max_connections(), VISIT_POOL_SIZE);
    assert_eq!(VISIT_POOL_SIZE, 1);
    let shared = SharedVisits::new(Arc::new(PgVisitStore::new(visit_pool.clone(), &t)), &t);
    let visits = Visits::default();
    visits.share();
    let site = VisitSite {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
    };
    let cookie = random_value();
    // Positive control: with its connection free the visit store works.
    visits.record(&cookie, None, site, format!("{:032x}", 7), true);
    assert_eq!(shared.flush(&visits).await.unwrap(), 1);
    assert_eq!(shared.fetch(&cookie, site.tenant).await.unwrap().0.len(), 1);
    // The visit store's only connection is busy.
    let busy = visit_pool.acquire().await.unwrap();
    let started = Instant::now();
    assert!(shared.fetch(&cookie, site.tenant).await.is_err());
    visits.record(&cookie, None, site, format!("{:032x}", 8), true);
    assert!(shared.flush(&visits).await.is_err());
    let waited = started.elapsed();
    assert!(
        waited >= VISIT_POOL_WAIT && waited < VISIT_POOL_WAIT * 2 + Duration::from_secs(2),
        "{waited:?}"
    );
    // Meanwhile every connection of the report state's pool is free.
    let mut held = Vec::new();
    for _ in 0..REPORT_POOL_SIZE {
        let c = tokio::time::timeout(Duration::from_secs(1), report_pool.acquire())
            .await
            .expect("a report state connection while the visit store is busy")
            .unwrap();
        held.push(c);
    }
    assert_eq!(held.len(), REPORT_POOL_SIZE as usize);
    drop(held);
    drop(busy);
    assert_eq!(shared.fetch(&cookie, site.tenant).await.unwrap().0.len(), 1);
}
