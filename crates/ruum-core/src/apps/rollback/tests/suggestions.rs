//! A suggestion to go back (card W-3s): a mark on the watch with an issue and an event of its
//! own. The watch goes on.

use super::*;
use crate::authz::Role;
use crate::journal::feed;
use crate::sharing::Grantee;
use crate::tenants::MemberRole;

/// A signal that is no proof.
fn hint() -> RollbackTrigger {
    RollbackTrigger::Unhealthy { consecutive: 1 }
}

impl World {
    async fn suggest(&self, deployment: Uuid, target: Option<Uuid>) {
        let watch = self.watch_of(deployment).await;
        let blocked_by = target.is_none().then_some(SuggestionBlock::NoProvenRelease);
        assert_eq!(
            suggest(&self.s, &watch, &hint(), target, blocked_by, crate::now())
                .await
                .unwrap(),
            WatchOutcome::StillWatching
        );
    }

    async fn suggestions(&self, app: NodeId) -> Vec<crate::journal::JournalEntry> {
        self.s
            .journal
            .node_entries(
                &self.o(),
                app,
                i64::MAX,
                &[EventType::AppRollbackSuggested],
                10,
            )
            .await
            .unwrap()
    }

    async fn issue_body(&self, id: NodeId) -> String {
        let issue = self.s.issues.get(&self.s, &self.o(), id).await.unwrap();
        assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
        issue.content.body
    }

    /// `App.release_watch` as the owner reads it.
    async fn release_watch(&self, app: NodeId) -> Option<ReleaseWatch> {
        self.s.apps.get(&self.o(), app).await.unwrap().release_watch
    }

    async fn set_enabled(&self, app: NodeId, enabled: bool) {
        self.s
            .apps
            .update_settings(
                &self.o(),
                app,
                SettingsInput {
                    auto_rollback: Some(RollbackInput {
                        enabled: Some(enabled),
                        error_rate_factor: None,
                    }),
                    ..SettingsInput::default()
                },
                None,
            )
            .await
            .unwrap();
    }
}

async fn tick(w: &World) -> RollbackRound {
    evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap()
}

/// Runs `check` on the in-memory services and on Postgres.
macro_rules! on_both_stores {
    ($memory:ident, $postgres:ident, $check:ident) => {
        #[tokio::test]
        async fn $memory() {
            $check(&world().await).await;
        }

        #[sqlx::test(migrations = "../../migrations")]
        async fn $postgres(
            _opts: sqlx::postgres::PgPoolOptions,
            connect: sqlx::postgres::PgConnectOptions,
        ) {
            crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
                let s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
                let mut w = world_on(s, AppParts::postgres(pool.clone())).await;
                crate::issues::install(&mut w.s, crate::issues::IssueParts::postgres(pool))
                    .unwrap();
                $check(&w).await;
            })
            .await;
        }
    };
}

on_both_stores!(
    a_suggestion_does_not_stop_a_later_rollback,
    a_suggestion_does_not_stop_a_later_rollback_on_postgres,
    later_rollback
);

/// A watch with a mark still rolls back on a later signal, and then both issues exist.
async fn later_rollback(w: &World) {
    let app = w.app("hint-then-proof").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    w.record(
        app,
        v1.id,
        crate::now() - time::Duration::minutes(5),
        100,
        0,
        50,
        0,
    )
    .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let seen = w.release_watch(app).await.unwrap();
    assert_eq!((seen.deployment_id, seen.state), (v2.id, "watching"));
    assert_eq!((seen.signal, seen.issue_id), (None, None));

    w.suggest(v2.id, Some(v1.id)).await;
    let marked = w.watch_of(v2.id).await;
    assert_eq!(marked.state, RollbackWatchState::Watching);
    let advice = marked.suggestion_issue_id.expect("the suggestion's issue");
    assert!(marked.issue_node_id.is_none());
    let body = w.issue_body(advice).await;
    assert!(
        body.contains("left it live") && body.contains(&v1.id.to_string()),
        "{body}"
    );
    let entries = w.suggestions(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor.actor.id, PrincipalId(app.0));
    assert_eq!(entries[0].actor.on_behalf_of, None);
    assert_eq!(
        entries[0].data,
        json!({
            "deployment_id": v2.id, "target_deployment_id": v1.id, "signal": "unhealthy",
            "blocked_by": null,
        })
    );
    let seen = w.release_watch(app).await.unwrap();
    assert_eq!(seen.state, "suggested");
    assert_eq!(seen.signal.as_deref(), Some("unhealthy"));
    assert_eq!(seen.target_deployment_id, Some(v1.id));
    assert_eq!(seen.issue_id, Some(advice));

    // One suggestion per watch.
    w.suggest(v2.id, None).await;
    assert_eq!(w.suggestions(app).await.len(), 1);
    assert_eq!(tick(w).await.still_watching, 1);
    assert_eq!(w.live_id(app).await, Some(v2.id));

    // Now the proof.
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    assert_eq!(tick(w).await.rolled_back, 1);
    let ended = w.watch_of(v2.id).await;
    assert_eq!(ended.state, RollbackWatchState::RolledBack);
    assert_eq!(ended.suggestion_issue_id, Some(advice));
    let report = ended.issue_node_id.expect("the rollback's issue");
    assert_ne!(report, advice);
    assert!(
        w.issue_body(report)
            .await
            .contains("rolled back deployment")
    );
    let seen = w.release_watch(app).await.unwrap();
    assert_eq!((seen.deployment_id, seen.state), (v2.id, "rolled_back"));
    assert_eq!(seen.signal.as_deref(), Some("error_rate"));
    assert_eq!(seen.target_deployment_id, Some(v1.id));
    assert_eq!(seen.issue_id, Some(report));

    // Another version goes live: nothing to say about the old one.
    let v3 = w.publish_static(app, "v3", "<h1>v3</h1>").await;
    assert_eq!(w.release_watch(app).await.unwrap().deployment_id, v3.id);
    w.prove(v3.id).await;
    assert_eq!(w.release_watch(app).await, None);
}

on_both_stores!(
    a_lost_suggestion_issue_opens_while_the_watch_watches,
    a_lost_suggestion_issue_opens_while_the_watch_watches_on_postgres,
    lost_issue
);

/// A lost issue of a suggestion opens on a later tick while the watch still watches, and the end of
/// the window gives `rollback_blocked` with the reason `suggested` and no second issue.
async fn lost_issue(w: &World) {
    let app = w.app("lost-suggestion").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let watch = w.watch_of(v2.id).await;
    // The mark as `suggest` writes it, without the issue.
    let mut plan = IssuePlan::new(
        IssueKind::Suggested { blocked_by: None },
        Some(&hint()),
        &watch,
    );
    plan.restored_from = Some(v1.id);
    let store = w.s.apps.store();
    let value = plan.value().unwrap();
    let suggestion = RollbackSuggestion {
        signal: RollbackSignal::Unhealthy,
        target: Some(v1.id),
        blocked_by: None,
        plan: &value,
    };
    assert!(
        store
            .suggest_rollback(w.team.id, v2.id, None, crate::now(), suggestion)
            .await
            .unwrap()
    );
    assert!(w.watch_of(v2.id).await.suggestion_issue_id.is_none());
    assert_eq!(tick(w).await.still_watching, 1);
    let opened = w
        .watch_of(v2.id)
        .await
        .suggestion_issue_id
        .expect("the issue on a later tick");
    assert!(w.issue_body(opened).await.contains(&v1.id.to_string()));
    tick(w).await;
    let watch = w.watch_of(v2.id).await;
    assert_eq!(watch.suggestion_issue_id, Some(opened));

    let outcome = evaluate_watch(
        &w.s,
        &watch,
        &AutoRollbackConfig::default(),
        watch.watch_until,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        WatchOutcome::Suggested {
            issue_node_id: Some(opened)
        }
    );
    let ended = w.watch_of(v2.id).await;
    assert_eq!(ended.state, RollbackWatchState::RollbackBlocked);
    assert_eq!(ended.reason.as_deref(), Some("suggested"));
    assert_eq!(ended.issue_node_id, Some(opened));
    assert_eq!(w.live_id(app).await, Some(v2.id));
    let seen = w.release_watch(app).await.unwrap();
    assert_eq!((seen.state, seen.issue_id), ("suggested", Some(opened)));

    // Such a release proves nothing, also when a server of the release before, which does not know
    // the mark, let its watch pass.
    let v3 = w.publish_static(app, "v3", "<h1>v3</h1>").await;
    w.suggest(v3.id, None).await;
    assert!(
        store
            .resolve_rollback_watch(
                w.team.id,
                v3.id,
                None,
                RollbackWatchState::Passed,
                crate::now(),
                Some(PASSED_CLEAN),
                None,
                None,
            )
            .await
            .unwrap()
    );
    let v3 = store
        .get_deployment(w.team.id, app, v3.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!proven(&**store, &v3, crate::now()).await.unwrap());
}

/// The setting off gives no suggestion, also when the watcher read it as on.
#[tokio::test]
async fn the_setting_off_gives_no_suggestion() {
    let w = world().await;
    let app = w.app("no-advice").await;
    w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.set_enabled(app, false).await;
    w.suggest(v2.id, None).await;
    let watch = w.watch_of(v2.id).await;
    assert_eq!(
        (watch.suggested_at, watch.suggestion_issue_id),
        (None, None)
    );
    assert!(w.suggestions(app).await.is_empty());
    w.prove(v2.id).await;
    assert_eq!(
        w.watch_of(v2.id).await.reason.as_deref(),
        Some("setting_off")
    );
}

/// `App.release_watch` and `app.rollback_suggested` need `edit` on the app.
#[tokio::test]
async fn a_suggestion_reaches_only_people_with_edit() {
    let w = world().await;
    let guest =
        w.s.identity
            .upsert_from_login(&login("guest"))
            .await
            .unwrap();
    let (_, token) =
        w.s.tenants
            .invite(&w.o(), guest.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    w.s.sharing
        .add_grant(&w.o(), w.folder, Grantee::User { id: guest.id }, Role::View)
        .await
        .unwrap();
    let app = w.app("advice").await;
    w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.suggest(v2.id, None).await;

    let viewer = ctx(w.team.id, guest.id);
    assert_eq!(
        w.s.apps.get(&viewer, app).await.unwrap().release_watch,
        None
    );
    assert!(w.release_watch(app).await.is_some());
    for (who, sees) in [(w.o(), true), (viewer, false)] {
        let access = feed::ServicesAccess {
            services: &w.s,
            ctx: &who,
        };
        let changes = feed::list_changes(
            &*w.s.journal,
            &access,
            &who,
            feed::ChangesQuery {
                after: None,
                limit: Some(200),
                wait: Duration::ZERO,
                node: None,
            },
        )
        .await
        .unwrap();
        let has = |event| changes.items.iter().any(|e| e.event == event);
        assert!(has(EventType::AppDeployed));
        assert_eq!(has(EventType::AppRollbackSuggested), sees);
    }
}
