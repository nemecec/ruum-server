//! Conformance suite for [`GatewayInvalidationStore`] (in-memory and Postgres) plus
//! Postgres-specific tests for out-of-order commits (Rule 2), RLS and function rights (Rule 8),
//! batch sweeping (Rule 7), and `LISTEN`/`NOTIFY`.

use super::memory::MemoryGatewayInvalidations;
use super::postgres::{PgGatewayInvalidations, record_in, spawn_listener};
use super::{GatewayInvalidationStore, InvalidationKind, NewInvalidation};
use crate::ids::{NodeId, TenantId};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

#[tokio::test]
async fn memory_out_of_order_commits_never_skip_smaller_seq() {
    let store = MemoryGatewayInvalidations::new();
    let t1 = TenantId::new();
    let t2 = TenantId::new();
    let app1 = NodeId::new();
    let app2 = NodeId::new();

    let cursor0 = store.latest_cursor().await.unwrap();

    // T1 starts first and gets seq = 1, but stays open.
    let tx1 = store.begin_tx();
    let seq1 = store.record_in_tx(tx1, NewInvalidation::app_changed(t1, app1));

    // T2 starts second, gets seq = 2, and commits first!
    let tx2 = store.begin_tx();
    let seq2 = store.record_in_tx(tx2, NewInvalidation::app_changed(t2, app2));
    assert!(seq1 < seq2);
    store.commit_tx(tx2);

    // Reader polls while T1 is still open: MUST immediately see seq2 without waiting for T1.
    let p1 = store.read_after(&cursor0, 512).await.unwrap();
    assert!(!p1.resync);
    assert_eq!(p1.items.len(), 1);
    assert_eq!(p1.items[0].seq, seq2);
    assert_eq!(p1.items[0].app_id, Some(app2));

    // Polling again while T1 is still open returns empty (no duplicate delivery / busy-loop).
    let p_idle = store.read_after(&p1.cursor, 512).await.unwrap();
    assert!(!p_idle.resync);
    assert!(p_idle.items.is_empty());

    // Now T1 commits with the smaller seq1!
    store.commit_tx(tx1);

    // Reader polls from p_idle.cursor: MUST see seq1!
    let p2 = store.read_after(&p_idle.cursor, 512).await.unwrap();
    assert!(!p2.resync);
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.items[0].seq, seq1);
    assert_eq!(p2.items[0].app_id, Some(app1));

    // Polling again returns empty.
    let p3 = store.read_after(&p2.cursor, 512).await.unwrap();
    assert!(p3.items.is_empty());
}

#[tokio::test]
async fn memory_pagination_and_sweep_resync() {
    let store = MemoryGatewayInvalidations::new();
    let tenant = TenantId::new();
    let app = NodeId::new();
    let c0 = store.latest_cursor().await.unwrap();

    // Single transaction writes 5 rows -> paginate with limit = 2.
    let tx = store.begin_tx();
    for _ in 0..5 {
        store.record_in_tx(
            tx,
            NewInvalidation::partner_key_revoked(tenant, Some(app), Uuid::now_v7()),
        );
    }
    store.commit_tx(tx);

    let mut cur = c0.clone();
    let mut seen = Vec::new();
    loop {
        let page = store.read_after(&cur, 2).await.unwrap();
        assert!(!page.resync);
        seen.extend(page.items.iter().map(|i| i.seq));
        cur = page.cursor;
        if !page.has_more {
            break;
        }
    }
    assert_eq!(seen.len(), 5);

    // Sweep in small batches (2 at a time) with cutoff in the future.
    let future = crate::now() + time::Duration::seconds(60);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 2);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 2);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 1);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 0);

    // Old cursor from before swept rows must trigger resync: true.
    let resync = store.read_after(&c0, 512).await.unwrap();
    assert!(resync.resync);
    assert!(resync.items.is_empty());
    assert_eq!(store.resync_count(), 1);

    // Cursor taken after all 5 rows were already read does NOT trigger a spurious resync.
    let ok = store.read_after(&cur, 512).await.unwrap();
    assert!(!ok.resync);
    assert!(ok.items.is_empty());
}

/// Rule 2 (Postgres): two real Postgres transactions allocate `seq1 < seq2` and commit in the
/// reverse order (`T2` first, then `T1`). A reader polling between commits gets `seq2` immediately
/// and MUST NOT miss `seq1` when `T1` commits later.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_out_of_order_commits_never_skip_smaller_seq(pool: PgPool) {
    let store = PgGatewayInvalidations::new(pool.clone());
    let t1 = TenantId::new();
    let t2 = TenantId::new();
    let app1 = NodeId::new();
    let app2 = NodeId::new();
    let key1 = Uuid::now_v7();
    let key2 = Uuid::now_v7();

    let cursor0 = store.latest_cursor().await.unwrap();

    // Transaction 1 allocates the smaller identity `seq`, stays uncommitted.
    let mut tx1 = crate::journal::postgres::begin_tenant(&pool, t1)
        .await
        .unwrap();
    record_in(
        &mut tx1,
        &NewInvalidation::partner_key_revoked(t1, Some(app1), key1),
    )
    .await
    .unwrap();

    // Transaction 2 allocates a larger identity `seq` and commits first.
    let mut tx2 = crate::journal::postgres::begin_tenant(&pool, t2)
        .await
        .unwrap();
    record_in(
        &mut tx2,
        &NewInvalidation::partner_key_revoked(t2, Some(app2), key2),
    )
    .await
    .unwrap();
    tx2.commit().await.unwrap();

    // Reader polls while tx1 is still open: receives tx2 immediately (no head-of-line block).
    let p1 = store.read_after(&cursor0, 512).await.unwrap();
    assert!(!p1.resync);
    assert_eq!(p1.items.len(), 1);
    assert_eq!(p1.items[0].target_id, Some(key2));
    let seq2 = p1.items[0].seq;

    // A second poll while tx1 is still open must return nothing (no duplicate / busy-loop).
    let p_idle = store.read_after(&p1.cursor, 512).await.unwrap();
    assert!(!p_idle.resync);
    assert!(p_idle.items.is_empty());

    // Now tx1 commits with its smaller identity seq.
    tx1.commit().await.unwrap();

    // Reader polls from p_idle.cursor: MUST receive tx1's row with seq1 < seq2!
    let p2 = store.read_after(&p_idle.cursor, 512).await.unwrap();
    assert!(!p2.resync);
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.items[0].target_id, Some(key1));
    assert!(
        p2.items[0].seq < seq2,
        "expected out-of-order commit with seq1 ({}) < seq2 ({})",
        p2.items[0].seq,
        seq2
    );

    // No further duplicates.
    let p3 = store.read_after(&p2.cursor, 512).await.unwrap();
    assert!(p3.items.is_empty());
}

/// Rule 7 & Rule 8 (Postgres): sweep deletes in small batches, advances watermark for resync,
/// RLS isolates tenants, `PUBLIC` cannot execute the functions, and `ruum.system` is restored.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_rls_rights_and_batch_sweep(pool: PgPool) {
    let store = PgGatewayInvalidations::new(pool.clone());
    let t1 = TenantId::new();
    let app1 = NodeId::new();
    let c0 = store.latest_cursor().await.unwrap();

    let mut tx = crate::journal::postgres::begin_tenant(&pool, t1)
        .await
        .unwrap();
    for _ in 0..5 {
        record_in(&mut tx, &NewInvalidation::app_changed(t1, app1))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    // RLS: a transaction without tenant_id or ruum.system sees 0 rows.
    let mut rls_tx = pool.begin().await.unwrap();
    let visible: i64 = sqlx::query_scalar("select count(*) from gateway_invalidations")
        .fetch_one(&mut *rls_tx)
        .await
        .unwrap();
    assert_eq!(visible, 0);
    rls_tx.rollback().await.unwrap();

    // PUBLIC may execute none of the three functions, and ruum_gateway may execute none either.
    for f in [
        "ruum_gateway_invalidations_head()",
        "ruum_gateway_invalidations_after(text, text, bigint, integer)",
        "ruum_gateway_invalidations_sweep(timestamptz, integer)",
    ] {
        let public: bool =
            sqlx::query_scalar("select has_function_privilege('public', $1, 'execute')")
                .bind(f)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!public, "PUBLIC may execute {f}");
        let gw_exists: bool =
            sqlx::query_scalar("select exists (select 1 from pg_roles where rolname = 'ruum_gateway')")
                .fetch_one(&pool)
                .await
                .unwrap();
        if gw_exists {
            let gw: bool =
                sqlx::query_scalar("select has_function_privilege('ruum_gateway', $1, 'execute')")
                    .bind(f)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!(!gw, "ruum_gateway must not execute {f}");
        }
    }

    // Functions restore ruum.system to the caller's previous value.
    let mut check_tx = pool.begin().await.unwrap();
    sqlx::query("select * from ruum_gateway_invalidations_head()")
        .fetch_one(&mut *check_tx)
        .await
        .unwrap();
    let flag: Option<String> = sqlx::query_scalar("select current_setting('ruum.system', true)")
        .fetch_one(&mut *check_tx)
        .await
        .unwrap();
    assert_ne!(flag.as_deref(), Some("on"));
    check_tx.rollback().await.unwrap();

    // Pagination inside one transaction (5 rows, page size 2).
    let mut cur = c0.clone();
    let mut count = 0usize;
    loop {
        let p = store.read_after(&cur, 2).await.unwrap();
        assert!(!p.resync);
        count += p.items.len();
        cur = p.cursor;
        if !p.has_more {
            break;
        }
    }
    assert_eq!(count, 5);

    // Batch sweep deletes 2, 2, 1, 0 and triggers resync for c0 (but not for cur).
    let future = crate::now() + time::Duration::seconds(60);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 2);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 2);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 1);
    assert_eq!(store.sweep(future, 2).await.unwrap(), 0);

    let r_old = store.read_after(&c0, 512).await.unwrap();
    assert!(r_old.resync);
    assert_eq!(store.resync_count(), 1);

    let r_cur = store.read_after(&cur, 512).await.unwrap();
    assert!(!r_cur.resync);
    assert!(r_cur.items.is_empty());
}

/// Postgres `LISTEN`/`NOTIFY`: committing a row wakes a subscriber within a second.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_notify_wakes_subscriber_on_commit(pool: PgPool) {
    let store = PgGatewayInvalidations::new(pool.clone());
    let mut rx = store.subscribe();
    let handle = spawn_listener(pool.clone(), store.notifier());
    // Wait for the initial connect wakeup so the listener is subscribed to LISTEN.
    let _ = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;

    let tenant = TenantId::new();
    let mut tx = crate::journal::postgres::begin_tenant(&pool, tenant)
        .await
        .unwrap();
    record_in(
        &mut tx,
        &NewInvalidation::domain_changed(tenant, None, Some("Plants.Example.EE.")),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("NOTIFY should wake subscriber quickly")
        .expect("broadcast channel open");
    handle.abort();

    let c = store.latest_cursor().await.unwrap();
    assert!(!c.is_empty());
    assert_eq!(InvalidationKind::DomainChanged.as_str(), "domain_changed");
}
