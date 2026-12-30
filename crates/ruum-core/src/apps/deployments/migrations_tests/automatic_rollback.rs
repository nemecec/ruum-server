//! Exercise the watcher, live switch, issue writer and database locks on both stores.
use super::*;
use crate::apps::rollback::{AutoRollbackConfig, WatchOutcome, evaluate_once, evaluate_watch};
use crate::apps::settings::{RollbackInput, SettingsInput};
use crate::apps::store::{GatewayMetricSlot, RollbackWatch, RollbackWatchState};
use crate::databases::migrations::{self, ApplyMigration, MigrationRecord};

const PLAIN: &str = "runtime: static\n";

async fn publish(w: &World, app: NodeId, manifest: &str, files: &[(&str, &str)]) -> Uuid {
    let d = w.run(&w.a(), app, manifest, files, None).await;
    publish_ready(w, app, d).await
}

async fn publish_ready(w: &World, app: NodeId, d: AppDeployment) -> Uuid {
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    match w
        .s
        .apps
        .publish_deployment(
            &w.a(),
            app,
            d.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap()
    {
        Published::Live(d) => d.id,
        Published::ApprovalRequired(body) => panic!("unexpected approval {body}"),
    }
}

async fn watch(w: &World, id: Uuid) -> RollbackWatch {
    w.s.apps
        .store()
        .get_rollback_watch(w.team.id, id)
        .await
        .unwrap()
        .unwrap()
}

async fn pass(w: &World, id: Uuid) {
    let row = watch(w, id).await;
    assert_eq!(
        evaluate_watch(&w.s, &row, &AutoRollbackConfig::default(), row.watch_until)
            .await
            .unwrap(),
        WatchOutcome::Passed
    );
}

async fn errors(w: &World, app: NodeId, id: Uuid, count: u64) {
    record_errors(w, app, id, count, 0).await;
}

async fn record_errors(w: &World, app: NodeId, id: Uuid, upstream: u64, gateway: u64) {
    let at = crate::now();
    let slot = GatewayMetricSlot {
        tenant_id: w.team.id,
        app_node_id: app,
        deployment_id: id,
        gateway_id: Uuid::now_v7(),
        slot_at: at,
        requests: 20,
        sources: 20,
        error_sources: upstream + gateway,
        upstream_5xx: upstream,
        gateway_5xx: gateway,
        anonymous: false,
        anonymous_error: false,
    };
    assert_eq!(
        w.s.apps
            .store()
            .record_gateway_metrics(w.team.id, &[slot], at)
            .await
            .unwrap(),
        1
    );
}

async fn live(w: &World, app: NodeId) -> Uuid {
    w.s.apps
        .store()
        .get_app(w.team.id, app)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id
        .unwrap()
}

async fn tick(w: &World) {
    evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
}

async fn issue(w: &World, row: &RollbackWatch) -> String {
    w.s.issues
        .get(&w.s, &w.a(), row.issue_node_id.expect("watch has an issue"))
        .await
        .unwrap()
        .content
        .body
}

/// A live server exits after a visitor starts it. Its runtime reading alone leaves C live.
async fn publish_crashing_server(w: &World, app: NodeId) -> Uuid {
    use crate::runtime::InstanceState;
    use crate::runtime::program::{Step, command};
    let files: &[(&str, &[u8])] = &[
        ("app.yaml", b"runtime: node22\nstart: node server.js\n"),
        (
            "server.js",
            b"require('http').createServer((q,s)=>s.end('ok')).listen(process.env.PORT)",
        ),
    ];
    let preview = w.deploy_files(&w.a(), app, files, None).await.unwrap();
    let ready = w.settled(&w.a(), app, preview.id).await;
    let id = publish_ready(w, app, ready).await;
    let store = w.s.apps.store();
    let row = store
        .get_deployment(w.team.id, app, id)
        .await
        .unwrap()
        .unwrap();
    let mut spec = w.s.apps.server_spec(&row).await.unwrap().unwrap();
    spec.command = command(&[Step::Exit(1)]);
    let driver = &w.s.apps.deps().runtime;
    let instance = driver.start(spec).await.unwrap().id;
    store
        .put_sandbox_instance(w.team.id, id, row.environment, instance.0, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(
            driver.status(w.team.id, instance).await.unwrap().state,
            InstanceState::Exited(_)
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let observed = watch(w, id).await;
    assert_eq!(
        evaluate_watch(
            &w.s,
            &observed,
            &AutoRollbackConfig::default(),
            crate::now()
        )
        .await
        .unwrap(),
        WatchOutcome::StillWatching
    );
    assert_eq!(watch(w, id).await.crash_count, 1);
    assert_eq!(live(w, app).await, id);
    id
}

async fn proof_and_baseline(w: &World) {
    let app = w.app(w.data, "Proof").await;
    publish(w, app, PLAIN, &[]).await;
    let off = publish(w, app, PLAIN, &[]).await;
    let setting = async |enabled| {
        w.s.apps
            .update_settings(
                &w.a(),
                app,
                SettingsInput {
                    auto_rollback: Some(RollbackInput {
                        enabled: Some(enabled),
                        error_rate_factor: None,
                    }),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
    };
    setting(false).await;
    pass(w, off).await;
    assert_eq!(watch(w, off).await.reason.as_deref(), Some("setting_off"));
    setting(true).await;
    // A tick read "enabled", then the owner switched it off before the pass was written.
    let raced = publish(w, app, PLAIN, &[]).await;
    setting(false).await;
    assert!(
        w.s.apps
            .store()
            .resolve_rollback_watch(
                w.team.id,
                raced,
                None,
                RollbackWatchState::Passed,
                crate::now(),
                None,
                None,
                None
            )
            .await
            .unwrap()
    );
    assert_eq!(watch(w, raced).await.reason.as_deref(), Some("setting_off"));
    setting(true).await;
    let unproven = publish(w, app, PLAIN, &[]).await;
    errors(w, app, unproven, 5).await;
    tick(w).await;
    let blocked = watch(w, unproven).await;
    assert_eq!(blocked.state, RollbackWatchState::RollbackBlocked);
    assert_eq!(blocked.reason.as_deref(), Some("no_proven_release"));
    assert!(
        issue(w, &blocked)
            .await
            .contains("No eligible earlier release")
    );
    assert_eq!(live(w, app).await, unproven);

    let a = publish(w, app, PLAIN, &[]).await;
    pass(w, a).await;
    let b = publish(w, app, PLAIN, &[]).await;
    errors(w, app, b, 1).await;
    let c = publish_crashing_server(w, app).await;
    // Five people at one gateway saw the crashed instance. Their pages give no proof.
    record_errors(w, app, c, 0, 5).await;
    tick(w).await;
    assert_eq!(watch(w, c).await.state, RollbackWatchState::Watching);
    assert_eq!(live(w, app).await, c);
    // A different gateway has independent app responses for five visitors.
    errors(w, app, c, 5).await;
    tick(w).await;
    let row = watch(w, c).await;
    assert_eq!(row.previous_deployment_id, b);
    assert_eq!(row.state, RollbackWatchState::RolledBack);
    let restored = live(w, app).await;
    let deployment = async |id| {
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(deployment(restored).await.published_from, Some(a));
    let body = issue(w, &row).await;
    assert!(body.contains(&a.to_string()) && body.contains(&format!("Skipped deployments: {b}")));
    let event =
        w.s.journal
            .node_entries(&w.a(), app, i64::MAX, &[EventType::AppRolledBack], 1)
            .await
            .unwrap();
    assert_eq!(event[0].data["error_rate_before"], json!(0.05));

    let d = publish(w, app, PLAIN, &[]).await;
    errors(w, app, d, 5).await;
    tick(w).await;
    assert_eq!(
        deployment(live(w, app).await).await.published_from,
        Some(restored)
    );
}

async fn crossed_publish(w: &World) {
    let app = w.app(w.data, "Publish barrier").await;
    let db = w.database(w.data, "Publish data").await;
    publish(w, app, PLAIN, &[]).await;
    let a = publish(w, app, PLAIN, &[]).await;
    pass(w, a).await;
    let b = publish(
        w,
        app,
        &yaml("db", db, "edit"),
        &[("0001_plants.sql", PLANTS)],
    )
    .await;
    errors(w, app, b, 5).await;
    tick(w).await;
    assert_eq!(
        watch(w, b).await.state,
        RollbackWatchState::MigrationBlocked
    );
    // C drops the binding, so only B's release history can see this migration.
    let c = publish(w, app, PLAIN, &[]).await;
    errors(w, app, c, 16).await;
    tick(w).await;
    let row = watch(w, c).await;
    assert_eq!(row.previous_deployment_id, b);
    assert_eq!(row.state, RollbackWatchState::MigrationBlocked);
    assert_eq!(live(w, app).await, c);
    assert!(issue(w, &row).await.contains("0001_plants"));
}

/// The release has already chosen its target and entered the live switch when this hook
/// runs. A database owner can still apply a migration independently of the app.
struct MigrateDuringRelease {
    databases: Arc<crate::databases::DatabaseService>,
    owner: Context,
    app: NodeId,
    database: NodeId,
    ran: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for MigrateDuringRelease {
    async fn live_changed(
        &self,
        tenant: TenantId,
        app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> crate::error::Result<()> {
        if tenant == self.owner.tenant
            && app == self.app
            && !self.ran.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let result = self
                .databases
                .apply_migration(
                    &self.owner,
                    self.database,
                    ApplyMigration {
                        name: "0001_plants".into(),
                        up: PLANTS.into(),
                        approval_id: None,
                        data_classes: None,
                        dry_run: None,
                    },
                    "https://ruum.test",
                )
                .await?;
            assert!(
                matches!(result, migrations::Applied::Ran(ref r) if r.value.status == MigrationStatus::Applied)
            );
        }
        Ok(())
    }
}

async fn direct_barrier(w: &World, interrupted: bool) {
    let name = if interrupted {
        "Interrupted"
    } else {
        "Completed"
    };
    let app = w.app(w.data, name).await;
    let db = w.database(w.data, &format!("{name} data")).await;
    publish(w, app, PLAIN, &[]).await;
    let a = publish(w, app, PLAIN, &[]).await;
    pass(w, a).await;
    // The target drops the current live database. Its lock and rows must still count.
    let b = publish(
        w,
        app,
        &format!("runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n"),
        &[],
    )
    .await;
    let deps = w.s.databases.deps();
    if interrupted {
        let lock = deps
            .store
            .lock_migrations(w.team.id, db, migrations::LOCK_WAIT)
            .await
            .unwrap();
        let intent = MigrationRow {
            id: Uuid::now_v7(),
            tenant_id: w.team.id,
            node_id: db,
            name: "0002_beds".into(),
            checksum: migrations::checksum(BEDS),
            up_sql: BEDS.into(),
            data_classes: json!({}),
            status: MigrationStatus::Failed,
            error: Some(migrations::RUN_STARTED.into()),
            restore_point_id: None,
            at: watch(w, a).await.published_at - time::Duration::minutes(1),
            actor: w.a().actor,
        };
        deps.store
            .record_migration(
                &w.a(),
                MigrationRecord {
                    row: intent,
                    event: None,
                    take: None,
                },
                &*deps.approvals,
            )
            .await
            .unwrap();
        w.live_sql(db, BEDS).await;
        errors(w, app, b, 5).await;
        tick(w).await;
        let retry = watch(w, b).await;
        assert_eq!(retry.state, RollbackWatchState::Watching);
        assert_eq!(retry.attempts, 1);
        assert_eq!(live(w, app).await, b);
        lock.release().await;
        // The worker died before writing the final row. Advance only the claim clock.
        let now = retry.next_attempt_at.unwrap() + time::Duration::seconds(1);
        let claimed =
            w.s.apps
                .store()
                .claim_rollback_watches(now, now + crate::apps::rollback::WATCH_LEASE, 10, 10)
                .await
                .unwrap()
                .into_iter()
                .find(|r| r.deployment_id == b)
                .unwrap();
        assert!(matches!(
            evaluate_watch(&w.s, &claimed, &AutoRollbackConfig::default(), now)
                .await
                .unwrap(),
            WatchOutcome::MigrationBlocked { .. }
        ));
    } else {
        w.s.apps.add_live_hook(Arc::new(MigrateDuringRelease {
            databases: w.s.databases.clone(),
            owner: w.a(),
            app,
            database: db,
            ran: Default::default(),
        }));
        errors(w, app, b, 5).await;
        tick(w).await;
    }
    let row = watch(w, b).await;
    assert_eq!(row.state, RollbackWatchState::MigrationBlocked);
    assert!(issue(w, &row).await.contains(&a.to_string()));
    assert_eq!(live(w, app).await, b);

    if !interrupted {
        // A fresh publish drops the database. B's blocked watch still records the barrier.
        let unbound = publish(w, app, PLAIN, &[]).await;
        errors(w, app, unbound, 16).await;
        tick(w).await;
        assert_eq!(
            watch(w, unbound).await.state,
            RollbackWatchState::MigrationBlocked
        );
        assert_eq!(live(w, app).await, unbound);

        let target = publish(w, app, PLAIN, &[]).await;
        pass(w, target).await;
        let bound =
            format!("runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n");
        let bad = publish(w, app, &bound, &[]).await;
        errors(w, app, bad, 5).await;
        tick(w).await;
        assert_eq!(watch(w, bad).await.state, RollbackWatchState::RolledBack);
    }
}

async fn restored_database(w: &World) {
    use crate::databases::backups::{CreatePoint, RestoreRequest, Target};
    let app = w.app(w.data, "Restore barrier").await;
    let db = w.database(w.data, "Restored data").await;
    let bound =
        format!("runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n");
    let point =
        w.s.databases
            .create_restore_point(
                &w.a(),
                db,
                CreatePoint {
                    label: "before".into(),
                },
            )
            .await
            .unwrap()
            .value
            .id;
    publish(w, app, PLAIN, &[]).await;
    let a = publish(w, app, &bound, &[]).await;
    pass(w, a).await;
    let b = publish(w, app, &bound, &[]).await;
    w.s.databases
        .restore_database(
            &w.a(),
            db,
            RestoreRequest {
                at: None,
                restore_point_id: Some(point),
                target: Target::InPlace,
                name: None,
            },
            "https://ruum.test",
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while w
            .s
            .databases
            .deps()
            .store
            .restoring(w.team.id, db)
            .await
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    errors(w, app, b, 5).await;
    tick(w).await;
    assert_eq!(
        watch(w, b).await.state,
        RollbackWatchState::MigrationBlocked
    );
    assert_eq!(live(w, app).await, b);

    // A later target already ran on the restored schema.
    let after_restore = publish(w, app, &bound, &[]).await;
    pass(w, after_restore).await;
    let bad = publish(w, app, &bound, &[]).await;
    errors(w, app, bad, 5).await;
    tick(w).await;
    assert_eq!(watch(w, bad).await.state, RollbackWatchState::RolledBack);
}

async fn age_limits(w: &World) {
    let app = w.app(w.data, "Age limits").await;
    let first = publish(w, app, PLAIN, &[]).await;
    let second = publish(w, app, PLAIN, &[]).await;
    let store = w.s.apps.store();
    let get = async |id| {
        store
            .get_deployment(w.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
    };
    let target = async |row: &crate::apps::store::DeploymentRow| {
        crate::apps::rollback::proven_target(&**store, row)
            .await
            .unwrap()
            .map(|t| t.deployment.id)
    };
    let at = get(first).await.published_at.unwrap();
    let day = time::Duration::days(1);
    let mut row = get(second).await;
    row.published_at = Some(at + day - time::Duration::seconds(1));
    assert_eq!(target(&row).await, None);
    row.published_at = Some(at + day);
    assert_eq!(target(&row).await, Some(first));

    pass(w, second).await;
    let third = publish(w, app, PLAIN, &[]).await;
    let fourth = publish(w, app, PLAIN, &[]).await;
    let end = get(third).await.published_at.unwrap();
    let mut row = get(fourth).await;
    row.published_at = Some(end + day);
    assert_eq!(target(&row).await, Some(second));
    row.published_at = Some(end + day + time::Duration::seconds(1));
    assert_eq!(target(&row).await, None);
}

async fn run_cases(w: &World) {
    proof_and_baseline(w).await;
    crossed_publish(w).await;
    direct_barrier(w, false).await;
    direct_barrier(w, true).await;
    restored_database(w).await;
    age_limits(w).await;
}

#[tokio::test]
async fn rollback_safety_memory() {
    run_cases(&world_on(memory(), true).await).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn rollback_safety_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        let s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
        let mut w = world_on((s, crate::apps::AppParts::postgres(pool.clone())), true).await;
        crate::issues::install(&mut w.s, crate::issues::IssueParts::postgres(pool)).unwrap();
        run_cases(&w).await;
    })
    .await;
}
