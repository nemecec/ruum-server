//! The sweep, the quota and the erasure of app images (card REG-CAP) on the in-memory services:
//! node22 previews built by the memory builder into a memory registry, which the service sweeps
//! as its image registry.

use super::*;
use crate::apps::deployments::node22::{Node22, Node22Settings};
use crate::apps::image_gc::ImageRoom;
use crate::apps::provider::PurgeHook;
use crate::runtime::images::ImageRepo;
use crate::runtime::{
    MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage, OciDigest, WorkloadIdentity,
};
use std::collections::HashMap;

/// The environment of an image's identity (the runtime's, not the store's).
type RtEnv = crate::runtime::Environment;

const SERVER: &[u8] = b"runtime: node22\nstart: node server.js\n";

/// A world whose node22 builds push to `registry`, which is also the service's image registry
/// (with `room`).
async fn image_world(room: ImageRoom) -> (World, Arc<MemoryRegistry>) {
    let mut w = world().await;
    let registry = MemoryRegistry::new();
    let usage = Arc::new(MemoryUsage::new());
    let mut parts = crate::apps::AppParts::memory(None);
    parts.runtime = Arc::new(MemoryDriver::new(registry.clone(), usage.clone()));
    crate::apps::install(&mut w.s, parts).unwrap();
    w.s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(registry.clone(), usage)),
        settings: Node22Settings::default(),
        tokens: None,
    });
    w.s.apps.set_image_registry(registry.clone(), room);
    (w, registry)
}

/// Room for everything (the limits are not what the test is about), and no grace time: an
/// ended deployment's image goes at the second sweep after it ended (the first starts the
/// grace time).
fn roomy() -> ImageRoom {
    ImageRoom {
        tenant_quota: u64::MAX / 4,
        budget: u64::MAX / 4,
        reserve: 1,
        grace: Duration::ZERO,
        ..ImageRoom::default()
    }
}

impl World {
    /// A ready node22 preview of `app` whose server prints `text` (so each image differs).
    async fn server_preview(&self, app: NodeId, text: &str) -> AppDeployment {
        let js = format!(
            "require('http').createServer((q, s) => s.end('{text}')).listen(process.env.PORT)\n"
        );
        let src = self
            .folder(
                &format!("src {text}"),
                &[("app.yaml", SERVER), ("server.js", js.as_bytes())],
            )
            .await;
        self.preview(app, src, None).await
    }

    async fn digest(&self, app: NodeId, id: Uuid) -> OciDigest {
        let d = self
            .s
            .apps
            .store()
            .get_deployment(self.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
            .image_digest
            .expect("an image");
        OciDigest::parse(&d).unwrap()
    }

    /// Ends a preview (as its expiry does) and lets its sandbox go idle.
    async fn end_preview(&self, id: Uuid, state: DeploymentState) {
        let store = self.s.apps.store();
        assert!(
            store
                .set_deployment_state(self.team.id, id, state)
                .await
                .unwrap()
        );
        self.idle(id).await;
    }

    /// The preview's sandbox serves requests (as the sandbox directory marks it).
    async fn serve(&self, id: Uuid) {
        let store = self.s.apps.store();
        let env = crate::apps::store::Environment::Preview;
        let claim = crate::apps::store::SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: Duration::from_secs(60),
            replaces: None,
            abandoned: None,
        };
        let slot = store.sandbox_slot(self.team.id, id, env).await.unwrap();
        let claim = crate::apps::store::SlotClaim {
            replaces: slot.as_ref().and_then(|s| s.instance),
            ..claim
        };
        assert_eq!(
            store
                .claim_sandbox_slot(self.team.id, id, env, claim)
                .await
                .unwrap(),
            None
        );
        assert!(
            store
                .end_sandbox_start(
                    self.team.id,
                    id,
                    env,
                    claim.token,
                    Some(claim.pending),
                    None
                )
                .await
                .unwrap()
        );
        store
            .mark_sandbox_active(self.team.id, id, env, Duration::from_secs(600))
            .await
            .unwrap();
    }

    /// The deployment's sandbox no longer counts as running.
    async fn idle(&self, id: Uuid) {
        let store = self.s.apps.store();
        for env in [
            crate::apps::store::Environment::Preview,
            crate::apps::store::Environment::Live,
        ] {
            if let Some(slot) = store.sandbox_slot(self.team.id, id, env).await.unwrap()
                && let (Some(i), Some(seen)) = (slot.instance, slot.activity)
            {
                store
                    .mark_sandbox_idle(self.team.id, id, env, i, seen)
                    .await
                    .unwrap();
            }
        }
    }
}

fn has(registry: &MemoryRegistry, tenant: TenantId, app: NodeId, digest: &OciDigest) -> bool {
    registry
        .all_images()
        .contains(&(ImageRepo { tenant, app }, digest.clone()))
}

/// Reclamation and kept images: the sweep deletes the images of ended previews and images no
/// deployment names; the published versions (also a superseded one, a rollback target), a
/// ready preview and a sandbox that still runs keep theirs. A second sweep finds nothing new.
#[tokio::test]
async fn the_sweep_deletes_only_what_no_deployment_needs() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let m = w.m();
    // Two published versions: the first is superseded by the second (a rollback target).
    let v1 = w.server_preview(app, "v1").await;
    w.publish(&m, app, v1.id).await.unwrap();
    let v2 = w.server_preview(app, "v2").await;
    w.publish(&m, app, v2.id).await.unwrap();
    // A preview that is still open.
    let open = w.server_preview(app, "open").await;
    // Previews that ended: expired, failed.
    let expired = w.server_preview(app, "expired").await;
    let failed = w.server_preview(app, "failed").await;
    // An ended preview whose sandbox still runs.
    let running = w.server_preview(app, "running").await;
    let mut digests: HashMap<&str, OciDigest> = HashMap::new();
    for (n, id) in [
        ("v1", v1.id),
        ("v2", v2.id),
        ("open", open.id),
        ("expired", expired.id),
        ("failed", failed.id),
        ("running", running.id),
    ] {
        digests.insert(n, w.digest(app, id).await);
    }
    for id in [v1.id, v2.id] {
        w.idle(id).await;
    }
    w.end_preview(expired.id, DeploymentState::Expired).await;
    w.end_preview(failed.id, DeploymentState::Failed).await;
    w.serve(running.id).await;
    assert!(
        w.s.apps
            .store()
            .set_deployment_state(t, running.id, DeploymentState::Expired)
            .await
            .unwrap()
    );
    // An image that no deployment names (a build that pushed after its row went).
    let orphan = OciDigest::of(b"orphan image");
    registry.push_sized(
        &WorkloadIdentity {
            tenant: t,
            app,
            deployment: Uuid::now_v7(),
            environment: RtEnv::Preview,
        },
        &orphan,
        1000,
    );
    // Another tenant's images are not this tenant's sweep's business.
    let other = w.other_team().await;
    let theirs_app = other.app("Theirs").await;
    let theirs = other.server_preview(theirs_app, "theirs").await;
    let theirs_digest = other.digest(theirs_app, theirs.id).await;
    other.end_preview(theirs.id, DeploymentState::Expired).await;

    // The first sweep deletes the orphan (no row names it) and starts the grace time of the
    // ended previews; the second deletes their images.
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.marked), (1, 0), "{r:?}");
    assert!(r.bytes >= 1000, "{r:?}");
    for kept in ["v1", "v2", "open", "running", "expired", "failed"] {
        assert!(has(&registry, t, app, &digests[kept]), "{kept} was deleted");
    }
    let r = w.s.apps.sweep_images(t).await.unwrap();
    for kept in ["v1", "v2", "open", "running"] {
        assert!(has(&registry, t, app, &digests[kept]), "{kept} was deleted");
    }
    assert_eq!((r.deleted, r.marked), (2, 2), "{r:?}");
    for gone in ["expired", "failed"] {
        assert!(!has(&registry, t, app, &digests[gone]), "{gone} stayed");
    }
    assert!(!has(&registry, t, app, &orphan), "the orphan stayed");
    assert!(
        has(&registry, other.team.id, theirs_app, &theirs_digest),
        "another tenant's image was deleted"
    );
    // The released versions still run from their image: the live app answers.
    assert!(w.live(app).await.is_some());
    // Once the sandbox stops, the ended preview's image goes too; nothing else changes.
    w.idle(running.id).await;
    assert_eq!(w.s.apps.sweep_images(t).await.unwrap().deleted, 0);
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(r.deleted, 1, "{r:?}");
    assert!(!has(&registry, t, app, &digests["running"]));
    for kept in ["v1", "v2", "open"] {
        assert!(has(&registry, t, app, &digests[kept]), "{kept} was deleted");
    }
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.marked), (0, 0), "{r:?}");
    // The sweep of all tenants reaches the other tenant.
    w.s.apps.sweep_images_all().await.unwrap();
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!((r.deleted, r.failed), (1, 0), "{r:?}");
    assert!(!has(&registry, other.team.id, theirs_app, &theirs_digest));
}

/// Quota isolation: one tenant at its quota cannot build, another tenant still can; a full
/// registry stops every tenant's builds; a registry that does not answer stops builds too
/// (fail closed). Static deployments never ask the registry.
#[tokio::test]
async fn the_image_quota_is_per_tenant_and_the_registry_has_headroom() {
    let (w, registry) = image_world(roomy()).await;
    let a = w.app("Greeter").await;
    w.server_preview(a, "first").await;
    let used = w.s.apps.image_bytes(w.team.id).await.unwrap();
    assert!(used > 0);
    let other = w.other_team().await;
    assert_eq!(other.s.apps.image_bytes(other.team.id).await.unwrap(), 0);
    let room = ImageRoom {
        tenant_quota: used + 100,
        reserve: 100,
        ..roomy()
    };
    w.s.apps.set_image_registry(registry.clone(), room);
    let src = w
        .folder(
            "second",
            &[("app.yaml", SERVER), ("server.js", b"console.log(2)\n")],
        )
        .await;
    // Exactly at the quota with the reserve: still admitted.
    let ok = w.deploy(&w.m(), a, src, None).await.unwrap();
    w.settled(a, ok.id).await;
    let used = w.s.apps.image_bytes(w.team.id).await.unwrap();
    assert!(used + room.reserve > room.tenant_quota);
    let e = w.deploy(&w.m(), a, src, None).await.unwrap_err().to_api();
    assert_eq!(e.code, ErrorCode::QuotaExceeded, "{e:?}");
    let details = e.details.unwrap();
    assert_eq!(details["scope"], "app_images");
    assert_eq!(details["used_bytes"], used);
    assert_eq!(details["quota_bytes"], room.tenant_quota);
    // The other tenant builds.
    let b = other.app("Theirs").await;
    other.server_preview(b, "theirs").await;
    // A static site needs no image and no room.
    let site = w
        .folder(
            "site",
            &[("app.yaml", b"runtime: static\n"), ("index.html", b"hi")],
        )
        .await;
    let s = w.deploy(&w.m(), a, site, None).await.unwrap();
    assert_eq!(w.settled(a, s.id).await.state, DeploymentState::Ready);
    // The registry is nearly full: nobody builds.
    let total = used + other.s.apps.image_bytes(other.team.id).await.unwrap();
    w.s.apps.set_image_registry(
        registry.clone(),
        ImageRoom {
            budget: total + 50,
            reserve: 100,
            ..roomy()
        },
    );
    let src = other
        .folder(
            "more",
            &[("app.yaml", SERVER), ("server.js", b"console.log(3)\n")],
        )
        .await;
    let e = other
        .deploy(&other.m(), b, src, None)
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(e.code, ErrorCode::Conflict, "{e:?}");
    assert_eq!(e.details.unwrap()["reason"], "registry_full");
    assert!(e.retry_after.is_some());
    // A registry that does not answer: refused, not admitted.
    w.s.apps.set_image_registry(Arc::new(Down), roomy());
    let e = other
        .deploy(&other.m(), b, src, None)
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(e.code, ErrorCode::Conflict, "{e:?}");
    assert_eq!(e.details.unwrap()["reason"], "registry_unavailable");
    // The sweep fails without deleting anything, and says so.
    assert!(w.s.apps.sweep_images(w.team.id).await.is_err());
}

/// A registry that never answers.
struct Down;

#[async_trait::async_trait]
impl crate::runtime::images::ImageRegistry for Down {
    fn name(&self) -> &str {
        "down"
    }
    async fn repositories(&self) -> Result<Vec<ImageRepo>, crate::runtime::RuntimeError> {
        Err(down())
    }
    async fn tagged(
        &self,
        _: ImageRepo,
    ) -> Result<Vec<crate::runtime::images::StoredImage>, crate::runtime::RuntimeError> {
        Err(down())
    }
    async fn image(
        &self,
        _: ImageRepo,
        _: &OciDigest,
    ) -> Result<Option<crate::runtime::images::StoredImage>, crate::runtime::RuntimeError> {
        Err(down())
    }
    async fn contains(
        &self,
        _: ImageRepo,
        _: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        Err(down())
    }
    async fn delete(
        &self,
        _: ImageRepo,
        _: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        Err(down())
    }
}

fn down() -> crate::runtime::RuntimeError {
    crate::runtime::RuntimeError::Unavailable {
        reason: "down".into(),
    }
}

/// Erasure: the purge of an app deletes every image of its repository (also the published
/// ones and the ones only a row recorded), and only that app's; a registry error fails the
/// hook (the platform delivers it again). The repositories of a deleted tenant go at the next
/// sweep of all tenants.
#[tokio::test]
async fn erasure_deletes_the_repository_of_an_app_and_of_a_tenant() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let gone = w.app("Gone").await;
    let stays = w.app("Stays").await;
    let p = w.server_preview(gone, "gone").await;
    w.publish(&w.m(), gone, p.id).await.unwrap();
    w.server_preview(gone, "open").await;
    let kept = w.server_preview(stays, "stays").await;
    let kept_digest = w.digest(stays, kept.id).await;
    // An untagged image that only a row recorded (pushed before card REG-CAP).
    let old = w.server_preview(gone, "old").await;
    let old_digest = w.digest(gone, old.id).await;
    registry.untag(
        &ImageRepo {
            tenant: t,
            app: gone,
        },
        &old_digest,
    );
    let count = |app| {
        registry
            .all_images()
            .iter()
            .filter(|(r, _)| r.tenant == t && r.app == app)
            .count()
    };
    assert_eq!(count(gone), 3);
    // A registry error: the hook fails and nothing is lost.
    w.s.apps.set_image_registry(Arc::new(Down), roomy());
    assert!(w.s.apps.image_purge().app_purged(t, gone).await.is_err());
    w.s.apps.set_image_registry(registry.clone(), roomy());
    w.s.apps.image_purge().app_purged(t, gone).await.unwrap();
    assert_eq!(count(gone), 0, "{:?}", registry.all_images());
    assert!(has(&registry, t, stays, &kept_digest));
    // Delivered again: nothing left to do.
    w.s.apps.image_purge().app_purged(t, gone).await.unwrap();
    // A tenant that no longer exists: the periodic sweep keeps its repositories and says so
    // (review of REG-CAP, change 3); the operator's sweep of that tenant erases them whole.
    let ghost = TenantId(Uuid::now_v7());
    for i in 0..2u8 {
        registry.push_sized(
            &WorkloadIdentity {
                tenant: ghost,
                app: NodeId(Uuid::now_v7()),
                deployment: Uuid::now_v7(),
                environment: RtEnv::Live,
            },
            &OciDigest::of(&[i]),
            10,
        );
    }
    let ghosts = || {
        registry
            .all_images()
            .iter()
            .filter(|(r, _)| r.tenant == ghost)
            .count()
    };
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!((r.erased, r.held, r.failed), (0, 2, 0), "{r:?}");
    assert_eq!(ghosts(), 2);
    let r = w.s.apps.sweep_images(ghost).await.unwrap();
    assert_eq!((r.erased, r.failed), (2, 0), "{r:?}");
    assert_eq!(ghosts(), 0);
    assert!(
        has(&registry, t, stays, &kept_digest),
        "a live tenant lost an image"
    );
}

/// Pushes one image into the repository `ruum/<tenant>/<app>`.
fn push_into(registry: &MemoryRegistry, tenant: TenantId, app: NodeId, seed: &[u8]) -> OciDigest {
    let digest = OciDigest::of(seed);
    registry.push_sized(
        &WorkloadIdentity {
            tenant,
            app,
            deployment: Uuid::now_v7(),
            environment: RtEnv::Preview,
        },
        &digest,
        10,
    );
    digest
}

/// A missing row alone erases little (review of REG-CAP, change 3): the periodic sweep erases
/// the repository of an app whose row is missing (a build that pushed after the purge of its
/// app) only after the grace time, and erases nothing when one run finds more than
/// `GHOST_BRAKE` missing tenants and apps (a wrong or restored database). The operator's sweep
/// of a tenant erases its missing apps at once.
#[tokio::test]
async fn a_missing_row_alone_erases_little() {
    use crate::apps::image_gc::GHOST_BRAKE;
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let p = w.server_preview(app, "live").await;
    w.publish(&w.m(), app, p.id).await.unwrap();
    let live = w.digest(app, p.id).await;
    // One app whose row is missing, no grace time: the periodic sweep erases it.
    let late = NodeId(Uuid::now_v7());
    let d = push_into(&registry, t, late, b"late");
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!((r.erased, r.held, r.failed), (1, 0, 0), "{r:?}");
    assert!(!has(&registry, t, late, &d));
    // Many missing apps and tenants in one run: nothing is erased.
    let mut missing = Vec::new();
    for i in 0..=GHOST_BRAKE {
        let a = NodeId(Uuid::now_v7());
        missing.push((t, a, push_into(&registry, t, a, &[b'a', i as u8])));
        let g = TenantId(Uuid::now_v7());
        let a = NodeId(Uuid::now_v7());
        missing.push((g, a, push_into(&registry, g, a, &[b't', i as u8])));
    }
    for _ in 0..2 {
        let r = w.s.apps.sweep_images_all().await.unwrap();
        assert_eq!((r.deleted, r.erased), (0, 0), "{r:?}");
        assert_eq!(r.held, missing.len() as u64, "{r:?}");
    }
    for (tenant, a, d) in &missing {
        assert!(has(&registry, *tenant, *a, d), "a repository was erased");
    }
    // Many missing tenants alone hold their apps' erasure too.
    let tenants_only: Vec<_> = missing.iter().filter(|(g, _, _)| *g != t).collect();
    assert!(tenants_only.len() > GHOST_BRAKE);
    // The operator's sweep of the tenant erases its missing apps; its live image stays.
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(r.erased, (GHOST_BRAKE + 1) as u64, "{r:?}");
    assert!(
        missing
            .iter()
            .all(|(g, a, d)| *g != t || !has(&registry, *g, *a, d))
    );
    assert!(has(&registry, t, app, &live), "the live image was deleted");
    // A missing app is erased only after the grace time.
    w.s.apps.set_image_registry(
        registry.clone(),
        ImageRoom {
            grace: Duration::from_secs(3600),
            ..roomy()
        },
    );
    for (g, _, _) in &tenants_only {
        w.s.apps.sweep_images(*g).await.unwrap();
    }
    let later = NodeId(Uuid::now_v7());
    let d = push_into(&registry, t, later, b"later");
    for _ in 0..2 {
        let r = w.s.apps.sweep_images_all().await.unwrap();
        assert_eq!((r.erased, r.held), (0, 1), "{r:?}");
    }
    assert!(has(&registry, t, later, &d));
    assert!(has(&registry, t, app, &live), "the live image was deleted");
}

/// Runs the provider hooks that wait for delivery (trash, restore).
async fn deliver(w: &World) {
    crate::providers::deliveries::DeliveryWorker::new(
        w.s.typed_nodes.clone(),
        w.s.providers.clone(),
        crate::providers::deliveries::Backoff::default(),
    )
    .run_once(100)
    .await
    .unwrap();
}

/// A trashed app keeps its images (review of REG-CAP, change 4): it can be restored, so the
/// sweeps leave its published versions, and after the restore a rollback to the superseded
/// version still finds its image.
#[tokio::test]
async fn a_trashed_app_keeps_its_images() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let p1 = w.server_preview(app, "v1").await;
    let Published::Live(l1) = w.publish(&w.m(), app, p1.id).await.unwrap() else {
        panic!("not live")
    };
    let p2 = w.server_preview(app, "v2").await;
    w.publish(&w.m(), app, p2.id).await.unwrap();
    let d1 = w.digest(app, p1.id).await;
    let d2 = w.digest(app, p2.id).await;
    for id in [p1.id, p2.id] {
        w.idle(id).await;
    }
    let live = w.live(app).await;
    w.s.nodes.trash(&w.o(), app, None).await.unwrap();
    deliver(&w).await;
    for _ in 0..2 {
        w.s.apps.sweep_images(t).await.unwrap();
        w.s.apps.sweep_images_all().await.unwrap();
    }
    for d in [&d1, &d2] {
        assert!(has(&registry, t, app, d), "a trashed app lost an image");
    }
    w.s.nodes
        .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    deliver(&w).await;
    assert_eq!(w.live(app).await, live);
    // The rollback target still runs: a publish of it checks its image.
    let Published::Live(back) = w.publish(&w.m(), app, l1.id).await.unwrap() else {
        panic!("not live")
    };
    assert_eq!(w.live(app).await, Some(back.id));
}

/// The stage `build` checks the room again once it holds a build slot: a build admitted
/// before the registry stopped answering fails with the reason, and pushes nothing.
#[tokio::test]
async fn the_build_stage_checks_the_room_again() {
    let (w, registry) = image_world(roomy()).await;
    let app = w.app("Greeter").await;
    w.server_preview(app, "first").await;
    let before = registry.all_images().len();
    // The admission lists the repositories twice (the tenant, then every tenant); the third
    // list, the stage's, fails.
    w.s.apps.set_image_registry(
        Arc::new(Flaky {
            inner: registry.clone(),
            lists: std::sync::atomic::AtomicUsize::new(2),
        }),
        roomy(),
    );
    let src = w
        .folder(
            "second",
            &[("app.yaml", SERVER), ("server.js", b"console.log(2)\n")],
        )
        .await;
    let d = w.deploy(&w.m(), app, src, None).await.unwrap();
    let d = w.settled(app, d.id).await;
    assert_eq!(d.state, DeploymentState::Failed, "{:?}", d.stages);
    assert_eq!(
        stage(&d, "build")["error"]["details"]["reason"],
        "registry_unavailable",
        "{:?}",
        d.stages
    );
    assert_eq!(registry.all_images().len(), before, "nothing was pushed");
}

/// The memory registry, whose repository list fails after `lists` answers.
struct Flaky {
    inner: Arc<MemoryRegistry>,
    lists: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::runtime::images::ImageRegistry for Flaky {
    fn name(&self) -> &str {
        "flaky"
    }
    async fn repositories(&self) -> Result<Vec<ImageRepo>, crate::runtime::RuntimeError> {
        use std::sync::atomic::Ordering;
        if self
            .lists
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_err()
        {
            return Err(down());
        }
        self.inner.repositories().await
    }
    async fn tagged(
        &self,
        r: ImageRepo,
    ) -> Result<Vec<crate::runtime::images::StoredImage>, crate::runtime::RuntimeError> {
        self.inner.tagged(r).await
    }
    async fn image(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<Option<crate::runtime::images::StoredImage>, crate::runtime::RuntimeError> {
        self.inner.image(r, d).await
    }
    async fn contains(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        crate::runtime::images::ImageRegistry::contains(&*self.inner, r, d).await
    }
    async fn delete(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        self.inner.delete(r, d).await
    }
}

/// The grace time (Kimi review of REG-CAP, findings 1 and 2): an ended preview keeps its image
/// for the grace time after a sweep first saw it ended, so a publish or a sandbox wake that read
/// it just before it ended still finds the image. A sandbox that starts within the grace time
/// keeps the image from then on.
#[tokio::test]
async fn an_ended_preview_keeps_its_image_for_the_grace_time() {
    let (w, registry) = image_world(ImageRoom {
        grace: Duration::from_secs(3600),
        ..roomy()
    })
    .await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let p = w.server_preview(app, "ended").await;
    let d = w.digest(app, p.id).await;
    w.end_preview(p.id, DeploymentState::Expired).await;
    for _ in 0..3 {
        let r = w.s.apps.sweep_images(t).await.unwrap();
        assert_eq!(r.deleted, 0, "{r:?}");
    }
    assert!(has(&registry, t, app, &d));
    // A wake within the grace time: the sandbox runs, and the image stays after the grace
    // time too (the slot keeps it, and the grace time starts again when it stops).
    w.serve(p.id).await;
    w.s.apps.sweep_images(t).await.unwrap();
    w.s.apps.set_image_registry(registry.clone(), roomy());
    w.s.apps.sweep_images(t).await.unwrap();
    assert!(
        has(&registry, t, app, &d),
        "a running sandbox lost its image"
    );
    w.idle(p.id).await;
    assert_eq!(w.s.apps.sweep_images(t).await.unwrap().deleted, 0);
    assert_eq!(w.s.apps.sweep_images(t).await.unwrap().deleted, 1);
}

/// A publish whose image is gone from the registry fails before the release commits (Kimi
/// review of REG-CAP, finding 1), and the live release stays.
#[tokio::test]
async fn a_publish_checks_its_image_before_it_commits() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let p = w.server_preview(app, "first").await;
    w.publish(&w.m(), app, p.id).await.unwrap();
    let live = w.live(app).await;
    let q = w.server_preview(app, "second").await;
    let d = w.digest(app, q.id).await;
    use crate::runtime::images::ImageRegistry as _;
    assert!(
        registry
            .delete(ImageRepo { tenant: t, app }, &d)
            .await
            .unwrap()
    );
    // Refused before the release commits: by the start of its sandbox when the release starts
    // one (the image is not found), else by the check of the image.
    let e = w.publish(&w.m(), app, q.id).await.unwrap_err().to_api();
    let reason = e
        .details
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(|r| r.as_str())
        .unwrap_or_default()
        .to_owned();
    assert!(
        ["image_gone", "runtime_refused"].contains(&reason.as_str()),
        "{e:?}"
    );
    assert_eq!(w.live(app).await, live, "the live release changed");
    // A registry that does not answer stops the release too: it never commits an image it
    // could not see.
    let r = w.server_preview(app, "third").await;
    w.s.apps.set_image_registry(Arc::new(Down), roomy());
    let e = w.publish(&w.m(), app, r.id).await.unwrap_err().to_api();
    assert_eq!(
        e.details.as_ref().unwrap()["reason"],
        "registry_unavailable",
        "{e:?}"
    );
    assert_eq!(w.live(app).await, live, "the live release changed");
}

/// The purge of an app waits for its builds in flight (Kimi review of REG-CAP, finding 5), and
/// a server that may have images but no client of the registry fails the purge instead of
/// leaving images that no row names (finding 3).
#[tokio::test]
async fn the_purge_waits_for_builds_and_for_the_registry() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Gone").await;
    let p = w.server_preview(app, "gone").await;
    let store = w.s.apps.store();
    assert!(
        store
            .set_deployment_state(t, p.id, DeploymentState::Running)
            .await
            .unwrap()
    );
    let e =
        w.s.apps
            .image_purge()
            .app_purged(t, app)
            .await
            .unwrap_err()
            .to_api();
    assert_eq!(e.code, ErrorCode::Conflict, "{e:?}");
    assert!(!registry.all_images().is_empty(), "nothing was deleted");
    assert!(
        store
            .set_deployment_state(t, p.id, DeploymentState::Failed)
            .await
            .unwrap()
    );
    w.s.apps.image_purge().app_purged(t, app).await.unwrap();
    assert!(registry.all_images().is_empty());

    // A builder without the sweep user: an app with images cannot be purged yet.
    let mut v = world().await;
    let reg = MemoryRegistry::new();
    let usage = Arc::new(MemoryUsage::new());
    let mut parts = crate::apps::AppParts::memory(None);
    parts.runtime = Arc::new(MemoryDriver::new(reg.clone(), usage.clone()));
    crate::apps::install(&mut v.s, parts).unwrap();
    v.s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(reg.clone(), usage)),
        settings: Node22Settings::default(),
        tokens: None,
    });
    let plain = v.app("Plain").await;
    let site = v
        .folder(
            "site",
            &[("app.yaml", b"runtime: static\n"), ("index.html", b"hi")],
        )
        .await;
    v.preview(plain, site, None).await;
    let server = v.app("Server").await;
    v.server_preview(server, "x").await;
    // The laptop (no registry at all): nothing to do.
    v.s.apps
        .image_purge()
        .app_purged(v.team.id, server)
        .await
        .unwrap();
    v.s.apps.require_image_registry();
    assert!(
        v.s.apps
            .image_purge()
            .app_purged(v.team.id, server)
            .await
            .is_err()
    );
    // An app without images is purged.
    v.s.apps
        .image_purge()
        .app_purged(v.team.id, plain)
        .await
        .unwrap();
}

/// The total of all tenants counts the untagged images that rows recorded (pushed before card
/// REG-CAP), as the tenant's own measure does (Kimi review of REG-CAP, finding 7).
#[tokio::test]
async fn the_registry_total_counts_recorded_untagged_images() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Old").await;
    let p = w.server_preview(app, "old").await;
    let d = w.digest(app, p.id).await;
    let used = w.s.apps.image_bytes(t).await.unwrap();
    registry.untag(&ImageRepo { tenant: t, app }, &d);
    assert_eq!(w.s.apps.image_bytes(t).await.unwrap(), used);
    w.s.apps.set_image_registry(
        registry.clone(),
        ImageRoom {
            budget: used,
            reserve: 1,
            ..roomy()
        },
    );
    let src = w
        .folder(
            "more",
            &[("app.yaml", SERVER), ("server.js", b"console.log(3)\n")],
        )
        .await;
    let e = w.deploy(&w.m(), app, src, None).await.unwrap_err().to_api();
    assert_eq!(
        e.details.as_ref().unwrap()["reason"],
        "registry_full",
        "{e:?}"
    );
}

/// The builds of one server between their last room check and the end of their push are
/// bounded (Kimi re-check of the REG-CAP fixes): a build that passed the check never waits
/// behind other builds before it pushes, so the registry budget is passed by at most
/// `ImageRoom::pushes` builds per server.
#[tokio::test]
async fn a_server_checks_and_pushes_a_bounded_number_of_builds() {
    let (w, registry) = image_world(roomy().with_pushes(0)).await;
    let wait = Duration::from_millis(20);
    let first = w.s.apps.image_push_place(wait).await.unwrap();
    assert!(first.is_some(), "at least one place");
    assert!(
        w.s.apps.image_push_place(wait).await.is_err(),
        "a second place"
    );
    // A build of the stage waits for the place: while it is held, nothing is pushed.
    let app = w.app("Greeter").await;
    let before = registry.all_images().len();
    let src = w
        .folder(
            "held",
            &[("app.yaml", SERVER), ("server.js", b"console.log(1)\n")],
        )
        .await;
    let d = w.deploy(&w.m(), app, src, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        registry.all_images().len(),
        before,
        "a build pushed without a place"
    );
    drop(first);
    assert_eq!(w.settled(app, d.id).await.state, DeploymentState::Ready);
    assert_eq!(registry.all_images().len(), before + 1);
    // Two places: two at once.
    w.s.apps
        .set_image_registry(registry.clone(), roomy().with_pushes(2));
    let a = w.s.apps.image_push_place(wait).await.unwrap();
    let b = w.s.apps.image_push_place(wait).await.unwrap();
    assert!(a.is_some() && b.is_some());
    assert!(w.s.apps.image_push_place(wait).await.is_err());
}

#[test]
fn the_room_of_a_build_follows_its_output() {
    use crate::apps::image_gc::{BASE_ALLOWANCE, BUILD_RESERVE};
    assert_eq!(ImageRoom::for_output(64 << 20).reserve, BUILD_RESERVE);
    assert_eq!(
        ImageRoom::for_output(256 << 20).reserve,
        (256 << 20) + BASE_ALLOWANCE
    );
    assert_eq!(ImageRoom::for_output(u64::MAX).reserve, u64::MAX);
}

/// The sweep deletes the images of an app only under the app's live switch, and with the rows
/// read again under it (Kimi re-check of REG-CAP, finding 1): while a publish or rollback holds
/// it, the app's images wait for the next sweep.
#[tokio::test]
async fn the_sweep_waits_for_a_publish_of_the_app() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Greeter").await;
    let p = w.server_preview(app, "ended").await;
    let d = w.digest(app, p.id).await;
    w.end_preview(p.id, DeploymentState::Expired).await;
    w.s.apps.sweep_images(t).await.unwrap();
    let switch = w.s.apps.lock_live_switch(t, app).await.unwrap();
    // The sweep waits SWEEP_SWITCH_WAIT for the switch, then leaves the app.
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.marked), (0, 0), "{r:?}");
    assert!(has(&registry, t, app, &d));
    drop(switch);
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.marked), (1, 1), "{r:?}");
}

/// The memory registry, whose delete of the digests in `refuse` fails (as zot's 400 did on
/// staging, card SWEEP-FIX).
struct Refuses {
    inner: Arc<MemoryRegistry>,
    refuse: std::sync::Mutex<std::collections::HashSet<OciDigest>>,
    /// Every delete asked of it.
    deletes: std::sync::atomic::AtomicUsize,
    /// How long each delete takes (a slow registry).
    delay: Duration,
    /// The digests whose delete hangs (30 s).
    slow: std::sync::Mutex<std::collections::HashSet<OciDigest>>,
    /// The catalog fails (as a client that reads no catalog does).
    catalog_down: std::sync::atomic::AtomicBool,
}

impl Refuses {
    fn new(inner: Arc<MemoryRegistry>, refuse: &[OciDigest]) -> Self {
        Self {
            inner,
            refuse: std::sync::Mutex::new(refuse.iter().cloned().collect()),
            deletes: Default::default(),
            delay: Duration::ZERO,
            slow: Default::default(),
            catalog_down: Default::default(),
        }
    }
}

#[async_trait::async_trait]
impl crate::runtime::images::ImageRegistry for Refuses {
    fn name(&self) -> &str {
        "refuses"
    }
    async fn repositories(&self) -> Result<Vec<ImageRepo>, crate::runtime::RuntimeError> {
        if self.catalog_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(down());
        }
        self.inner.repositories().await
    }
    async fn tagged(
        &self,
        r: ImageRepo,
    ) -> Result<Vec<crate::runtime::images::StoredImage>, crate::runtime::RuntimeError> {
        self.inner.tagged(r).await
    }
    async fn image(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<Option<crate::runtime::images::StoredImage>, crate::runtime::RuntimeError> {
        self.inner.image(r, d).await
    }
    async fn contains(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        crate::runtime::images::ImageRegistry::contains(&*self.inner, r, d).await
    }
    async fn delete(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        self.deletes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        let hangs = self.slow.lock().unwrap().contains(d);
        if hangs {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        if self.refuse.lock().unwrap().contains(d) {
            return Err(down());
        }
        self.inner.delete(r, d).await
    }
}

/// Card SWEEP-FIX: one failed delete does not stop the sweep of the tenant. The other images
/// still go, the failure is counted (not as a failed tenant), the row of the image that stayed
/// is not marked, and the next sweep deletes it once the registry lets it. The purge of an app
/// whose delete fails still fails (the platform delivers it again).
#[tokio::test]
async fn one_failed_delete_does_not_stop_the_sweep() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let a = w.app("Alpha").await;
    let b = w.app("Beta").await;
    let pa = w.server_preview(a, "alpha").await;
    let pb = w.server_preview(b, "beta").await;
    let keep = w.server_preview(b, "kept").await;
    let (da, db, dk) = (
        w.digest(a, pa.id).await,
        w.digest(b, pb.id).await,
        w.digest(b, keep.id).await,
    );
    w.end_preview(pa.id, DeploymentState::Expired).await;
    w.end_preview(pb.id, DeploymentState::Expired).await;
    let refuses = Arc::new(Refuses::new(registry.clone(), std::slice::from_ref(&da)));
    w.s.apps.set_image_registry(refuses.clone(), roomy());
    // The first sweep starts the grace time; the second deletes.
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!((r.deleted, r.delete_failed, r.failed), (0, 0, 0), "{r:?}");
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!(
        (r.deleted, r.delete_failed, r.failed, r.marked),
        (1, 1, 0, 1),
        "{r:?}"
    );
    assert!(has(&registry, t, a, &da), "the refused image stays");
    assert!(!has(&registry, t, b, &db), "the other app's image went");
    assert!(has(&registry, t, b, &dk), "a kept image was deleted");
    // Again: the refused image is tried again (its row was not marked).
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.delete_failed, r.marked), (0, 1, 0), "{r:?}");
    // The purge of the app fails while its delete fails.
    assert!(w.s.apps.erase_app_images(t, a).await.is_err());
    assert!(has(&registry, t, a, &da));
    // The registry lets it go: the next sweep deletes it and marks its row.
    refuses.refuse.lock().unwrap().clear();
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.delete_failed, r.marked), (1, 0, 1), "{r:?}");
    assert!(!has(&registry, t, a, &da));
    assert!(has(&registry, t, b, &dk), "a kept image was deleted");
}

/// The check of the sweep (card SWEEP-FIX) on the memory registry; the real registry test of
/// the staging config runs it against zot.
#[tokio::test]
async fn the_sweep_check_passes_on_the_memory_registry() {
    struct Memory(Arc<MemoryRegistry>);
    #[async_trait::async_trait]
    impl crate::runtime::images::ImagesFixture for Memory {
        fn registry(&self) -> &dyn crate::runtime::images::ImageRegistry {
            &*self.0
        }
        async fn push(&self, repo: ImageRepo, deployment: Uuid, payload: &[u8]) -> OciDigest {
            let digest = OciDigest::of(payload);
            self.0.push_sized(
                &WorkloadIdentity {
                    tenant: repo.tenant,
                    app: repo.app,
                    deployment,
                    environment: RtEnv::Preview,
                },
                &digest,
                payload.len() as u64,
            );
            digest
        }
    }
    crate::apps::image_gc::run_image_sweep_check(&Memory(MemoryRegistry::new())).await;
}

/// Kimi review of SWEEP-FIX, 3: a registry that fails every delete does not hold an app's live
/// switch for long. After `DELETE_FAILURES_MAX` failures in a row the rest of the app's images
/// wait for the next sweep (counted as failed, their rows stay unmarked). Kimi review of
/// SWEEP-FIX, 1: the erasure of a deleted tenant whose deletes fail is an error, never a
/// success.
#[tokio::test]
async fn a_registry_that_fails_every_delete_stops_the_app_soon() {
    use crate::apps::image_gc::DELETE_FAILURES_MAX;
    use std::sync::atomic::Ordering;
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Many").await;
    let mut digests = Vec::new();
    for i in 0..(DELETE_FAILURES_MAX + 2) {
        let p = w.server_preview(app, &format!("p{i}")).await;
        digests.push(w.digest(app, p.id).await);
        w.end_preview(p.id, DeploymentState::Expired).await;
    }
    let refuses = Arc::new(Refuses::new(registry.clone(), &digests));
    w.s.apps.set_image_registry(refuses.clone(), roomy());
    w.s.apps.sweep_images(t).await.unwrap();
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(
        (r.deleted, r.delete_failed, r.marked),
        (0, digests.len() as u64, 0),
        "{r:?}"
    );
    assert_eq!(refuses.deletes.load(Ordering::SeqCst), DELETE_FAILURES_MAX);
    for d in &digests {
        assert!(has(&registry, t, app, d));
    }
    // The registry recovers: all go at the next sweep.
    refuses.refuse.lock().unwrap().clear();
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(
        (r.deleted, r.delete_failed),
        (digests.len() as u64, 0),
        "{r:?}"
    );

    // A deleted tenant: the operator's erasure fails while a delete fails, and succeeds after.
    let ghost = TenantId(Uuid::now_v7());
    let gone = OciDigest::of(b"ghost image");
    registry.push_sized(
        &WorkloadIdentity {
            tenant: ghost,
            app: NodeId(Uuid::now_v7()),
            deployment: Uuid::now_v7(),
            environment: RtEnv::Live,
        },
        &gone,
        10,
    );
    refuses.refuse.lock().unwrap().insert(gone.clone());
    assert!(w.s.apps.sweep_images(ghost).await.is_err());
    assert!(registry.all_images().iter().any(|(r, _)| r.tenant == ghost));
    refuses.refuse.lock().unwrap().clear();
    let r = w.s.apps.sweep_images(ghost).await.unwrap();
    assert_eq!((r.erased, r.delete_failed), (1, 0), "{r:?}");
    assert!(!registry.all_images().iter().any(|(r, _)| r.tenant == ghost));
}

/// `n` images pushed to a new repository of `registry`, in push order.
fn pushed(registry: &MemoryRegistry, n: usize) -> (ImageRepo, Vec<OciDigest>) {
    let repo = ImageRepo {
        tenant: TenantId(Uuid::now_v7()),
        app: NodeId(Uuid::now_v7()),
    };
    let digests = (0..n)
        .map(|i| {
            let d = OciDigest::of(format!("image {i} of {}", repo.app.0).as_bytes());
            registry.push_sized(
                &WorkloadIdentity {
                    tenant: repo.tenant,
                    app: repo.app,
                    deployment: Uuid::now_v7(),
                    environment: RtEnv::Preview,
                },
                &d,
                10,
            );
            d
        })
        .collect();
    (repo, digests)
}

/// Review of SWEEP-FIX, change 1: digests that the registry refuses for good cannot trip the
/// brake before the other images of the app on every run. `DELETE_FAILURES_MAX` refused
/// digests come first; the good one is skipped in the first run and deleted in the second
/// (the refused ones go last then).
#[tokio::test]
async fn refused_digests_do_not_starve_the_other_images() {
    use crate::apps::image_gc::{DELETE_BUDGET, DELETE_FAILURES_MAX, DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, digests) = pushed(&registry, DELETE_FAILURES_MAX + 1);
    let (refused, good) = digests.split_at(DELETE_FAILURES_MAX);
    let refuses = Refuses::new(registry.clone(), refused);
    let turns = DeleteTurns::default();
    let first = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(first.deleted, 0);
    assert_eq!(first.failed.len(), digests.len(), "the good one is skipped");
    assert!(has(&registry, repo.tenant, repo.app, &good[0]));
    let second = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(second.deleted, 1, "the good one goes in the second run");
    assert!(!has(&registry, repo.tenant, repo.app, &good[0]));
    assert_eq!(
        second.failed,
        refused
            .iter()
            .cloned()
            .collect::<std::collections::HashSet<_>>()
    );
    // The registry lets them go: they go, and the process forgets them.
    refuses.refuse.lock().unwrap().clear();
    let third = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(
        (third.deleted, third.failed.len()),
        (refused.len() as u64, 0)
    );
    assert_eq!(turns.len(), 0);
}

/// Kimi review of SWEEP-FIX, round 4: a good digest that failed once (a passing registry error)
/// does not wait for ever behind digests that the registry refuses for good. All of them are
/// in the queue, the good one last: the run tries the refused ones and skips the good one,
/// which keeps its place; the next run tries it first and deletes it.
#[tokio::test]
async fn a_digest_that_failed_once_is_not_starved_by_refused_ones() {
    use crate::apps::image_gc::{DELETE_BUDGET, DELETE_FAILURES_MAX, DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, digests) = pushed(&registry, DELETE_FAILURES_MAX + 1);
    let (refused, good) = digests.split_at(DELETE_FAILURES_MAX);
    let refuses = Refuses::new(registry.clone(), refused);
    let turns = DeleteTurns::default();
    turns.remember(repo, &digests);
    let first = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(first.deleted, 0);
    assert_eq!(
        refuses.deletes.load(std::sync::atomic::Ordering::SeqCst),
        DELETE_FAILURES_MAX,
        "the refused ones trip the brake first"
    );
    assert!(has(&registry, repo.tenant, repo.app, &good[0]));
    let second = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(second.deleted, 1, "the good one goes in the next run");
    assert!(!has(&registry, repo.tenant, repo.app, &good[0]));
    assert_eq!(
        second.failed,
        refused
            .iter()
            .cloned()
            .collect::<std::collections::HashSet<_>>()
    );
}

/// Kimi review of SWEEP-FIX, round 5: two groups of refused digests before a good one cannot
/// take turns so that the good one is never tried. With `2 * DELETE_FAILURES_MAX` refused
/// digests first and an empty queue, the good one goes in the third run.
#[tokio::test]
async fn groups_of_refused_digests_do_not_starve_a_good_one() {
    use crate::apps::image_gc::{DELETE_BUDGET, DELETE_FAILURES_MAX, DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, digests) = pushed(&registry, 2 * DELETE_FAILURES_MAX + 1);
    let (refused, good) = digests.split_at(2 * DELETE_FAILURES_MAX);
    let refuses = Refuses::new(registry.clone(), refused);
    let turns = DeleteTurns::default();
    let mut runs = 0;
    while has(&registry, repo.tenant, repo.app, &good[0]) {
        runs += 1;
        assert!(runs <= 3, "the good image is still there after 3 runs");
        delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    }
    assert_eq!(runs, 3);
    assert_eq!(turns.len(), refused.len(), "only the refused ones wait");
    assert!(refused.iter().all(|d| turns.knows(repo, d)));
}

/// Kimi review of SWEEP-FIX, round 6, finding 1: new candidates that fail cannot keep a waiting
/// digest from its turn. The good digest waits behind refused ones; every run then brings
/// `DELETE_FAILURES_MAX` new refused digests: they queue behind it, and it goes in the second
/// run.
#[tokio::test]
async fn new_refused_digests_do_not_starve_a_waiting_one() {
    use crate::apps::image_gc::{DELETE_BUDGET, DELETE_FAILURES_MAX, DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, mut digests) = pushed(&registry, DELETE_FAILURES_MAX + 1);
    let good = digests[DELETE_FAILURES_MAX].clone();
    let refuses = Refuses::new(registry.clone(), &digests[..DELETE_FAILURES_MAX]);
    let turns = DeleteTurns::default();
    let first = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(first.deleted, 0, "the good one waits");
    for run in 0..DELETE_FAILURES_MAX {
        let new = OciDigest::of(format!("new refused image {run} of {}", repo.app.0).as_bytes());
        refuses.refuse.lock().unwrap().insert(new.clone());
        digests.insert(0, new);
    }
    let second = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(
        second.deleted, 1,
        "the waiting one goes before the new ones"
    );
    assert!(!has(&registry, repo.tenant, repo.app, &good));
}

/// Kimi review of SWEEP-FIX, round 6, finding 1: a new candidate whose delete hangs until the
/// end of the budget, in every run, cannot keep a waiting digest from its turn.
#[tokio::test]
async fn a_new_slow_digest_in_every_run_does_not_starve_a_waiting_one() {
    use crate::apps::image_gc::{DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, mut digests) = pushed(&registry, 2);
    let good = digests[1].clone();
    let refuses = Refuses::new(registry.clone(), &[]);
    refuses.slow.lock().unwrap().insert(digests[0].clone());
    let turns = DeleteTurns::default();
    let budget = Duration::from_millis(200);
    let first = delete_images(&refuses, repo, &digests, budget, &turns).await;
    assert_eq!(first.deleted, 0, "the slow one used the budget");
    assert!(has(&registry, repo.tenant, repo.app, &good));
    let new = OciDigest::of(format!("new slow image of {}", repo.app.0).as_bytes());
    refuses.slow.lock().unwrap().insert(new.clone());
    digests.insert(0, new);
    let second = delete_images(&refuses, repo, &digests, budget, &turns).await;
    assert_eq!(
        second.deleted, 1,
        "the waiting one goes before the new slow one"
    );
    assert!(!has(&registry, repo.tenant, repo.app, &good));
}

/// Kimi review of SWEEP-FIX, round 7: the queue of one repository is not reset by the runs of
/// another, however large. Runs of a repository with 10 000 candidates (the old bound of the
/// queues) between the runs of a small one: the good digest that waits in the small one
/// keeps its turn and goes in its second run.
#[tokio::test]
async fn a_large_repository_does_not_reset_the_queue_of_another() {
    use crate::apps::image_gc::{DELETE_BUDGET, DELETE_FAILURES_MAX, DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, digests) = pushed(&registry, DELETE_FAILURES_MAX + 1);
    let (refused, good) = digests.split_at(DELETE_FAILURES_MAX);
    let (other, many) = pushed(&registry, 10_000);
    let mut refuse = refused.to_vec();
    refuse.extend(many.iter().cloned());
    let refuses = Refuses::new(registry.clone(), &refuse);
    let turns = DeleteTurns::default();
    let first = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(first.deleted, 0, "the good one waits");
    delete_images(&refuses, other, &many, DELETE_BUDGET, &turns).await;
    let second = delete_images(&refuses, repo, &digests, DELETE_BUDGET, &turns).await;
    assert_eq!(second.deleted, 1, "the good one keeps its turn");
    assert!(!has(&registry, repo.tenant, repo.app, &good[0]));
    assert!(turns.knows(other, &many[0]), "the large queue stays too");
}

/// The queue of a repository that no run asked for in `DELETE_TURNS_IDLE` is forgotten (its
/// candidates are gone); a queue asked for within that time stays.
#[test]
fn an_idle_queue_is_forgotten() {
    use crate::apps::image_gc::{DELETE_TURNS_IDLE, DeleteTurns};
    let registry = MemoryRegistry::new();
    let (repo, digests) = pushed(&registry, 2);
    let (idle, old) = pushed(&registry, 2);
    let turns = DeleteTurns::default();
    turns.remember(idle, &old);
    let now = std::time::Instant::now();
    turns.order_at(repo, &digests, now + DELETE_TURNS_IDLE / 2);
    assert!(turns.knows(idle, &old[0]), "asked for within the idle time");
    turns.order_at(
        repo,
        &digests,
        now + DELETE_TURNS_IDLE + Duration::from_secs(1),
    );
    assert!(
        !turns.knows(idle, &old[0]),
        "idle for longer than the idle time"
    );
    assert!(turns.knows(repo, &digests[0]));
}

/// Kimi review of SWEEP-FIX, round 3, finding 3: a delete that hangs does not hold the app's
/// live switch past the budget. It is stopped when the budget ends and counts as failed, and
/// the rest are skipped.
#[tokio::test]
async fn a_slow_delete_stops_at_the_end_of_the_budget() {
    use crate::apps::image_gc::{DeleteTurns, delete_images};
    let registry = MemoryRegistry::new();
    let (repo, digests) = pushed(&registry, 3);
    let mut slow = Refuses::new(registry.clone(), &[]);
    slow.delay = Duration::from_secs(30);
    let start = std::time::Instant::now();
    let done = delete_images(
        &slow,
        repo,
        &digests,
        Duration::from_millis(200),
        &DeleteTurns::default(),
    )
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "the run outlived its budget: {:?}",
        start.elapsed()
    );
    assert_eq!((done.deleted, done.failed.len()), (0, digests.len()));
    assert_eq!(
        slow.deletes.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the first delete started"
    );
    for d in &digests {
        assert!(has(&registry, repo.tenant, repo.app, d));
    }
}

/// Kimi review of SWEEP-FIX, round 3, finding 2: a catalog that cannot be read never makes the
/// erasure of a deleted tenant a silent success (the client no longer reads a catalog
/// `NAME_UNKNOWN` as an empty catalog; this is the side of the service).
#[tokio::test]
async fn the_erasure_of_a_deleted_tenant_fails_without_a_catalog() {
    let (w, registry) = image_world(roomy()).await;
    let (repo, digests) = pushed(&registry, 1);
    let refuses = Arc::new(Refuses::new(registry.clone(), &[]));
    refuses
        .catalog_down
        .store(true, std::sync::atomic::Ordering::SeqCst);
    w.s.apps.set_image_registry(refuses.clone(), roomy());
    assert!(w.s.apps.sweep_images(repo.tenant).await.is_err());
    assert!(has(&registry, repo.tenant, repo.app, &digests[0]));
    refuses
        .catalog_down
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let r = w.s.apps.sweep_images(repo.tenant).await.unwrap();
    assert_eq!((r.erased, r.delete_failed), (1, 0), "{r:?}");
    assert!(!has(&registry, repo.tenant, repo.app, &digests[0]));
}
