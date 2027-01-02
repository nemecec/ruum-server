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

pub(super) async fn publish_ready(w: &World, app: NodeId, d: AppDeployment) -> Uuid {
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    // Twenty people used the release that this one replaces (card W-3e).
    let before = w.s.apps.store().get_app(w.team.id, app).await.unwrap();
    if let Some(before) = before.and_then(|a| a.live_deployment_id) {
        record_errors(w, app, before, 0, 0).await;
    }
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
        people: 20,
        error_people: upstream,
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

pub(super) async fn live(w: &World, app: NodeId) -> Uuid {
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
            .contains("Ruum goes back only to a version that is known to work")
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
    assert_eq!(deployment(live(w, app).await).await.published_from, Some(a));
}

/// A person went back across a change of the schema. The copy never ran before on this schema and
/// was live for a short time only, so the proof of its source does not count for it.
async fn person_goes_back(w: &World) {
    for (name, direct) in [("Back over direct", true), ("Back over publish", false)] {
        let app = w.app(w.data, name).await;
        let db = w.database(w.data, &format!("{name} data")).await;
        publish(w, app, PLAIN, &[]).await;
        let good = publish(w, app, &bound(db), &[]).await;
        pass(w, good).await;
        if direct {
            publish(w, app, &bound(db), &[]).await;
            w.s.databases
                .apply_migration(
                    &w.a(),
                    db,
                    ApplyMigration {
                        name: "0001_plants".into(),
                        up: PLANTS.into(),
                        approval_id: None,
                        data_classes: None,
                        dry_run: None,
                    },
                    "https://ruum.test",
                )
                .await
                .unwrap();
        } else {
            let files = [("0001_plants.sql", PLANTS)];
            publish(w, app, &yaml("db", db, "edit"), &files).await;
        }
        let force = PublishDeployment {
            force: !direct,
            ..Default::default()
        };
        let owner = w.a();
        let Published::Live(copy) =
            w.s.apps
                .publish_deployment(&owner, app, good, force, "https://ruum.test")
                .await
                .unwrap()
        else {
            panic!("expected a rollback");
        };
        let bad = publish(w, app, &bound(db), &[]).await;
        errors(w, app, bad, 5).await;
        tick(w).await;
        let row = watch(w, bad).await;
        assert_eq!(row.previous_deployment_id, copy.id);
        assert_eq!(row.state, RollbackWatchState::MigrationBlocked, "{name}");
        assert_eq!(live(w, app).await, bad);
    }
}

/// A server of the release before writes no reason, also with the setting off. Such a pass
/// proves nothing, however long the release was live.
async fn old_pass(w: &World) {
    let app = w.app(w.data, "Old pass").await;
    publish(w, app, PLAIN, &[]).await;
    let old = publish(w, app, PLAIN, &[]).await;
    assert!(
        w.s.apps
            .store()
            .resolve_rollback_watch(
                w.team.id,
                old,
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
    let bad = publish(w, app, PLAIN, &[]).await;
    errors(w, app, bad, 5).await;
    tick(w).await;
    assert_eq!(
        watch(w, bad).await.reason.as_deref(),
        Some("no_proven_release")
    );
    assert_eq!(live(w, app).await, bad);
    assert!(
        w.s.apps
            .live_databases(w.team.id, app)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Two rollbacks of two apps on the same two databases, a publish of one of them and a direct
/// migration at the same time: every one ends, and nothing is released across the migration.
async fn parallel(w: &World) {
    let (one, two) = (
        w.database(w.data, "Shared one").await,
        w.database(w.data, "Shared two").await,
    );
    let bound = |a: NodeId, b: NodeId| {
        format!(
            "runtime: static\nbindings:\n  a:\n    node: \"node:{a}\"\n    role: edit\n  \
             b:\n    node: \"node:{b}\"\n    role: edit\n"
        )
    };
    let mut apps = Vec::new();
    for (name, manifest) in [("Left", bound(one, two)), ("Right", bound(two, one))] {
        let app = w.app(w.data, name).await;
        publish(w, app, PLAIN, &[]).await;
        let good = publish(w, app, &manifest, &[]).await;
        pass(w, good).await;
        let bad = publish(w, app, &manifest, &[]).await;
        errors(w, app, bad, 5).await;
        assert_eq!(
            w.s.apps.live_databases(w.team.id, app).await.unwrap().len(),
            2
        );
        apps.push((app, manifest, good, bad));
    }
    let (left, manifest, _, left_bad) = &apps[0];
    let fix = w.run(&w.a(), *left, manifest, &[], None).await;
    assert_eq!(fix.state, DeploymentState::Ready, "{:?}", fix.stages);
    let owner = w.a();
    let (_, _, published, migrated) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(
            tick(w),
            tick(w),
            w.s.apps.publish_deployment(
                &owner,
                *left,
                fix.id,
                PublishDeployment::default(),
                "https://ruum.test",
            ),
            w.s.databases.apply_migration(
                &owner,
                two,
                ApplyMigration {
                    name: "0001_plants".into(),
                    up: PLANTS.into(),
                    approval_id: None,
                    data_classes: None,
                    dry_run: None,
                },
                "https://ruum.test",
            ),
        )
    })
    .await
    .expect("no lock waits for another one for ever");
    migrated.unwrap();
    // The person's publish is live, or it lost against the rollback with a clear conflict.
    let row = watch(w, *left_bad).await;
    let mut fixed = None;
    match published {
        Ok(Published::Live(d)) => {
            assert_eq!(live(w, *left).await, d.id);
            fixed = Some(d.id);
        }
        Ok(Published::ApprovalRequired(body)) => panic!("unexpected approval {body}"),
        Err(e) => {
            assert_eq!(e.to_api().code, crate::error::ErrorCode::Conflict);
            assert_eq!(row.state, RollbackWatchState::RolledBack);
        }
    }
    // Each rollback committed as a whole, was refused by the migration, or tries again.
    for (app, _, good, bad) in &apps {
        let row = watch(w, *bad).await;
        let now = live(w, *app).await;
        match row.state {
            RollbackWatchState::RolledBack => {
                let released =
                    w.s.apps
                        .store()
                        .get_deployment(w.team.id, *app, row.rolled_back_to_id.unwrap())
                        .await
                        .unwrap()
                        .unwrap();
                assert_eq!(released.published_from, Some(*good));
            }
            // The person's publish can come after Ruum decided to leave the release live.
            RollbackWatchState::MigrationBlocked => {
                assert!(now == *bad || Some(now) == fixed)
            }
            RollbackWatchState::Watching => assert_eq!(now, *bad),
            RollbackWatchState::Superseded => assert_ne!(now, *bad),
            other => panic!("{other:?}: {:?}", row.reason),
        }
    }
    // No lock stayed behind.
    for db in [one, two] {
        w.s.databases
            .deps()
            .store
            .lock_migrations(w.team.id, db, migrations::LOCK_WAIT)
            .await
            .unwrap()
            .release()
            .await;
    }
}

/// The journal is kept for 90 days. A migration that it gave up is older than a release that it
/// still has; for a release that it gave up too, the times decide, and a migration within a day
/// of the release proves nothing.
async fn forgotten_history(w: &World, pool: &sqlx::PgPool) {
    let days = time::Duration::days;
    let exec = async |sql: &'static str, id: Uuid, at: time::OffsetDateTime| {
        let mut tx = crate::journal::postgres::begin_tenant(pool, w.team.id)
            .await
            .unwrap();
        let n = sqlx::query(sql)
            .bind(w.team.id)
            .bind(id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .unwrap()
            .rows_affected();
        tx.commit().await.unwrap();
        assert!(n > 0, "{sql}");
    };
    // (the migration before the target's publish, the target's publish before now, the end)
    for (name, ran, target_age, end) in [
        (
            "Old migration",
            days(100),
            None,
            RollbackWatchState::RolledBack,
        ),
        (
            "Old target",
            days(2),
            Some(days(100)),
            RollbackWatchState::RolledBack,
        ),
        (
            "Unknown order",
            time::Duration::hours(1),
            Some(days(100)),
            RollbackWatchState::MigrationBlocked,
        ),
    ] {
        let app = w.app(w.data, name).await;
        let db = w.database(w.data, &format!("{name} data")).await;
        let bound =
            format!("runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n");
        w.s.databases
            .apply_migration(
                &w.a(),
                db,
                ApplyMigration {
                    name: "0001_plants".into(),
                    up: PLANTS.into(),
                    approval_id: None,
                    data_classes: None,
                    dry_run: None,
                },
                "https://ruum.test",
            )
            .await
            .unwrap();
        publish(w, app, PLAIN, &[]).await;
        let good = publish(w, app, &bound, &[]).await;
        pass(w, good).await;
        let published = crate::now() - target_age.unwrap_or_default();
        exec(
            "delete from journal where tenant_id = $1 and node_id = $2 \
             and type = 'database.migration_applied' and at < $3",
            db.0,
            crate::now() + days(1),
        )
        .await;
        exec(
            "update database_migrations set at = $3 where tenant_id = $1 and node_id = $2",
            db.0,
            published - ran,
        )
        .await;
        if target_age.is_some() {
            exec(
                "update app_deployments set published_at = $3 where tenant_id = $1 and id = $2",
                good,
                published,
            )
            .await;
            exec(
                "delete from journal where tenant_id = $1 and type = 'app.deployed' \
                 and data->>'deployment_id' = $2::text and at < $3",
                good,
                crate::now() + days(1),
            )
            .await;
        }
        let bad = publish(w, app, &bound, &[]).await;
        errors(w, app, bad, 5).await;
        tick(w).await;
        let row = watch(w, bad).await;
        assert_eq!(row.state, end, "{name}: {:?}", row.reason);
        if end == RollbackWatchState::MigrationBlocked {
            assert_eq!(live(w, app).await, bad);
            assert!(
                issue(w, &row)
                    .await
                    .contains("cannot tell which of the two")
            );
        }
    }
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
    // The clocks of two servers may differ by 45 minutes.
    let margin = time::Duration::minutes(45);
    let (long, recent) = (
        time::Duration::days(1) + margin,
        time::Duration::days(1) - margin,
    );
    let mut row = get(second).await;
    row.published_at = Some(at + long - time::Duration::seconds(1));
    assert_eq!(target(&row).await, None);
    row.published_at = Some(at + long);
    assert_eq!(target(&row).await, Some(first));

    pass(w, second).await;
    let third = publish(w, app, PLAIN, &[]).await;
    let fourth = publish(w, app, PLAIN, &[]).await;
    let end = get(third).await.published_at.unwrap();
    let mut row = get(fourth).await;
    row.published_at = Some(end + recent);
    assert_eq!(target(&row).await, Some(second));
    row.published_at = Some(end + recent + time::Duration::seconds(1));
    assert_eq!(target(&row).await, None);
}

async fn run_cases(w: &World) {
    proof_and_baseline(w).await;
    old_pass(w).await;
    crossed_publish(w).await;
    direct_barrier(w, false).await;
    direct_barrier(w, true).await;
    restored_database(w).await;
    age_limits(w).await;
}

/// Card W-3e: right before a release Ruum reads once from every database of the app. One that gives
/// no answer stops the release, and the watch goes on: the next try releases when it is back.
#[tokio::test]
async fn a_database_that_does_not_answer_stops_the_release() {
    let w = &world_on(memory(), true).await;
    let app = w.app(w.data, "Away").await;
    let db = w.database(w.data, "Away data").await;
    publish(w, app, PLAIN, &[]).await;
    let good = publish(w, app, &bound(db), &[]).await;
    pass(w, good).await;
    let bad = publish(w, app, &bound(db), &[]).await;
    errors(w, app, bad, 5).await;

    let deps = w.s.databases.deps();
    let row = deps.store.get(w.team.id, db).await.unwrap().unwrap();
    let engine = w.s.database_engines.get(row.engine).unwrap().clone();
    engine.drop_database(&row.database_ref()).await.unwrap();
    tick(w).await;
    let retry = watch(w, bad).await;
    assert_eq!(retry.state, RollbackWatchState::Watching);
    assert_eq!(retry.attempts, 1);
    assert!(retry.issue_node_id.is_none());
    assert_eq!(live(w, app).await, bad);

    let key =
        w.s.tenant_keys
            .engine_key(w.team.id, row.key_node_id)
            .await
            .unwrap();
    engine
        .create_database(
            &ruum_dbengine::NewDatabase {
                tenant_id: w.team.id.0,
                node_id: db.0,
                engine_version: "17".into(),
                extensions: Vec::new(),
                engine_name: Some(row.database_ref().engine_name),
            },
            &key,
        )
        .await
        .unwrap();
    let now = retry.next_attempt_at.unwrap() + time::Duration::seconds(1);
    let claimed =
        w.s.apps
            .store()
            .claim_rollback_watches(now, now + crate::apps::rollback::WATCH_LEASE, 10, 10)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.deployment_id == bad)
            .unwrap();
    assert!(matches!(
        evaluate_watch(&w.s, &claimed, &AutoRollbackConfig::default(), now)
            .await
            .unwrap(),
        WatchOutcome::RolledBack { .. }
    ));
    assert_ne!(live(w, app).await, bad);
}

/// Card W-3f1: an app that fails at its start while its database gives no answer did not fail by
/// itself. With the database there, the same end is a failure of the app.
#[tokio::test]
async fn a_start_check_blames_no_app_whose_database_is_away() {
    use crate::apps::sandboxes::{Locator, SandboxDirectory, SpecMaker};
    use crate::apps::store::{Environment, Release, ReleaseKind, conformance};
    use crate::runtime::program::{Step, command};
    use crate::runtime::{self, MemoryDriver, MemoryRegistry, MemoryUsage};
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut w = world_on(memory(), true).await;
    let app = w.app(w.data, "Checked").await;
    let db = w.database(w.data, "Checked data").await;
    // The binding of the live version is there; the next version is a server with the same one.
    let before = publish(&w, app, &bound(db), &[]).await;
    let mut next = conformance::deployment(app, Environment::Live, DeploymentState::Live);
    let id = next.id;
    next.manifest = Some(serde_json::json!({
        "runtime": "node22",
        "bindings": { "db": { "node": format!("node:{db}"), "role": "edit" } },
    }));
    let release = Release {
        kind: ReleaseKind::Publish,
        expected_live: Some(before),
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 0,
        rollback: None,
    };
    let store = w.s.apps.store();
    store.release(&w.a(), next, release).await.unwrap();

    let row = w.s.databases.deps().store.get(w.team.id, db).await;
    let row = row.unwrap().unwrap();
    let engine = w.s.database_engines.get(row.engine).unwrap().clone();
    let away = Arc::new(AtomicBool::new(false));
    let (gone, registry) = (away.clone(), MemoryRegistry::new());
    let driver = MemoryDriver::new(registry.clone(), Arc::new(MemoryUsage::new()));
    let image = runtime::OciDigest::of(b"a server that ends");
    let spec: SpecMaker = Arc::new(move |d| {
        let identity = runtime::WorkloadIdentity {
            tenant: d.tenant_id,
            app: d.app_node_id,
            deployment: d.id,
            environment: runtime::Environment::Live,
        };
        registry.push(&identity, &image);
        let spec = runtime::WorkloadSpec {
            identity,
            kind: runtime::WorkloadKind::Service(runtime::ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: runtime::ImageRef::Oci(image.clone()),
            command: command(&[Step::Exit(1)]),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: runtime::SecretValue::new("start-check-token"),
            limits: runtime::Limits {
                cpu_millis: 250,
                memory_bytes: 64 << 20,
                disk_bytes: 64 << 20,
            },
            routes: Vec::new(),
            egress_allow: None,
        };
        let (engine, database) = (engine.clone(), row.database_ref());
        let gone = gone.load(Ordering::SeqCst);
        Box::pin(async move {
            // It goes away while the app starts.
            if gone {
                engine.drop_database(&database).await.unwrap();
            }
            Some(spec)
        })
    });
    let nowhere: Locator = Arc::new(|_: &crate::runtime::InstanceStatus| None);
    let directory =
        SandboxDirectory::new(w.s.run_gate(), Arc::new(driver), nowhere).with_spec_maker(spec);
    w.s.sandboxes = Some(Arc::new(directory));
    w.s.apps.set_start_checks(true);
    w.s.apps
        .start_checks
        .set_times(crate::apps::rollback::check::Times {
            after_publish: time::Duration::ZERO,
            every: time::Duration::ZERO,
            ..Default::default()
        });
    for (gone, result, starts, failures) in [(false, "failed", 1, 1), (true, "unknown", 2, 1)] {
        away.store(gone, Ordering::SeqCst);
        tick(&w).await;
        w.s.apps.background_idle().await;
        let found = watch(&w, id).await;
        assert_eq!(found.check_result.as_deref(), Some(result));
        assert_eq!(
            (found.check_starts, found.check_failures),
            (starts, failures)
        );
    }
    assert_eq!(live(&w, app).await, id);
}

#[tokio::test]
async fn rollback_safety_memory() {
    run_cases(&world_on(memory(), true).await).await;
}

fn bound(db: NodeId) -> String {
    format!("runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n")
}

/// The live release moved a binding to a database that the target never ran on, for example a
/// copy of a database that was restored: the target does not go live there, also when that
/// database is older than the target (a copy fills later). A database that the target does not
/// use is no obstacle.
async fn new_database(w: &World) {
    let old = w.database(w.data, "Before").await;
    let new = w.database(w.data, "Copy").await;
    let moved = w.app(w.data, "Moved").await;
    publish(w, moved, PLAIN, &[]).await;
    let good = publish(w, moved, &bound(old), &[]).await;
    pass(w, good).await;
    let plain = w.app(w.data, "First database").await;
    publish(w, plain, PLAIN, &[]).await;
    let plain_good = publish(w, plain, PLAIN, &[]).await;
    pass(w, plain_good).await;

    let bad = publish(w, moved, &bound(new), &[]).await;
    errors(w, moved, bad, 5).await;
    let plain_bad = publish(w, plain, &bound(new), &[]).await;
    errors(w, plain, plain_bad, 5).await;
    tick(w).await;
    let row = watch(w, bad).await;
    assert_eq!(row.state, RollbackWatchState::MigrationBlocked);
    assert_eq!(
        row.reason.as_deref(),
        Some(migrations::ROLLBACK_HISTORY_UNPROVEN)
    );
    assert_eq!(live(w, moved).await, bad);
    assert!(
        issue(w, &row)
            .await
            .contains("got another database after the older version was live")
    );
    assert_eq!(
        watch(w, plain_bad).await.state,
        RollbackWatchState::RolledBack
    );

    // Two bindings that swapped their databases: the target ran on both, but not under these
    // names. With the names that it had, it goes live again.
    let two = |db: NodeId, aux: NodeId| {
        format!(
            "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n  \
             aux:\n    node: \"node:{aux}\"\n    role: edit\n"
        )
    };
    for (name, swap) in [("Swapped", true), ("Kept", false)] {
        let app = w.app(w.data, name).await;
        publish(w, app, PLAIN, &[]).await;
        let good = publish(w, app, &two(old, new), &[]).await;
        pass(w, good).await;
        let next = if swap { two(new, old) } else { two(old, new) };
        let bad = publish(w, app, &next, &[]).await;
        errors(w, app, bad, 5).await;
        tick(w).await;
        let row = watch(w, bad).await;
        if swap {
            assert_eq!(row.state, RollbackWatchState::MigrationBlocked);
            assert_eq!(
                row.reason.as_deref(),
                Some(migrations::ROLLBACK_HISTORY_UNPROVEN)
            );
            assert_eq!(live(w, app).await, bad);
        } else {
            assert_eq!(row.state, RollbackWatchState::RolledBack);
        }
    }
}

/// The release that made a row decides whether the target had it, not a time.
async fn database_of_older_release(w: &World, pool: Option<&sqlx::PgPool>) {
    let old = w.database(w.data, "Before").await;
    let new = w.database(w.data, "Other").await;
    // The target got its database from a release before it: it still has it.
    let app = w.app(w.data, "Inherited").await;
    publish(w, app, PLAIN, &[]).await;
    publish(w, app, &bound(old), &[]).await;
    let good = publish(w, app, &bound(old), &[]).await;
    pass(w, good).await;
    let bad = publish(w, app, &bound(old), &[]).await;
    errors(w, app, bad, 5).await;
    tick(w).await;
    assert_eq!(watch(w, bad).await.state, RollbackWatchState::RolledBack);

    // The target moved away from a database, and the live release went back to it. The server that
    // published the target had a slow clock: the row that its publish ended seems to end later.
    let app = w.app(w.data, "Back").await;
    publish(w, app, PLAIN, &[]).await;
    publish(w, app, &bound(new), &[]).await;
    let good = publish(w, app, &bound(old), &[]).await;
    pass(w, good).await;
    if let Some(pool) = pool {
        let mut tx = crate::journal::postgres::begin_tenant(pool, w.team.id)
            .await
            .unwrap();
        for sql in [
            "update app_deployments set published_at = published_at - interval '1 minute' \
             where tenant_id = $1 and id = $2",
            "update app_rollback_watches set published_at = published_at - interval '1 minute' \
             where tenant_id = $1 and deployment_id = $2",
        ] {
            let done = sqlx::query(sql)
                .bind(w.team.id)
                .bind(good)
                .execute(&mut *tx)
                .await
                .unwrap();
            assert_eq!(done.rows_affected(), 1);
        }
        tx.commit().await.unwrap();
    }
    let bad = publish(w, app, &bound(new), &[]).await;
    errors(w, app, bad, 5).await;
    tick(w).await;
    let row = watch(w, bad).await;
    assert_eq!(row.state, RollbackWatchState::MigrationBlocked);
    assert_eq!(
        row.reason.as_deref(),
        Some(migrations::ROLLBACK_HISTORY_UNPROVEN)
    );
    assert_eq!(live(w, app).await, bad);
}

#[tokio::test]
async fn person_goes_back_memory() {
    person_goes_back(&world_on(memory(), true).await).await;
}

#[tokio::test]
async fn new_database_memory() {
    new_database(&world_on(memory(), true).await).await;
    database_of_older_release(&world_on(memory(), true).await, None).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_database_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        new_database(&pg_world(pool).await).await;
    })
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn person_goes_back_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        person_goes_back(&pg_world(pool).await).await;
    })
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_database_of_older_release_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        database_of_older_release(&pg_world(pool.clone()).await, Some(&pool)).await;
    })
    .await;
}

#[tokio::test]
async fn parallel_rollbacks_memory() {
    parallel(&world_on(memory(), true).await).await;
}

/// The world of [`run_cases`] on Postgres.
async fn pg_world(pool: sqlx::PgPool) -> World {
    let s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
    let mut w = world_on((s, crate::apps::AppParts::postgres(pool.clone())), true).await;
    crate::issues::install(&mut w.s, crate::issues::IssueParts::postgres(pool)).unwrap();
    w
}

#[sqlx::test(migrations = "../../migrations")]
async fn rollback_safety_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        run_cases(&pg_world(pool).await).await;
    })
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn parallel_rollbacks_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        parallel(&pg_world(pool).await).await;
    })
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn forgotten_history_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        forgotten_history(&pg_world(pool.clone()).await, &pool).await;
    })
    .await;
}

/// Every order of a change and the target's release, with and without their journal entries.
#[test]
fn the_history_decides_only_on_proof() {
    use migrations::{RollbackPoint, SchemaChange, SchemaHistory, SchemaSince, schema_since};
    let published_at = crate::now();
    let node = NodeId(Uuid::now_v7());
    let runs = json!([
        { "database_id": node, "name": "own", "status": "applied" },
        { "database_id": node, "name": "planned", "status": "pending" },
        { "database_id": Uuid::now_v7(), "name": "elsewhere", "status": "applied" },
    ]);
    let point = RollbackPoint {
        app: NodeId(Uuid::now_v7()),
        deployment: Uuid::now_v7(),
        published_at,
        runs: &runs,
    };
    let hour = time::Duration::hours(1);
    use SchemaSince::{Changed, Unchanged, Unproven};
    for (name, before, seq, release_seq, want) in [
        // The journal decides, whatever the clocks say.
        ("x", -hour, Some(1), Some(2), Unchanged),
        ("own", hour * 48, Some(3), Some(2), Changed),
        // It gave up the release and still has the change.
        ("own", hour * 48, Some(3), None, Changed),
        // It has no entry of the change.
        ("x", hour * 25, None, Some(2), Unchanged),
        ("x", hour * 25, None, None, Unchanged),
        ("x", hour * 24, None, None, Unproven),
        ("x", hour, None, Some(2), Unproven),
        ("own", hour, None, None, Unchanged),
        ("planned", hour, None, None, Unproven),
        ("elsewhere", hour, None, None, Unproven),
        ("own", -hour, None, None, Changed),
    ] {
        let history = SchemaHistory {
            release_seq,
            changes: vec![SchemaChange {
                name: Some(name.into()),
                at: published_at - before,
                seq,
            }],
        };
        assert_eq!(
            schema_since(&history, node, point),
            want,
            "{name} {before} {seq:?} {release_seq:?}"
        );
    }
    assert_eq!(
        schema_since(&SchemaHistory::default(), node, point),
        Unchanged
    );
}
