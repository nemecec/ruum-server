use super::*;
use crate::actor::{Actor, Context};
use crate::ids::{NodeId, UserId};
use crate::journal::{EventType, Journal, NewEntry, postgres};
use serde_json::json;

/// `sql` as the system, with one ID and one time.
async fn exec(pool: &PgPool, sql: &'static str, id: Uuid, at: OffsetDateTime) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql)
        .bind(id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn number(pool: &PgPool, sql: &'static str, id: Uuid) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
}

/// A space with one row of each kind at each age (days).
async fn space(pool: &PgPool, now: OffsetDateTime, ages: &[i64]) -> TenantId {
    let tenant = TenantId::new();
    let t = tenant.0;
    // One transaction: a typed node and its row are checked at the commit.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    for sql in [
        "insert into tenants (id, name, kind, created_kind, created_by, created_at) \
         values ($1, 'Test', 'team', 'user', $1, $2)",
        "insert into users (id, tenant_id, email, display_name, created_at) \
         values ($1, $1, 'x@example.test', 'x', $2)",
        "insert into nodes (id, tenant_id, name, kind, type, owner_id, created_kind, created_by, \
         updated_kind, updated_by, created_at) \
         values ($1, $1, 'db', 'typed', 'database', $1, 'user', $1, 'user', $1, $2)",
        "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
         content_hash, content_type, actor_kind, actor, created_at) \
         values ($1, $1, $1, '\\x7b7d', 'typed_manifest_v1', 2, \
         '\\x0000000000000000000000000000000000000000000000000000000000000000', \
         'application/json', 'user', $1, $2)",
        "insert into typed_nodes (tenant_id, node_id, type, provider, desired_version, state, \
         generation, updated_at) values ($1, $1, 'database', 'ruum.database', $1, 'ready', 1, $2)",
        "insert into databases (tenant_id, node_id, engine, engine_version, cluster, engine_name, \
         extensions, size_bytes, created_at) values ($1, $1, 'postgres', '17', 'dev', \
         'd_' || right(replace($1::text, '-', ''), 16), '{}', 0, $2)",
    ] {
        sqlx::query(sql)
            .bind(t)
            .bind(now)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let ctx = Context {
        tenant,
        actor: Actor::user(UserId(t)),
        scope: None,
        idempotency_key: None,
    };
    let mut ages = ages.to_vec();
    ages.sort_by_key(|a| std::cmp::Reverse(*a));
    for age in ages {
        let at = now - time::Duration::days(age);
        exec(
            pool,
            "insert into audit (id, tenant_id, action, actor_kind, actor, ip, user_agent, at) \
             values (gen_random_uuid(), $1, 'auth.login', 'user', $1, '192.0.2.1', 'Browser', $2)",
            t,
            at,
        )
        .await;
        exec(
            pool,
            "insert into database_queries (id, tenant_id, node_id, mode, statement, \
             statement_hash, outcome, actor_kind, actor, at) values (gen_random_uuid(), $1, $1, \
             'read', 'x', decode(repeat('00', 32), 'hex'), 'ok', 'user', $1, $2)",
            t,
            at,
        )
        .await;
        let mut tx = begin_tenant(pool, tenant).await.unwrap();
        let grant = Uuid::now_v7();
        let e = postgres::append(
            &mut tx,
            &ctx,
            NewEntry {
                node_id: Some(NodeId(t)),
                revision: None,
                event: EventType::GrantAdded,
                data: json!({ "grant_id": grant, "role": "view",
                    "grantee": { "type": "email", "email": "guest@example.test" } }),
            },
        )
        .await
        .unwrap();
        sqlx::query("update journal set at = $3 where tenant_id = $1 and seq = $2")
            .bind(t)
            .bind(e.seq)
            .bind(at)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "update journal_addresses set last_named_at = $3 where tenant_id = $1 and grant_id = $2",
        )
        .bind(t)
        .bind(grant)
        .bind(at)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    tenant
}

/// (audit rows, audit rows with an address or a browser, journal, addresses, queries).
async fn rows(pool: &PgPool, t: TenantId) -> [i64; 5] {
    [
        number(pool, "select count(*) from audit where tenant_id = $1", t.0).await,
        number(
            pool,
            "select count(*) from audit where tenant_id = $1 \
             and (ip is not null or user_agent is not null)",
            t.0,
        )
        .await,
        number(
            pool,
            "select count(*) from journal where tenant_id = $1",
            t.0,
        )
        .await,
        number(
            pool,
            "select count(*) from journal_addresses where tenant_id = $1",
            t.0,
        )
        .await,
        number(
            pool,
            "select count(*) from database_queries where tenant_id = $1",
            t.0,
        )
        .await,
    ]
}

/// Each kind goes at its own time and not a day earlier, in every space; a dry run says the same
/// numbers and changes nothing.
#[sqlx::test(migrations = "../../migrations")]
async fn each_record_goes_at_its_time(pool: PgPool) {
    let now = crate::now();
    let a = space(&pool, now, &[0, 89, 91, 364, 366]).await;
    let b = space(&pool, now, &[1, 400]).await;
    let fresh = space(&pool, now, &[10]).await;

    // The old audit rows lose their client data with the row or alone, so a dry run counts a row
    // over a year old in both numbers.
    let dry = pass(&pool, Mode::DryRun, now).await.unwrap();
    let want = Counts {
        audit: 2,
        audit_clients: 4,
        journal: 4,
        addresses: 4,
        queries: 4,
        tenants: 2,
        ..Counts::default()
    };
    assert_eq!(dry, want);
    assert_eq!(rows(&pool, a).await, [5, 5, 5, 5, 5]);
    assert_eq!(rows(&pool, b).await, [2, 2, 2, 2, 2]);

    let on = pass(&pool, Mode::On, now).await.unwrap();
    assert_eq!(
        on,
        Counts {
            audit_clients: 2,
            ..want
        }
    );
    assert_eq!(rows(&pool, a).await, [4, 2, 2, 2, 2]);
    assert_eq!(rows(&pool, b).await, [1, 1, 1, 1, 1]);
    assert_eq!(rows(&pool, fresh).await, [1, 1, 1, 1, 1]);
    // Nothing is left to do.
    assert_eq!(pass(&pool, Mode::On, now).await.unwrap(), Counts::default());
    assert_eq!(
        pass(&pool, Mode::DryRun, now).await.unwrap(),
        Counts::default()
    );
}

/// A long history goes in bounded steps: one pass does its share, the next goes on.
#[sqlx::test(migrations = "../../migrations")]
async fn a_pass_is_bounded_and_the_next_goes_on(pool: PgPool) {
    let now = crate::now();
    let t = space(&pool, now, &[100, 101, 102, 103, 104, 105, 5]).await;
    let small = Limits {
        batch: 2,
        batches: 2,
        count_cap: 3,
    };
    let dry = pass_here(&pool, Mode::DryRun, now, small).await.unwrap();
    assert_eq!((dry.journal, dry.queries, dry.unfinished), (3, 3, 1));
    let first = pass_here(&pool, Mode::On, now, small).await.unwrap();
    assert_eq!((first.journal, first.queries), (4, 4));
    assert_eq!((first.audit_clients, first.addresses), (4, 4));
    assert_eq!(first.unfinished, 1);
    let second = pass_here(&pool, Mode::On, now, small).await.unwrap();
    assert_eq!((second.journal, second.queries), (2, 2));
    assert_eq!(rows(&pool, t).await, [7, 1, 1, 1, 1]);
}

/// Another server at work in the space: this one leaves it alone.
#[sqlx::test(migrations = "../../migrations")]
async fn two_servers_do_not_work_in_one_space(pool: PgPool) {
    let now = crate::now();
    let t = space(&pool, now, &[400]).await;
    let mut other = pool.begin().await.unwrap();
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("ruum.retention:{t}"))
        .execute(&mut *other)
        .await
        .unwrap();
    assert_eq!(pass(&pool, Mode::On, now).await.unwrap(), Counts::default());
    assert_eq!(rows(&pool, t).await, [1, 1, 1, 1, 1]);
    other.rollback().await.unwrap();
    assert_eq!(pass(&pool, Mode::On, now).await.unwrap().audit, 1);
}

/// A failure in one kind of record, in every space, stops neither the others nor the pass.
#[sqlx::test(migrations = "../../migrations")]
async fn a_failure_does_not_stop_the_pass(pool: PgPool) {
    let now = crate::now();
    let (a, b) = (
        space(&pool, now, &[400]).await,
        space(&pool, now, &[400]).await,
    );
    sqlx::query("alter table journal_anchors rename to journal_anchors_away")
        .execute(&pool)
        .await
        .unwrap();
    let c = pass(&pool, Mode::On, now).await.unwrap();
    assert_eq!((c.failed, c.journal, c.audit, c.queries), (2, 0, 2, 2));
    for t in [a, b] {
        assert_eq!(rows(&pool, t).await, [0, 0, 1, 0, 0]);
    }
}

/// A write names an old grant while its address goes: the address stays, because the new entry
/// needs it (Kimi review 1 of ERASE-1).
#[sqlx::test(migrations = "../../migrations")]
async fn an_address_that_a_new_entry_names_stays(pool: PgPool) {
    let now = crate::now();
    let t = space(&pool, now, &[100]).await;
    let mut write = begin_tenant(&pool, t).await.unwrap();
    sqlx::query("update journal_addresses set last_named_at = $2 where tenant_id = $1")
        .bind(t.0)
        .bind(now)
        .execute(&mut *write)
        .await
        .unwrap();
    let sweep = tokio::spawn({
        let pool = pool.clone();
        async move { pass(&pool, Mode::On, now).await.unwrap() }
    });
    // Until the pass waits for the row of the write.
    loop {
        let waits: i64 = sqlx::query_scalar(
            "select count(*) from pg_stat_activity \
             where datname = current_database() and wait_event_type = 'Lock'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if waits > 0 {
            break;
        }
        assert!(!sweep.is_finished(), "the pass did not wait for the write");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    write.commit().await.unwrap();
    assert_eq!(sweep.await.unwrap().addresses, 0);
    assert_eq!(rows(&pool, t).await[3], 1);
}

/// Hook deliveries of old changes do not hold the journal. A finished one loses the person and
/// the names; one that still fails stays whole, because it may be the cleanup of a purged
/// database (Kimi review 2 of ERASE-1).
#[sqlx::test(migrations = "../../migrations")]
async fn a_hook_delivery_does_not_stop_the_journal(pool: PgPool) {
    let now = crate::now();
    let t = space(&pool, now, &[120, 110, 100, 5]).await;
    // Entry 1 is delivered, entry 2 still fails, entry 4 is new and delivered.
    exec(
        &pool,
        "insert into provider_deliveries (tenant_id, delivery_id, provider, hook, node_id, seq, \
         target_node_id, payload, delivered_at, created_at) \
         select $1, gen_random_uuid(), 'ruum.database', 'copied', $1, seq, $1, \
         '{\"by\": \"someone\"}', case when seq = 2 then null else $2 end, at \
         from journal where tenant_id = $1 and seq in (1, 2, 4)",
        t.0,
        now,
    )
    .await;
    assert_eq!(pass(&pool, Mode::DryRun, now).await.unwrap().deliveries, 1);
    let c = pass(&pool, Mode::On, now).await.unwrap();
    assert_eq!((c.failed, c.journal, c.deliveries), (0, 3, 1));
    let left = "select count(*) from provider_deliveries where tenant_id = $1";
    assert_eq!(number(&pool, left, t.0).await, 3);
    let whole = "select sum(seq)::bigint from provider_deliveries where tenant_id = $1 \
                 and payload <> '{}'";
    assert_eq!(number(&pool, whole, t.0).await, 2 + 4);
    assert_eq!(pass(&pool, Mode::On, now).await.unwrap(), Counts::default());
}

/// The state of a finished delivery reads the same after its payload was cleared (card REVIEW-46): it
/// comes from the columns of the row.
#[sqlx::test(migrations = "../../migrations")]
async fn a_cleared_delivery_still_reads(pool: PgPool) {
    use crate::providers::postgres::{PgTypedNodeStore, enqueue};
    use crate::providers::store::{NewDelivery, TypedNodeStore};
    use crate::providers::{DeliveryId, HookDelivery, HookKind};
    let now = crate::now();
    let t = space(&pool, now, &[]).await;
    let new = NewDelivery {
        delivery_id: DeliveryId::new(),
        provider: "ruum.database".into(),
        hook: HookDelivery {
            hook: HookKind::Copied,
            tenant_id: t,
            node_id: Some(NodeId(t.0)),
            seq: Some(7),
            target_node_id: Some(NodeId::new()),
            data: None,
            by: Actor::user(UserId(t.0)).into(),
            at: now,
        },
    };
    let mut tx = begin_tenant(&pool, t).await.unwrap();
    assert!(enqueue(&mut tx, &new).await.unwrap());
    tx.commit().await.unwrap();
    exec(
        &pool,
        "update provider_deliveries set attempts = 1, delivered_at = $2, \
         created_at = $2 - interval '100 days' where tenant_id = $1",
        t.0,
        now,
    )
    .await;
    let store = PgTypedNodeStore::new(pool.clone());
    let state = async || store.delivery(t, new.delivery_id).await.unwrap().unwrap();
    let before = state().await;
    assert_eq!(before.hook, HookKind::Copied);
    assert_eq!(before.node_id, new.hook.node_id);
    assert_eq!(before.target_node_id, new.hook.target_node_id);
    assert_eq!(before.seq, Some(7));
    assert_eq!(pass(&pool, Mode::On, now).await.unwrap().deliveries, 1);
    let empty = "select count(*) from provider_deliveries where tenant_id = $1 and payload = '{}'";
    assert_eq!(number(&pool, empty, t.0).await, 1);
    assert_eq!(state().await, before);
}

/// The nodes below a purged folder go in bounded steps, over as many passes as it takes.
#[sqlx::test(migrations = "../../migrations")]
async fn a_purged_folder_goes_in_steps(pool: PgPool) {
    let now = crate::now();
    let t = space(&pool, now, &[]).await;
    let ctx = Context {
        tenant: t,
        actor: Actor::user(UserId(t.0)),
        scope: None,
        idempotency_key: None,
    };
    let folder = NodeId::new();
    let mut tx = begin_tenant(&pool, t).await.unwrap();
    let entry = |node: NodeId, event, data| NewEntry {
        node_id: Some(node),
        revision: None,
        event,
        data,
    };
    let other = NodeId::new();
    let mut entries = vec![entry(
        other,
        EventType::NodeCreated,
        json!({ "parent_id": t.0 }),
    )];
    for _ in 0..9 {
        // Two facts per node: its place and a grant.
        let node = NodeId::new();
        let data = json!({ "parent_id": folder });
        entries.push(entry(node, EventType::NodeCreated, data));
        let data = json!({ "grant_id": Uuid::now_v7(), "role": "view",
            "grantee": { "type": "user", "id": Uuid::now_v7() } });
        entries.push(entry(node, EventType::GrantAdded, data));
    }
    entries.push(entry(folder, EventType::NodePurged, json!({})));
    for e in entries {
        postgres::append(&mut tx, &ctx, e).await.unwrap();
    }
    sqlx::query("update journal set at = $2 where tenant_id = $1")
        .bind(t.0)
        .bind(now - time::Duration::days(100))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let small = Limits {
        batch: 2,
        batches: 10,
        count_cap: 100,
    };
    let mut gone = 0;
    let mut passes = 0;
    loop {
        let c = pass_here(&pool, Mode::On, now, small).await.unwrap();
        assert!(c.anchors <= 20, "{c:?}");
        gone += c.anchors;
        passes += 1;
        if c.unfinished == 0 {
            break;
        }
        assert!(passes < 20);
    }
    assert_eq!(gone, 9);
    // Only the node outside the folder keeps its place.
    let left = "select count(*) from journal_anchors where tenant_id = $1";
    assert_eq!(number(&pool, left, t.0).await, 1);
}

/// An entry with an old time behind a newer one waits, so the journal never has a gap.
#[sqlx::test(migrations = "../../migrations")]
async fn the_journal_goes_from_its_start_without_a_gap(pool: PgPool) {
    let now = crate::now();
    let t = space(&pool, now, &[100, 99, 98, 97]).await;
    exec(
        &pool,
        "update journal set at = $2 where tenant_id = $1 and seq = 2",
        t.0,
        now,
    )
    .await;
    assert_eq!(pass(&pool, Mode::DryRun, now).await.unwrap().journal, 1);
    assert_eq!(pass(&pool, Mode::On, now).await.unwrap().journal, 1);
    let ctx = Context {
        tenant: t,
        actor: Actor::user(UserId(t.0)),
        scope: None,
        idempotency_key: None,
    };
    let kept = postgres::PgJournal::new(pool)
        .read(&ctx, None, 10)
        .await
        .unwrap();
    let seqs: Vec<i64> = kept.items.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [2, 3, 4]);
}

#[test]
fn only_on_deletes() {
    for v in [None, Some(""), Some("dry-run"), Some(" dry-run ")] {
        assert_eq!(Mode::from_setting(v).unwrap(), Mode::DryRun, "{v:?}");
    }
    assert_eq!(Mode::from_setting(Some("on")).unwrap(), Mode::On);
    for v in ["true", "ON", "yes", "off", "dry_run"] {
        assert!(Mode::from_setting(Some(v)).is_err(), "{v}");
    }
}

/// How long the migration of a test waits for a lock.
enum Patience {
    /// As the file says.
    AsWritten,
    /// A test of the order of the locks: on a slow machine the limit of the file can end before
    /// the test looks.
    Long,
}

/// Migration `..._provider_deliveries_without_journal_fk`, by its content: its number may change.
async fn drop_the_delivery_key(pool: PgPool, patience: Patience) -> sqlx::Result<()> {
    let migrator = sqlx::migrate!("../../migrations");
    let step = migrator
        .iter()
        .find(|m| {
            let sql = m.sql.as_str();
            sql.contains("drop constraint provider_deliveries_tenant_id_seq_fkey")
        })
        .expect("the migration");
    let mut sql = step.sql.as_str().to_owned();
    if let Patience::Long = patience {
        let short = "set local lock_timeout = '5s';";
        assert!(sql.contains(short), "the migration has another limit");
        sql = sql.replace(short, "set local lock_timeout = '120s';");
    }
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// The tables as the release before that migration has them.
async fn with_the_delivery_key(pool: &PgPool) {
    sqlx::query(
        "alter table provider_deliveries add constraint provider_deliveries_tenant_id_seq_fkey \
         foreign key (tenant_id, seq) references journal (tenant_id, seq)",
    )
    .execute(pool)
    .await
    .unwrap();
}

const DELIVERY: &str = "insert into provider_deliveries (tenant_id, delivery_id, provider, hook, \
     node_id, seq, target_node_id, payload) values ($1, gen_random_uuid(), 'ruum.database', \
     'copied', $1, $2, $1, '{}')";

/// A change of a typed node is between its journal entry and its delivery when the migration
/// starts: the change goes through (review of ERASE-1; the other order of the locks ended it with
/// a deadlock).
#[sqlx::test(migrations = "../../migrations")]
async fn the_migration_waits_for_a_change_of_a_typed_node(pool: PgPool) {
    let t = space(&pool, crate::now(), &[]).await;
    with_the_delivery_key(&pool).await;
    let ctx = Context {
        tenant: t,
        actor: Actor::user(UserId(t.0)),
        scope: None,
        idempotency_key: None,
    };
    let mut write = begin_tenant(&pool, t).await.unwrap();
    let entry = NewEntry {
        node_id: Some(NodeId(t.0)),
        revision: None,
        event: EventType::NodeCopied,
        data: json!({}),
    };
    let seq = postgres::append(&mut write, &ctx, entry).await.unwrap().seq;
    let step = tokio::spawn(drop_the_delivery_key(pool.clone(), Patience::Long));
    loop {
        let waits: i64 = sqlx::query_scalar(
            "select count(*) from pg_stat_activity \
             where datname = current_database() and wait_event_type = 'Lock'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if waits > 0 {
            break;
        }
        if step.is_finished() {
            panic!("the migration did not wait: {:?}", step.await);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sqlx::query(DELIVERY)
        .bind(t.0)
        .bind(seq)
        .execute(&mut *write)
        .await
        .expect("the change of the person goes through");
    write.commit().await.unwrap();
    step.await.unwrap().unwrap();
    // Without the key a delivery needs no entry.
    let mut tx = begin_tenant(&pool, t).await.unwrap();
    sqlx::query(DELIVERY)
        .bind(t.0)
        .bind(seq + 100)
        .execute(&mut *tx)
        .await
        .unwrap();
}

/// A delivery worker holds its row during a long call of a provider: the migration gives up and
/// changes nothing, and it can run again.
#[sqlx::test(migrations = "../../migrations")]
async fn the_migration_gives_up_behind_a_long_delivery(pool: PgPool) {
    let t = space(&pool, crate::now(), &[1]).await;
    with_the_delivery_key(&pool).await;
    let mut worker = begin_tenant(&pool, t).await.unwrap();
    sqlx::query(DELIVERY)
        .bind(t.0)
        .bind(1_i64)
        .execute(&mut *worker)
        .await
        .unwrap();
    let step = drop_the_delivery_key(pool.clone(), Patience::AsWritten);
    let step = tokio::time::timeout(Duration::from_secs(60), step)
        .await
        .expect("the migration has a limit for its wait");
    let e = step.unwrap_err();
    let code = e.as_database_error().and_then(|e| e.code());
    assert_eq!(code.as_deref(), Some("55P03"), "{e}");
    worker.commit().await.unwrap();
    drop_the_delivery_key(pool, Patience::AsWritten)
        .await
        .unwrap();
}
