use super::*;
use crate::databases::branches::CreateBranch;
use crate::databases::tests::{ctx, settled, world};
use std::time::Duration;

fn request(point: Uuid, target: Target) -> RestoreRequest {
    RestoreRequest {
        at: None,
        restore_point_id: Some(point),
        target,
        name: Some("Restored copy".into()),
    }
}

async fn ready(s: &DatabaseService, c: &Context, node: NodeId) {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let state = s.get(c, node).await.unwrap().status;
            assert_ne!(state.state, ProviderState::Failed, "{state:?}");
            if state.state == ProviderState::Ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("restore completed");
}

#[tokio::test]
async fn restores_preserve_the_branch_key_and_protect_only_the_latest_safety_point() {
    let w = world().await;
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let root = s
        .create(
            &c,
            CreateDatabase {
                parent_id: w.folder,
                name: "Source".into(),
                manifest: json!({"engine":"sqlite","version":"3","plan":"shared-small"}),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    settled(&w.s, &c, root).await;
    let branch = s
        .create_branch(
            &c,
            root,
            CreateBranch {
                name: "Masked".into(),
                data: DataCopy::Masked,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, branch).await;
    let store = &s.deps.store;
    let early = store
        .insert_restore_point(
            &c,
            branch,
            "before_migration",
            &RestorePointMark {
                at: crate::now() - time::Duration::days(1),
                wal_lsn: None,
            },
        )
        .await
        .unwrap();
    let err = s
        .restore_database(&c, branch, request(early, Target::NewNode), "")
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 422);

    let p = s
        .create_restore_point(
            &c,
            branch,
            CreatePoint {
                label: "Restore me".into(),
            },
        )
        .await
        .unwrap()
        .value;
    // A real point belongs to just one database and tenant.
    assert!(
        store
            .points(TenantId::new(), branch, None, 1, Some(p.id))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.restore_database(&c, root, request(p.id, Target::InPlace), "")
            .await
            .unwrap_err()
            .http_status(),
        404
    );

    let restored = s
        .restore_database(&c, branch, request(p.id, Target::NewNode), "")
        .await
        .unwrap()
        .value;
    assert_eq!(restored.node.parent_id, Some(root));
    ready(s, &c, restored.node.id).await;
    let copy = store
        .get(c.tenant, restored.node.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copy.key_node_id, Some(branch));
    let before = s
        .restore_database(&c, branch, request(p.id, Target::InPlace), "")
        .await
        .unwrap();
    assert_eq!(before.value.status.state, ProviderState::Updating);
    ready(s, &c, branch).await;
    let first = store
        .protected_point(c.tenant, branch)
        .await
        .unwrap()
        .expect("safety point");
    s.restore_database(&c, branch, request(p.id, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, branch).await;
    let second = store
        .protected_point(c.tenant, branch)
        .await
        .unwrap()
        .expect("safety point");
    assert_ne!(first, second);

    let pg = s
        .list_restore_points(
            &c,
            branch,
            PageRequest {
                limit: Some(1),
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(pg.items[0].id, second);
    let next = s
        .list_restore_points(
            &c,
            branch,
            PageRequest {
                limit: Some(1),
                cursor: pg.next_cursor,
            },
        )
        .await
        .unwrap();
    assert_eq!(next.items[0].id, first);
    s.sweep_restore_points(crate::now() + time::Duration::days(8))
        .await
        .unwrap();
    let remaining = s
        .list_restore_points(&c, branch, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, second);
    let row = store.get(c.tenant, branch).await.unwrap().unwrap();
    let engine = s.deps.engines.get(row.engine).unwrap();
    let physical = engine
        .restore_point_marks(&row.database_ref())
        .await
        .unwrap();
    assert_eq!(physical.len(), 1);
    assert_eq!(physical[0].at, remaining[0].at);
}

#[tokio::test]
async fn queries_refuse_a_restore_and_the_snapshot_cap_is_reported() {
    let w = world().await;
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let node = s
        .create(
            &c,
            CreateDatabase {
                parent_id: w.folder,
                name: "Query gate".into(),
                manifest: json!({"engine":"sqlite","version":"3","plan":"shared-small"}),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, node).await;
    let disabled = DatabaseService::new(DatabaseDeps {
        engines: Engines::none(),
        ..s.deps().clone()
    });
    let missing = disabled
        .list_restore_points(&c, node, PageRequest::default())
        .await
        .unwrap_err();
    assert_eq!(
        missing.to_api().hint.as_deref(),
        Some("restore_points_not_supported")
    );
    let missing = disabled
        .create_restore_point(
            &c,
            node,
            CreatePoint {
                label: "Disabled".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(missing.http_status(), 409);
    let missing = disabled
        .restore_database(&c, node, request(Uuid::now_v7(), Target::InPlace), "")
        .await
        .unwrap_err();
    assert_eq!(
        missing.to_api().hint.as_deref(),
        Some("restore_points_not_supported")
    );
    s.deps
        .store
        .set_preparing(c.tenant, node, true)
        .await
        .unwrap();
    let err = s
        .create_restore_point(
            &c,
            node,
            CreatePoint {
                label: "Busy".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 503);
    // Recording the job clears preparation. Queries must still refuse service
    // until the worker records a terminal outcome, including for the owner.
    let safety = s
        .deps
        .store
        .insert_restore_point(
            &c,
            node,
            "before_restore",
            &RestorePointMark {
                at: crate::now(),
                wal_lsn: None,
            },
        )
        .await
        .unwrap();
    let job = RestoreJob {
        id: Uuid::now_v7(),
        tenant: c.tenant,
        source: node,
        target: node,
        at: crate::now(),
        point: safety,
        before: Some(safety),
        user: w.alice,
        publish: None,
    };
    s.deps.store.record_restore(&c, &job, None).await.unwrap();
    let err = query::query(
        s,
        &c,
        node,
        serde_json::from_value(json!({"sql":"select 1"})).unwrap(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.to_api().code, ErrorCode::DatabaseNotReady);
    s.deps
        .store
        .record_restore(&c, &job, Some(true))
        .await
        .unwrap();
    let cap = std::env::var("RUUM_DATABASE_RESTORE_POINT_CAP")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(ruum_dbengine::DEFAULT_RESTORE_POINT_CAP);
    // Named points fill a quarter of the cap (review D-4, 2) ...
    let manual = manual_point_cap();
    assert!(manual < cap, "named points leave room for automatic ones");
    for _ in 0..manual {
        s.create_restore_point(
            &c,
            node,
            CreatePoint {
                label: "Full snapshot".into(),
            },
        )
        .await
        .unwrap();
    }
    let err = s
        .create_restore_point(
            &c,
            node,
            CreatePoint {
                label: "One more".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
    assert!(err.to_api().hint.unwrap().contains(&manual.to_string()));
    // ... and an automatic safety point still works then; the automatic ones fill the cap.
    let (row, engine) = s.snapshot_source(c.tenant, node).await.unwrap();
    for _ in manual..cap {
        s.point_at_head(&c, &row, &*engine, "before_restore", None)
            .await
            .unwrap();
    }
    let err = s
        .point_at_head(&c, &row, &*engine, "before_migration", None)
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
    assert!(err.to_api().hint.unwrap().contains(&cap.to_string()));
    // A restore needs room for its copies too (review D-4 re-check, new defect 1).
    let any = s
        .list_restore_points(&c, node, PageRequest::default())
        .await
        .unwrap()
        .items[0]
        .id;
    for target in [Target::InPlace, Target::NewNode] {
        let err = s
            .restore_database(&c, node, request(any, target), "")
            .await
            .unwrap_err();
        assert_eq!(err.http_status(), 409, "{target:?}");
    }
}

/// Review D-4 (Kimi finding 4, review 1 b): a rollback that fails leaves the job unfinished, so
/// queries stay refused and the sweeper tries again; the database is never settled as `failed`
/// or reported "as before" while it may hold the restored data. A failure from before the swap
/// needs no rollback: the database serves again at once.
#[tokio::test]
async fn a_failed_rollback_leaves_the_restore_unfinished() {
    let w = world().await;
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let node = s
        .create(
            &c,
            CreateDatabase {
                parent_id: w.folder,
                name: "Rollback".into(),
                manifest: json!({"engine":"sqlite","version":"3","plan":"shared-small"}),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, node).await;
    let store = &s.deps.store;
    // The safety point is gone, so the rollback cannot work.
    let missing = Uuid::now_v7();
    let job = RestoreJob {
        id: Uuid::now_v7(),
        tenant: c.tenant,
        source: node,
        target: node,
        at: crate::now(),
        point: missing,
        before: Some(missing),
        user: w.alice,
        publish: None,
    };
    store.record_restore(&c, &job, None).await.unwrap();
    let mut lock = store
        .lock_migrations(c.tenant, node, migrations::LOCK_WAIT)
        .await
        .unwrap();
    s.finish_restore(&c, &job, Outcome::FailedMaybeChanged, &mut lock, true)
        .await
        .unwrap_err();
    assert!(store.restoring(c.tenant, node).await.unwrap());
    assert!(
        store
            .unfinished_restore(c.tenant, node, job.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_ne!(
        s.get(&c, node).await.unwrap().status.state,
        ProviderState::Failed
    );
    // The recovery claimed the job: its worker can no longer settle it (review D-4 re-check 2).
    s.finish_restore(&c, &job, Outcome::Restored, &mut lock, false)
        .await
        .unwrap_err();
    assert!(store.restoring(c.tenant, node).await.unwrap());
    s.finish_restore(&c, &job, Outcome::FailedUnchanged, &mut lock, true)
        .await
        .unwrap();
    assert!(!store.restoring(c.tenant, node).await.unwrap());
    assert_eq!(
        s.get(&c, node).await.unwrap().status.state,
        ProviderState::Ready
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_restores_the_rows_and_installs_the_derived_key() {
    use crate::databases::branches::tests::{pg_engine, run_sql};
    use ruum_dbengine::{RoleKind, RoleRef, StatementMode, StatementRequest, Value as Cell};
    let Some(engine) = pg_engine().await else {
        return;
    };
    let mut w = world().await;
    let parts = DatabaseParts {
        engines: Engines {
            postgres: Some(engine.clone()),
            sqlite: None,
        },
        keys: w.s.tenant_keys.clone(),
        store: w.handles.databases.clone(),
        typed: w.handles.typed.clone(),
        columns: w.s.databases.deps().columns.clone(),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: w.s.databases.deps().grants.clone(),
        queries: w.s.databases.deps().queries.log.clone(),
    };
    install(&mut w.s, parts).unwrap();
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let root = s
        .create(
            &c,
            CreateDatabase {
                parent_id: w.folder,
                name: "PG snapshots".into(),
                manifest: json!({"engine":"postgres","version":"17","plan":"shared-small"}),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, root).await;
    let source = s
        .create_branch(
            &c,
            root,
            CreateBranch {
                name: "Masked preview".into(),
                data: DataCopy::Masked,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, source).await;
    let store = &s.deps.store;
    let early = store
        .insert_restore_point(
            &c,
            source,
            "before_migration",
            &RestorePointMark {
                at: crate::now() - time::Duration::days(1),
                wal_lsn: None,
            },
        )
        .await
        .unwrap();
    let err = s
        .restore_database(&c, source, request(early, Target::NewNode), "")
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 422);
    run_sql(
        &w.s,
        c.tenant,
        source,
        &[
            "create table marker (email text)",
            "insert into marker values ('snapshot@example.test')",
        ],
    )
    .await;
    let src = store.get(c.tenant, source).await.unwrap().unwrap();
    let key = s
        .deps
        .queries
        .keys
        .engine_key(c.tenant, src.key_node_id)
        .await
        .unwrap();
    let sync = crate::privacy::postgres::strict_sync(s, c.tenant, source, src.engine)
        .await
        .unwrap();
    engine
        .sync_lens(&src.database_ref(), &key, &sync)
        .await
        .unwrap();
    let masked = |row: DatabaseRow| {
        let engine = engine.clone();
        let key = key.clone();
        async move {
            engine
                .execute(
                    &RoleRef::new(row.database_ref(), RoleKind::MaskedRead).unwrap(),
                    &key,
                    &StatementRequest {
                        sql: "select email from marker".into(),
                        params: vec![],
                        mode: StatementMode::Read,
                        timeout: Duration::from_secs(20),
                        max_rows: 10,
                        max_bytes: None,
                    },
                )
                .await
                .unwrap()
                .rows
        }
    };
    let expected = masked(src.clone()).await;
    assert!(
        matches!(&expected[0][0], Cell::Text(p) if crate::privacy::Pseudonym::parse(p).is_some())
    );
    let point = s
        .create_restore_point(
            &c,
            source,
            CreatePoint {
                label: "Before edit".into(),
            },
        )
        .await
        .unwrap()
        .value;
    run_sql(
        &w.s,
        c.tenant,
        source,
        &["update marker set email='later@example.test'"],
    )
    .await;
    let later = masked(src.clone()).await;
    assert_ne!(expected, later);
    let copy_id = s
        .restore_database(&c, source, request(point.id, Target::NewNode), "")
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, copy_id).await;
    let copy = store.get(c.tenant, copy_id).await.unwrap().unwrap();
    assert_eq!(copy.key_node_id, Some(source));
    assert_eq!(masked(copy.clone()).await, expected);
    assert_eq!(masked(src.clone()).await, later);
    s.restore_database(&c, source, request(point.id, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, source).await;
    assert_eq!(masked(src.clone()).await, expected);
    let safety = store
        .protected_point(c.tenant, source)
        .await
        .unwrap()
        .unwrap();
    s.restore_database(&c, source, request(safety, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, source).await;
    assert_eq!(masked(src.clone()).await, later);
    let original = store.get(c.tenant, root).await.unwrap().unwrap();
    for row in [copy, src, original] {
        engine.drop_database(&row.database_ref()).await.unwrap();
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_metadata_keeps_restore_jobs_and_scopes_points(pool: sqlx::PgPool) {
    use crate::databases::tests::{row, seed_pg_database};
    let store = PgDatabaseStore::new(pool.clone());
    let (a, node, _) = seed_pg_database(&pool, "postgres").await;
    let (b, _, _) = seed_pg_database(&pool, "postgres").await;
    sqlx::query("alter table database_restore_points no force row level security")
        .execute(&pool)
        .await
        .unwrap();
    store
        .insert(&row(a, node, EngineKind::Postgres), &[])
        .await
        .unwrap();
    let user = UserId::new();
    let c = ctx(a, user);
    let mark = RestorePointMark {
        at: crate::now(),
        wal_lsn: Some("0/A".into()),
    };
    let id = store
        .save_point(&c, node, "manual", Some("Before edit"), &mark)
        .await
        .unwrap();
    assert!(
        store
            .points(b, node, None, 1, Some(id))
            .await
            .unwrap()
            .is_empty()
    );
    let points = store.points(a, node, None, 1, Some(id)).await.unwrap();
    assert_eq!(points[0].label.as_deref(), Some("Before edit"));
    let before = store
        .save_point(
            &c,
            node,
            "before_restore",
            None,
            &RestorePointMark {
                at: crate::now(),
                wal_lsn: Some("0/B".into()),
            },
        )
        .await
        .unwrap();
    let job = RestoreJob {
        id: Uuid::now_v7(),
        tenant: a,
        source: node,
        target: node,
        at: mark.at,
        point: id,
        before: Some(before),
        user,
        publish: None,
    };
    store.set_preparing(a, node, true).await.unwrap();
    assert!(store.restoring(a, node).await.unwrap());
    assert_eq!(
        store.record_restore(&c, &job, None).await.unwrap().event,
        EventType::DatabaseRestoreStarted
    );
    assert!(store.restoring(a, node).await.unwrap());
    assert_eq!(store.protected_point(a, node).await.unwrap(), Some(before));
    // Another tenant cannot claim the job; once a recovery claimed it, its worker cannot settle
    // it, and the recovery can (review D-4 re-check 2).
    assert!(!store.claim_recovery(b, node, job.id).await.unwrap());
    assert!(store.claim_recovery(a, node, job.id).await.unwrap());
    assert!(store.record_worker_outcome(&c, &job, true).await.is_err());
    assert!(store.restoring(a, node).await.unwrap());
    assert_eq!(
        store
            .record_restore(&c, &job, Some(true))
            .await
            .unwrap()
            .event,
        EventType::DatabaseRestored
    );
    assert!(!store.restoring(a, node).await.unwrap());
    assert!(!store.claim_recovery(a, node, job.id).await.unwrap());
    store.forget_point(a, node, id).await.unwrap();
    assert!(
        store
            .points(a, node, None, 1, Some(id))
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
        .await
        .unwrap();
    let reference: Uuid = sqlx::query_scalar("select restore_point_id from database_restores where tenant_id=$1 and id=$2 and finished_at is not null")
        .bind(a).bind(job.id).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(reference, id);
}

/// One app deployment may run `MAX_NEW_RUNS` migrations on its preview branch, each with a
/// restore point (W-2d): the default cap must leave room for all of them.
const _: () = assert!(
    ruum_dbengine::DEFAULT_RESTORE_POINT_CAP
        > crate::apps::deployments::preview_migrations::MAX_NEW_RUNS
);

/// A ready SQLite database of the memory engine.
async fn sqlite(w: &crate::databases::tests::World, c: &Context, name: &str) -> NodeId {
    let s = &w.s.databases;
    let node = s
        .create(
            c,
            CreateDatabase {
                parent_id: w.folder,
                name: name.into(),
                manifest: json!({"engine":"sqlite","version":"3","plan":"shared-small"}),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, c, node).await;
    node
}

async fn migrate(s: &DatabaseService, c: &Context, node: NodeId, name: &str, up: &str) {
    s.apply_migration(
        c,
        node,
        migrations::ApplyMigration {
            name: name.into(),
            up: up.into(),
            approval_id: None,
            data_classes: None,
            dry_run: None,
        },
        "",
    )
    .await
    .unwrap();
    ready(s, c, node).await;
}

/// The names of the applied migrations of a database, sorted.
async fn applied(s: &DatabaseService, c: &Context, node: NodeId) -> Vec<String> {
    let mut names: Vec<String> = s
        .deps
        .store
        .list_migrations(c.tenant, node, &PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .filter(|m| m.status == migrations::MigrationStatus::Applied)
        .map(|m| m.name)
        .collect();
    names.sort();
    names
}

async fn point(s: &DatabaseService, c: &Context, node: NodeId) -> Uuid {
    s.create_restore_point(
        c,
        node,
        CreatePoint {
            label: "Before".into(),
        },
    )
    .await
    .unwrap()
    .value
    .id
}

/// Card MAIL-1, DATABASES-5: the migration history says what the restored schema holds, back in
/// place, forward to the safety point, and in a new node.
#[tokio::test]
async fn the_migration_history_follows_a_restore() {
    let w = world().await;
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let node = sqlite(&w, &c, "History").await;
    migrate(s, &c, node, "0001_a", "create table a (id integer)").await;
    let early = point(s, &c, node).await;
    migrate(s, &c, node, "0002_b", "create table b (id integer)").await;

    let copy = s
        .restore_database(&c, node, request(early, Target::NewNode), "")
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, copy).await;
    assert_eq!(applied(s, &c, copy).await, vec!["0001_a"]);
    assert_eq!(applied(s, &c, node).await, vec!["0001_a", "0002_b"]);

    s.restore_database(&c, node, request(early, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, node).await;
    assert_eq!(applied(s, &c, node).await, vec!["0001_a"]);
    let safety = s
        .deps
        .store
        .protected_point(c.tenant, node)
        .await
        .unwrap()
        .unwrap();
    s.restore_database(&c, node, request(safety, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, node).await;
    assert_eq!(applied(s, &c, node).await, vec!["0001_a", "0002_b"]);

    // Back again: the migration really runs again, because its schema is gone.
    s.restore_database(&c, node, request(early, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, node).await;
    migrate(s, &c, node, "0002_b", "create table b (id integer)").await;
    assert_eq!(applied(s, &c, node).await, vec!["0001_a", "0002_b"]);
}

/// Card MAIL-1, DATABASES-2: a column that was `secret` at the restore point is `secret` after the
/// restore, in place and in a new node, in the store and in the manifest.
#[tokio::test]
async fn a_restore_never_makes_a_secret_column_personal() {
    use ruum_dbengine::DataClass;
    let w = world().await;
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let node = sqlite(&w, &c, "Secrets").await;
    migrate(
        s,
        &c,
        node,
        "0001_users",
        "create table users (id integer, token text)",
    )
    .await;
    s.confirm_columns(
        &c,
        "",
        node,
        classes::ConfirmRequest {
            columns: vec![classes::ConfirmItem {
                schema: "main".into(),
                table: "users".into(),
                column: "token".into(),
                class: DataClass::Secret,
            }],
        },
        None,
    )
    .await
    .unwrap();
    let early = point(s, &c, node).await;
    migrate(
        s,
        &c,
        node,
        "0002_rename",
        "alter table users rename column token to api_token",
    )
    .await;
    let copy = s
        .restore_database(&c, node, request(early, Target::NewNode), "")
        .await
        .unwrap()
        .value
        .node
        .id;
    ready(s, &c, copy).await;
    s.restore_database(&c, node, request(early, Target::InPlace), "")
        .await
        .unwrap();
    ready(s, &c, node).await;
    for id in [copy, node] {
        let rows = s.deps.columns.list(c.tenant, id).await.unwrap();
        let token = rows
            .iter()
            .find(|r| r.is_live() && r.column.column == "token")
            .unwrap();
        assert_eq!(classes::effective_class(token), DataClass::Secret);
        let manifest = s.get(&c, id).await.unwrap().manifest;
        assert_eq!(manifest["data_classes"]["main.users.token"], "secret");
    }
}

/// The facts of a restore point on Postgres: the applied migrations and the confirmed classes of
/// the moment, for the point's own database and tenant only; an in-place restore and a new node
/// take the history from them.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_restore_point_keeps_its_facts(pool: sqlx::PgPool) {
    use crate::databases::tests::{row, seed_pg_database};
    let store = PgDatabaseStore::new(pool.clone());
    let (a, node, _) = seed_pg_database(&pool, "postgres").await;
    let (b, _, _) = seed_pg_database(&pool, "postgres").await;
    let db = row(a, node, EngineKind::Postgres);
    store.insert(&db, &[]).await.unwrap();
    let user = UserId::new();
    let c = ctx(a, user);
    let add = async |name: &str| -> Uuid {
        let id = Uuid::now_v7();
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        sqlx::query(
            "insert into database_migrations (id, tenant_id, node_id, name, checksum, up_sql, \
             status, actor_kind, actor) values ($1, $2, $3, $4, $5, 'x', 'applied', 'user', $6)",
        )
        .bind(id)
        .bind(a)
        .bind(node)
        .bind(name)
        .bind(vec![7u8; 32])
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let save = async |reason: &str| {
        let mark = RestorePointMark {
            at: crate::now(),
            wal_lsn: None,
        };
        store
            .save_point(&c, node, reason, None, &mark)
            .await
            .unwrap()
    };
    let first = add("0001_a").await;
    let early = save("before_migration").await;
    let second = add("0002_b").await;
    let safety = save("before_restore").await;
    let facts = store.point_facts(a, node, early).await.unwrap();
    assert_eq!(facts.applied, Some(vec![first]));
    assert_eq!(facts.classes, Some(vec![]));
    assert_eq!(
        store.point_facts(b, node, early).await.unwrap(),
        PointFacts::default()
    );
    let names = async |id: NodeId| {
        let page = PageRequest::default();
        let mut v: Vec<(Uuid, String)> = store
            .list_migrations(a, id, &page)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|m| m.status == migrations::MigrationStatus::Applied)
            .map(|m| (m.id, m.name))
            .collect();
        v.sort_by(|x, y| x.1.cmp(&y.1));
        v
    };
    let restore = async |to: Uuid| {
        let job = RestoreJob {
            id: Uuid::now_v7(),
            tenant: a,
            source: node,
            target: node,
            at: crate::now(),
            point: to,
            before: Some(safety),
            user,
            publish: None,
        };
        store.record_restore(&c, &job, None).await.unwrap();
        store.record_worker_outcome(&c, &job, true).await.unwrap();
    };
    restore(early).await;
    assert_eq!(names(node).await, vec![(first, "0001_a".to_string())]);
    restore(safety).await;
    assert_eq!(
        names(node).await,
        vec![
            (first, "0001_a".to_string()),
            (second, "0002_b".to_string())
        ]
    );
    // A point of an earlier release knows nothing: the history stays as it is.
    let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
        .await
        .unwrap();
    sqlx::query(
        "update database_restore_points set applied_migrations = null, column_classes = null \
         where tenant_id = $1 and id = $2",
    )
    .bind(a)
    .bind(early)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    restore(early).await;
    assert_eq!(names(node).await.len(), 2);
}

/// A restore that ends while its database is in the trash leaves the
/// database `suspended` (`in_trash`) with app access suspended for both `in_place` and `new_node`
/// targets; taking the database out of the trash restores both serving state and app access
/// (card DBSAFE).
#[tokio::test]
async fn restore_finishing_while_trashed_leaves_suspended_for_both_targets_and_untrash_resumes() {
    use crate::nodes::RestoreRequest as NodeRestore;
    use crate::providers::deliveries::{Backoff, DeliveryWorker};

    let w = world().await;
    let c = ctx(w.team.id, w.alice);
    let s = &w.s.databases;
    let deliver = || async {
        DeliveryWorker::new(
            w.s.typed_nodes.clone(),
            w.s.providers.clone(),
            Backoff::default(),
        )
        .run_once(100)
        .await
        .unwrap();
    };
    let (w_ref, c_ref) = (&w, &c);
    let make_db = |name: &'static str| async move {
        let id = s
            .create(
                c_ref,
                CreateDatabase {
                    parent_id: w_ref.folder,
                    name: name.into(),
                    manifest: json!({"engine":"sqlite","version":"3","plan":"shared-small"}),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        settled(&w_ref.s, c_ref, id).await;
        id
    };

    // 1. In-place target: trashed while restore runs; snapshot swap leaves app access unsuspended
    // in the engine until `restore_status` finishes and re-applies trash suspension.
    let in_place = make_db("InPlaceTrash").await;
    let row = s.deps.store.get(c.tenant, in_place).await.unwrap().unwrap();
    let engine = s.deps.engines.get(row.engine).unwrap().clone();
    let app = engine
        .create_app_role(
            &row.database_ref(),
            ruum_dbengine::RoleKind::AppRead,
            Uuid::now_v7(),
        )
        .await
        .unwrap();
    w.s.nodes.trash(&c, in_place, None).await.unwrap();
    deliver().await;
    // Simulate an in-place snapshot swap bringing back unsuspended app access.
    engine.resume_app_access(&row.database_ref()).await.unwrap();
    s.deps
        .provider
        .restore_status(c.tenant, in_place, true)
        .await
        .unwrap();

    let typed = s.deps.typed.get(c.tenant, in_place).await.unwrap().unwrap();
    assert_eq!(typed.state, ProviderState::Suspended);
    assert_eq!(typed.reason.as_deref(), Some("in_trash"));
    assert!(
        matches!(
            engine
                .app_credentials(&app.role_ref().unwrap(), Duration::from_secs(60))
                .await,
            Err(EngineError::PermissionDenied(ref m)) if m == "app_role_suspended"
        ),
        "in-place restore finishing while trashed must leave app access suspended"
    );

    // Untrashing gives both serving state and app access back.
    w.s.nodes
        .restore(&c, in_place, NodeRestore::default())
        .await
        .unwrap();
    deliver().await;
    let typed = s.deps.typed.get(c.tenant, in_place).await.unwrap().unwrap();
    assert_eq!(typed.state, ProviderState::Ready);
    assert!(
        engine
            .app_roles(&row.database_ref())
            .await
            .unwrap()
            .iter()
            .all(|r| !r.suspended),
        "untrashing must resume app access"
    );

    // Out of the trash while the restore still runs: not `ready` before the restore says so, and
    // the access that came back with the data follows too.
    w.s.nodes.trash(&c, in_place, None).await.unwrap();
    deliver().await;
    s.deps
        .store
        .set_preparing(c.tenant, in_place, true)
        .await
        .unwrap();
    assert!(
        s.mark_updating(c.tenant, in_place, "migration")
            .await
            .is_none(),
        "a database in the trash keeps its status"
    );
    w.s.nodes
        .restore(&c, in_place, NodeRestore::default())
        .await
        .unwrap();
    deliver().await;
    let typed = s.deps.typed.get(c.tenant, in_place).await.unwrap().unwrap();
    assert_eq!(typed.state, ProviderState::Updating);
    assert_eq!(typed.reason.as_deref(), Some("restoring"));
    engine
        .suspend_app_access(&row.database_ref())
        .await
        .unwrap();
    s.deps
        .store
        .set_preparing(c.tenant, in_place, false)
        .await
        .unwrap();
    s.deps
        .provider
        .restore_status(c.tenant, in_place, true)
        .await
        .unwrap();
    let typed = s.deps.typed.get(c.tenant, in_place).await.unwrap().unwrap();
    assert_eq!(typed.state, ProviderState::Ready);
    let roles = engine.app_roles(&row.database_ref()).await.unwrap();
    assert!(roles.iter().all(|r| !r.suspended));

    // 2. New-node target: trashed before its database row exists (so the Trashed hook saw no row
    // and could not suspend app access), then the restore inserts the row and finishes.
    let new_node = make_db("NewNodeTrash").await;
    let row2 = s.deps.store.get(c.tenant, new_node).await.unwrap().unwrap();
    let app2 = engine
        .create_app_role(
            &row2.database_ref(),
            ruum_dbengine::RoleKind::AppRead,
            Uuid::now_v7(),
        )
        .await
        .unwrap();
    // Mark node trashed without running Trashed hook against the database (mirrors trashing
    // during new_node copy before `insert_copy`).
    w.s.nodes.trash(&c, new_node, None).await.unwrap();
    s.deps
        .provider
        .restore_status(c.tenant, new_node, true)
        .await
        .unwrap();

    let typed = s.deps.typed.get(c.tenant, new_node).await.unwrap().unwrap();
    assert_eq!(typed.state, ProviderState::Suspended);
    assert_eq!(typed.reason.as_deref(), Some("in_trash"));
    assert!(
        matches!(
            engine
                .app_credentials(&app2.role_ref().unwrap(), Duration::from_secs(60))
                .await,
            Err(EngineError::PermissionDenied(ref m)) if m == "app_role_suspended"
        ),
        "new-node restore finishing while trashed must suspend app access"
    );

    w.s.nodes
        .restore(&c, new_node, NodeRestore::default())
        .await
        .unwrap();
    deliver().await;
    let typed = s.deps.typed.get(c.tenant, new_node).await.unwrap().unwrap();
    assert_eq!(typed.state, ProviderState::Ready);
    assert!(
        engine
            .app_roles(&row2.database_ref())
            .await
            .unwrap()
            .iter()
            .all(|r| !r.suspended),
        "untrashing new-node target must resume app access"
    );
}

/// On the Postgres store: `restore_status` checks `nodes.trashed_at` in
/// Postgres, leaves a trashed database `suspended / in_trash` with app access suspended, and
/// `HookKind::Restored` after untrashing gives both back.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_restore_status_respects_trash_and_untrash(pool: sqlx::PgPool) {
    use crate::databases::provider::{DatabaseProvider, NoPlatformCalls, ProviderDeps};
    use crate::databases::tests::{row as db_row, seed_pg_database};
    use crate::providers::store::{StoreReports, TypedNodeStore};
    use crate::providers::{DeliveryId, HookDelivery, HookKind, Provider};

    let store = Arc::new(crate::databases::PgDatabaseStore::new(pool.clone()));
    let typed = Arc::new(crate::providers::postgres::PgTypedNodeStore::new(
        pool.clone(),
    ));
    let columns = Arc::new(crate::databases::classes::postgres::PgColumnStore::new(
        pool.clone(),
    ));
    let engine = Arc::new(ruum_dbengine::memory::MemoryEngine::new());
    let shared: Arc<dyn DatabaseEngine> = engine.clone();
    let (tenant, node, _) = seed_pg_database(&pool, "postgres").await;
    let key = ruum_dbengine::PseudonymKey::from_bytes([1u8; 32]);
    let created = engine
        .create_database(
            &NewDatabase {
                tenant_id: tenant.0,
                node_id: node.0,
                engine_version: "17".into(),
                extensions: vec![],
                engine_name: None,
            },
            &key,
        )
        .await
        .unwrap();
    let mut row = db_row(tenant, node, ruum_dbengine::EngineKind::Postgres);
    row.cluster = created.database.cluster.clone();
    row.engine_name = created.database.engine_name.clone();
    store.insert(&row, &created.roles).await.unwrap();
    let app = engine
        .create_app_role(
            &row.database_ref(),
            ruum_dbengine::RoleKind::AppRead,
            Uuid::now_v7(),
        )
        .await
        .unwrap();

    let provider = DatabaseProvider::new(ProviderDeps {
        engines: crate::databases::Engines {
            postgres: Some(shared.clone()),
            sqlite: Some(shared),
        },
        keys: Arc::new(crate::privacy::keys::TenantKeys::new(
            Arc::new(crate::privacy::keys::MemoryTenantKeyStore::new()),
            Arc::new(crate::privacy::keys::LocalKekWrapper::from_bytes(
                &[7u8; 32],
            )),
        )),
        store: store.clone(),
        typed: typed.clone(),
        platform: Arc::new(StoreReports::new(typed.clone(), Arc::new(NoPlatformCalls))),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        columns,
        max_branch_source_bytes: crate::databases::DatabaseSettings::default()
            .max_branch_source_bytes,
    });

    // Mark node trashed in Postgres, then finish restore.
    let mut tx = crate::journal::postgres::begin_tenant(&pool, tenant)
        .await
        .unwrap();
    sqlx::query(
        "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
    )
    .bind(tenant)
    .bind(node)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    provider.restore_status(tenant, node, true).await.unwrap();
    let row_after = typed.get(tenant, node).await.unwrap().unwrap();
    assert_eq!(row_after.state, ProviderState::Suspended);
    assert_eq!(row_after.reason.as_deref(), Some("in_trash"));
    assert!(matches!(
        engine
            .app_credentials(&app.role_ref().unwrap(), Duration::from_secs(60))
            .await,
        Err(EngineError::PermissionDenied(ref m)) if m == "app_role_suspended"
    ));

    // Untrash in Postgres and deliver HookKind::Restored: both serving state and app access return.
    let mut tx = crate::journal::postgres::begin_tenant(&pool, tenant)
        .await
        .unwrap();
    sqlx::query(
        "update nodes set trashed_at = null, trash_root = null where tenant_id = $1 and id = $2",
    )
    .bind(tenant)
    .bind(node)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    provider
        .deliver_hook(
            DeliveryId::new(),
            HookDelivery {
                hook: HookKind::Restored,
                tenant_id: tenant,
                node_id: Some(node),
                seq: None,
                target_node_id: None,
                data: None,
                by: Actor::user(UserId::new()).into(),
                at: crate::now(),
            },
        )
        .await
        .unwrap();
    let row_resumed = typed.get(tenant, node).await.unwrap().unwrap();
    assert_eq!(row_resumed.state, ProviderState::Ready);
    assert!(
        engine
            .app_roles(&row.database_ref())
            .await
            .unwrap()
            .iter()
            .all(|r| !r.suspended)
    );
}
