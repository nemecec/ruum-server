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

/// Room for everything (the limits are not what the test is about).
fn roomy() -> ImageRoom {
    ImageRoom {
        tenant_quota: u64::MAX / 4,
        budget: u64::MAX / 4,
        reserve: 1,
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

    let r = w.s.apps.sweep_images(t).await.unwrap();
    for kept in ["v1", "v2", "open", "running"] {
        assert!(has(&registry, t, app, &digests[kept]), "{kept} was deleted");
    }
    assert_eq!(r.deleted, 3, "{r:?}");
    assert!(r.bytes > 1000, "{r:?}");
    for gone in ["expired", "failed"] {
        assert!(!has(&registry, t, app, &digests[gone]), "{gone} stayed");
    }
    assert!(!has(&registry, t, app, &orphan), "the orphan stayed");
    assert!(
        has(&registry, other.team.id, theirs_app, &theirs_digest),
        "another tenant's image was deleted"
    );
    // The released versions still run from their image: the live app answers.
    assert_eq!(w.live(app).await.is_some(), true);
    // Once the sandbox stops, the ended preview's image goes too; nothing else changes.
    w.idle(running.id).await;
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(r.deleted, 1, "{r:?}");
    assert!(!has(&registry, t, app, &digests["running"]));
    for kept in ["v1", "v2", "open"] {
        assert!(has(&registry, t, app, &digests[kept]), "{kept} was deleted");
    }
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!((r.deleted, r.marked), (0, 0), "{r:?}");
    // The sweep of all tenants reaches the other tenant.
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
        budget: u64::MAX / 4,
        reserve: 100,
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
            tenant_quota: u64::MAX / 4,
            budget: total + 50,
            reserve: 100,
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
    // A tenant that no longer exists: its repositories go whole at the sweep of all tenants;
    // the sweep of one tenant does the same.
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
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!((r.erased, r.failed), (2, 0), "{r:?}");
    assert!(registry.all_images().iter().all(|(r, _)| r.tenant != ghost));
    assert!(
        has(&registry, t, stays, &kept_digest),
        "a live tenant lost an image"
    );
    let ghost2 = TenantId(Uuid::now_v7());
    registry.push_sized(
        &WorkloadIdentity {
            tenant: ghost2,
            app: NodeId(Uuid::now_v7()),
            deployment: Uuid::now_v7(),
            environment: RtEnv::Live,
        },
        &OciDigest::of(b"x"),
        10,
    );
    assert_eq!(w.s.apps.sweep_images(ghost2).await.unwrap().erased, 1);
    assert!(
        registry
            .all_images()
            .iter()
            .all(|(r, _)| r.tenant != ghost2)
    );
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
    async fn delete(
        &self,
        r: ImageRepo,
        d: &OciDigest,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        self.inner.delete(r, d).await
    }
}
