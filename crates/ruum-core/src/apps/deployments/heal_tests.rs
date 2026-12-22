//! Lost app images come back without their owner (card APP-HEAL, backlog T-288): the memory
//! builder pushes into the memory registry, which is also the service's image registry; a test
//! deletes an image there as a lost registry volume would.

use super::*;
use crate::apps::image_heal::{HealAnswer, HealOutcome, ImageLossNotice, IssueNotice};
use crate::apps::store::{HealBegin, HealState, HealTrigger, ImageHeal};
use crate::runtime::WorkloadIdentity;
use crate::runtime::images::ImageRegistry;

impl World {
    /// The live release of `app`.
    async fn live_row(&self, app: NodeId) -> DeploymentRow {
        let store = self.s.apps.store();
        let id = store
            .get_app(self.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id
            .expect("a live deployment");
        store
            .get_deployment(self.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
    }

    /// The rebuilds of `deployment`, newest first, once the newest one ended (at most 5 s).
    async fn heals_ended(&self, deployment: Uuid) -> Vec<ImageHeal> {
        for _ in 0..500 {
            let heals = self
                .s
                .apps
                .store()
                .image_heals(self.team.id, deployment)
                .await
                .unwrap();
            if heals.first().is_some_and(|h| h.state != HealState::Running) {
                return heals;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the rebuild did not end");
    }
}

/// Deletes the image of `row` from the registry (a lost registry volume).
async fn lose(registry: &MemoryRegistry, row: &DeploymentRow) -> OciDigest {
    let digest = OciDigest::parse(row.image_digest.as_deref().unwrap()).unwrap();
    let repo = ImageRepo {
        tenant: row.tenant_id,
        app: row.app_node_id,
    };
    assert!(registry.delete(repo, &digest).await.unwrap());
    assert!(
        !ImageRegistry::contains(registry, repo, &digest)
            .await
            .unwrap()
    );
    digest
}

/// A notice that records what it was told and answers with one issue node.
#[derive(Default)]
struct Told {
    heals: std::sync::Mutex<Vec<ImageHeal>>,
    node: std::sync::OnceLock<NodeId>,
}

#[async_trait::async_trait]
impl ImageLossNotice for Told {
    async fn tell(&self, heal: &ImageHeal) -> Result<Option<NodeId>> {
        self.heals.lock().unwrap().push(heal.clone());
        Ok(Some(*self.node.get_or_init(NodeId::new)))
    }
}

/// The live image of an app is lost: the start's hook begins a rebuild from the release's
/// stored archive, as the app, and the release names an image the registry holds again, under
/// the release's own tag. The audit row says what started it and what it did. A second request
/// finds the image there and begins nothing.
#[tokio::test]
async fn a_lost_live_image_is_rebuilt_from_the_stored_source() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let lost = lose(&registry, &live).await;
    assert_eq!(
        w.s.apps.request_image_heal(&live, HealTrigger::Start).await,
        HealAnswer::Rebuilding
    );
    let heals = w.heals_ended(live.id).await;
    assert_eq!(heals.len(), 1);
    let h = &heals[0];
    assert_eq!(h.state, HealState::Done, "{h:?}");
    assert_eq!(h.trigger, HealTrigger::Start);
    assert_eq!(h.old_digest, lost.to_string());
    let now = w.live_row(app).await;
    let digest = OciDigest::parse(now.image_digest.as_deref().unwrap()).unwrap();
    assert_eq!(h.new_digest.as_deref(), Some(digest.as_str()));
    let repo = ImageRepo { tenant: t, app };
    assert!(
        ImageRegistry::contains(&*registry, repo, &digest)
            .await
            .unwrap()
    );
    // The release's own tag names it, so the sweep keeps it with the release.
    assert!(
        registry
            .tagged(repo)
            .await
            .unwrap()
            .iter()
            .any(|i| i.digest == digest && i.deployment() == Some(live.id)),
        "the rebuilt image carries the release's tag"
    );
    // Built from the same archive (the memory builder's digest is the archive's hash).
    assert_eq!(digest, lost);
    // Nothing more to do; a sweep keeps it.
    assert_eq!(
        w.s.apps.request_image_heal(&now, HealTrigger::Start).await,
        HealAnswer::Present
    );
    w.s.apps.sweep_images(t).await.unwrap();
    w.s.apps.sweep_images(t).await.unwrap();
    assert!(
        ImageRegistry::contains(&*registry, repo, &digest)
            .await
            .unwrap()
    );
    assert_eq!(
        w.s.apps
            .store()
            .image_heals(t, live.id)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// The registry decides, never the start's error alone: an image that is there begins nothing,
/// and a preview (not a release) is never rebuilt by the platform.
#[tokio::test]
async fn only_a_release_whose_image_the_registry_lacks_is_rebuilt() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    assert_eq!(
        w.s.apps.request_image_heal(&live, HealTrigger::Start).await,
        HealAnswer::Present
    );
    assert!(
        w.s.apps
            .store()
            .image_heals(t, live.id)
            .await
            .unwrap()
            .is_empty()
    );
    let open = w.server_preview(app, "open").await;
    let preview =
        w.s.apps
            .store()
            .get_deployment(t, app, open.id)
            .await
            .unwrap()
            .unwrap();
    lose(&registry, &preview).await;
    assert_eq!(
        w.s.apps
            .request_image_heal(&preview, HealTrigger::Start)
            .await,
        HealAnswer::NotPossible
    );
    assert!(
        w.s.apps
            .store()
            .image_heals(t, open.id)
            .await
            .unwrap()
            .is_empty()
    );
}

/// The release's source is gone too: the rebuild ends `source_gone`, the image stays lost, the
/// owner is told once (the issue is linked to the audit row), and no rebuild begins again.
#[tokio::test]
async fn a_lost_image_whose_source_is_gone_tells_the_owner_once() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let lost = lose(&registry, &live).await;
    // The stored archive is gone (its chunks).
    let m = crate::blobs::Manifest::decode(
        crate::blobs::ManifestFormat::ChunksV1,
        &live.archive.chunks,
    )
    .unwrap();
    for c in &m.chunks {
        w.s.blobs.delete_chunk(t, c.hash).await.unwrap();
    }
    let told = Arc::new(Told::default());
    w.s.apps.set_image_loss_notice(told.clone());
    assert_eq!(
        w.s.apps.request_image_heal(&live, HealTrigger::Start).await,
        HealAnswer::Rebuilding
    );
    let heals = w.heals_ended(live.id).await;
    let h = &heals[0];
    assert_eq!(h.state, HealState::SourceGone, "{h:?}");
    assert_eq!(h.reason.as_deref(), Some("source_gone"));
    assert_eq!(h.issue_node_id, told.node.get().copied());
    {
        let said = told.heals.lock().unwrap();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].state, HealState::SourceGone);
        assert_eq!(said[0].deployment_id, live.id);
    }
    // Nothing comes back, and nothing begins again; the owner is not told twice.
    assert_eq!(
        w.live_row(app).await.image_digest.as_deref(),
        Some(lost.as_str())
    );
    assert!(
        !ImageRegistry::contains(&*registry, ImageRepo { tenant: t, app }, &lost)
            .await
            .unwrap()
    );
    assert_eq!(
        w.s.apps.request_image_heal(&live, HealTrigger::Start).await,
        HealAnswer::SourceGone
    );
    assert_eq!(told.heals.lock().unwrap().len(), 1);
    assert_eq!(
        w.s.apps
            .store()
            .image_heals(t, live.id)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// The server's notice files one monitoring issue per release, with the app as actor, in the
/// app's monitoring folder; a second notice finds the same issue.
#[tokio::test]
async fn the_owner_is_told_by_an_issue_of_the_app() {
    let (w, _registry) = image_world(roomy()).await;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let heal = ImageHeal {
        tenant_id: w.team.id,
        id: Uuid::now_v7(),
        app_node_id: app,
        deployment_id: live.id,
        trigger: HealTrigger::Start,
        state: HealState::SourceGone,
        old_digest: live.image_digest.clone().unwrap(),
        new_digest: None,
        reason: Some("source_gone".into()),
        started_at: crate::now(),
        ended_at: Some(crate::now()),
        claim_token: Uuid::now_v7(),
        issue_node_id: None,
    };
    let notice = IssueNotice::new(w.s.clone());
    let issue = notice.tell(&heal).await.unwrap().expect("an issue");
    assert_eq!(notice.tell(&heal).await.unwrap(), Some(issue));
    let got = w.s.issues.get(&w.s, &w.o(), issue).await.unwrap();
    assert_eq!(got.content.source, crate::issues::IssueSource::Monitoring);
    assert_eq!(got.content.links.app_id, Some(app));
    assert_eq!(got.content.links.deployment_id, Some(live.id));
    assert_eq!(
        got.node.created_by.actor.kind,
        crate::actor::PrincipalKind::App
    );
    assert_eq!(got.node.created_by.on_behalf_of, None);
}

/// A rollback to a release whose image is lost answers `409` (`image_rebuilding`) and begins
/// the rebuild; once it is back, the same rollback goes live.
#[tokio::test]
async fn a_rollback_to_a_lost_image_rebuilds_it_first() {
    let (w, registry) = image_world(roomy()).await;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let first = w.live_row(app).await;
    let v2 = w.server_preview(app, "v2").await;
    w.publish(&w.m(), app, v2.id).await.unwrap();
    lose(&registry, &first).await;
    let err = w.publish(&w.m(), app, first.id).await.unwrap_err();
    match &err {
        Error::Api(a) => {
            assert_eq!(a.code, ErrorCode::Conflict, "{err:?}");
            assert_eq!(
                a.details.as_deref().and_then(|d| d.get("reason")),
                Some(&serde_json::json!("image_rebuilding")),
                "{err:?}"
            );
        }
        other => panic!("a conflict, got {other:?}"),
    }
    let heals = w.heals_ended(first.id).await;
    assert_eq!(heals[0].state, HealState::Done, "{:?}", heals[0]);
    assert_eq!(heals[0].trigger, HealTrigger::Release);
    w.publish(&w.m(), app, first.id).await.unwrap();
}

/// The sweep's own inventory finds the lost image of the live release (its tenant still has a
/// repository: an open preview's) and begins its rebuild.
#[tokio::test]
async fn the_sweep_finds_a_lost_release_image() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let _open = w.server_preview(app, "open").await;
    let live = w.live_row(app).await;
    lose(&registry, &live).await;
    // The preview that built it ended long ago: only the release names the digest.
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(r.rebuilding, 1, "{r:?}");
    let heals = w.heals_ended(live.id).await;
    assert_eq!(heals[0].state, HealState::Done, "{:?}", heals[0]);
    assert_eq!(heals[0].trigger, HealTrigger::Sweep);
    // Paused (a one-shot command's process): nothing begins.
    lose(&registry, &w.live_row(app).await).await;
    w.s.apps.pause_background_heals();
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(r.rebuilding, 0, "{r:?}");
}

/// A rebuild pushed its image and stopped before the release named it (a server that crashed
/// between the two): the next rebuild adopts the image under the release's own tag and builds
/// nothing, since the push user could never move that tag (Kimi review of APP-HEAL).
#[tokio::test]
async fn an_image_a_stopped_rebuild_pushed_is_adopted() {
    let (w, registry) = image_world(roomy()).await;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let lost = lose(&registry, &live).await;
    // Another digest than a build of the archive gives, so a build would show.
    let pushed = OciDigest::of(b"pushed by the stopped rebuild");
    registry.push(
        &WorkloadIdentity {
            tenant: live.tenant_id,
            app,
            deployment: live.id,
            environment: crate::runtime::Environment::Live,
        },
        &pushed,
    );
    assert_ne!(pushed, lost);
    let out =
        w.s.apps
            .heal_image_now(&live, HealTrigger::Start)
            .await
            .expect("a rebuild begins");
    assert_eq!(
        out,
        HealOutcome::Done {
            digest: pushed.to_string()
        }
    );
    assert_eq!(
        w.live_row(app).await.image_digest.as_deref(),
        Some(pushed.as_str())
    );
}

/// No image outlives its app: the purge waits while a rebuild of the app runs, and a rebuild
/// whose release is gone at its end deletes what it pushed (Kimi review of APP-HEAL).
#[tokio::test]
async fn a_purge_and_a_rebuild_leave_no_image() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let lost = lose(&registry, &live).await;
    let store = w.s.apps.store();
    let HealBegin::Started(heal) = store
        .begin_image_heal(
            t,
            app,
            live.id,
            HealTrigger::Start,
            lost.as_str(),
            crate::apps::image_heal::heal_bound(),
            1,
        )
        .await
        .unwrap()
    else {
        panic!("a rebuild begins");
    };
    match w.s.apps.erase_app_images(t, app).await.unwrap_err() {
        Error::Api(e) => {
            assert_eq!(e.code, ErrorCode::Conflict);
            assert!(e.message.contains("rebuild"), "{}", e.message);
        }
        e => panic!("a conflict, got {e:?}"),
    }
    // The rows go anyway (a purge that did not see the rebuild), then the rebuild pushes.
    store.remove_app(t, app).await.unwrap();
    let pushed = OciDigest::of(b"pushed after the purge");
    registry.push(
        &WorkloadIdentity {
            tenant: t,
            app,
            deployment: live.id,
            environment: crate::runtime::Environment::Live,
        },
        &pushed,
    );
    assert_eq!(
        w.s.apps.adopt(&live, &heal, pushed.clone()).await,
        HealOutcome::Failed {
            reason: "release_gone"
        }
    );
    assert!(
        !ImageRegistry::contains(&*registry, ImageRepo { tenant: t, app }, &pushed)
            .await
            .unwrap(),
        "the image of a purged app is deleted"
    );
}

/// The claim of a rebuild is renewed for as long as the rebuild runs, and the rebuild is told
/// to stop once the claim is lost (Kimi re-check of APP-HEAL).
#[tokio::test]
async fn a_rebuild_holds_its_claim_and_stops_without_it() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let lost = lose(&registry, &live).await;
    let store = w.s.apps.store();
    let lease = Duration::from_secs(2);
    let bound = crate::apps::store::HealBound {
        lease,
        ..crate::apps::image_heal::heal_bound()
    };
    let HealBegin::Started(heal) = store
        .begin_image_heal(t, app, live.id, HealTrigger::Start, lost.as_str(), bound, 1)
        .await
        .unwrap()
    else {
        panic!("a rebuild begins");
    };
    let holding = {
        let (apps, heal) = (w.s.apps.clone(), heal.clone());
        tokio::spawn(async move { apps.hold_claim(&heal, lease).await })
    };
    tokio::time::sleep(lease * 2).await;
    assert!(!holding.is_finished());
    assert!(
        store.image_heal_running(t, app).await.unwrap(),
        "a purge still waits after more than a lease"
    );
    // The claim is gone (here with the rows of the purged app).
    store.remove_app(t, app).await.unwrap();
    tokio::time::timeout(lease * 2, holding)
        .await
        .expect("the rebuild is told to stop")
        .unwrap();
}

/// A rebuild that lost its claim drains before it ends: an image that its dropped push still
/// commits after the app was purged is found and deleted (Kimi re-check 2 of APP-HEAL).
#[tokio::test]
async fn a_rebuild_without_its_claim_drains_its_push() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&w.m(), app, v1.id).await.unwrap();
    let live = w.live_row(app).await;
    let lost = lose(&registry, &live).await;
    let store = w.s.apps.store();
    // The rebuild waits for a build slot: previews of another app hold them all.
    let other = w.app("Other").await;
    let slots = w.s.apps.deps.config.limits.builds;
    for n in 0..slots {
        let p = w.server_preview(other, &format!("holds {n}")).await;
        let claimed = store
            .claim_build_slot(t, p.id, Uuid::now_v7(), Duration::from_secs(600), slots)
            .await
            .unwrap();
        assert_eq!(claimed, crate::apps::store::Admission::Admitted);
    }
    let lease = Duration::from_secs(4);
    let bound = crate::apps::store::HealBound {
        lease,
        ..crate::apps::image_heal::heal_bound()
    };
    let HealBegin::Started(heal) = store
        .begin_image_heal(t, app, live.id, HealTrigger::Start, lost.as_str(), bound, 1)
        .await
        .unwrap()
    else {
        panic!("a rebuild begins");
    };
    let running = {
        let (apps, row) = (w.s.apps.clone(), live.clone());
        tokio::spawn(async move { apps.run_heal(row, heal, lease).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The purge takes the rows (and the claim with them); the push commits after the loss.
    store.remove_app(t, app).await.unwrap();
    tokio::time::sleep(lease / 2).await;
    assert!(!running.is_finished(), "it drains");
    let late = OciDigest::of(b"a push that commits late");
    registry.push(
        &WorkloadIdentity {
            tenant: t,
            app,
            deployment: live.id,
            environment: crate::runtime::Environment::Live,
        },
        &late,
    );
    let outcome = tokio::time::timeout(lease * 2, running)
        .await
        .expect("it ends")
        .unwrap();
    assert_eq!(
        outcome,
        HealOutcome::Failed {
            reason: "claim_lost"
        }
    );
    assert!(
        !ImageRegistry::contains(&*registry, ImageRepo { tenant: t, app }, &late)
            .await
            .unwrap(),
        "the late image of a purged app is deleted"
    );
}
