//! End-to-end tests for card IMAGE-LIFE (decision 0011-2; backlogs T-304, W2S-4 of 2026-11-13,
//! T-303, T-311, T-301, I6-3D-3): version retention (live + last 10), rollback refusals before
//! anything changes, count-only defaults for every new deletion, cross-replica sweep leases, and
//! crash safety.

use super::deployments::node22::{Node22, Node22Settings};
use super::deployments::{CreateDeployment, PublishDeployment, Published, SourceRequest};
use super::image_gc::{DELETE_FAILURES_MAX, GHOST_BRAKE, ImageRoom};
use super::image_heal::HealAnswer;
use super::static_site::StaticSites;
use super::store::{DeploymentState, HealTrigger, KEPT_RELEASES};
use super::{AppConfig, AppDeployment, AppParts, AppService, CreateApp};
use crate::Services;
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::authz::Role;
use crate::error::{Error, ErrorCode};
use crate::identity::VerifiedLogin;
use crate::ids::{NodeId, TenantId, UserId};
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::runtime::images::{ImageRegistry, ImageRepo, StoredImage};
use crate::runtime::{
    MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage, OciDigest, RuntimeError,
    WorkloadIdentity,
};
use crate::tenants::{MemberRole, Tenant};
use async_trait::async_trait;
use bytes::Bytes;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

const STATIC_YAML: &[u8] = b"runtime: static\n";
const SERVER_YAML: &[u8] = b"runtime: node22\nstart: node server.js\n";
const URL: &str = "https://ruum.test";

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    member: UserId,
    folder: NodeId,
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn login(name: &str) -> VerifiedLogin {
    let run = Uuid::now_v7().simple().to_string();
    VerifiedLogin {
        issuer: "https://test.ruum.localhost".into(),
        subject: format!("{name}-{run}"),
        email: Some(format!("{name}-{run}@example.test")),
        email_verified: true,
        name: Some(name.into()),
        id_token: None,
    }
}

async fn world() -> World {
    let s = Services::in_memory();
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let member = s
        .identity
        .upsert_from_login(&login("member"))
        .await
        .unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Lifecycle Club".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
    let (_, token) = s
        .tenants
        .invite(&o, member.email.clone(), MemberRole::Member, None)
        .await
        .unwrap();
    s.tenants
        .accept_invitation(&Actor::user(member.id), &token)
        .await
        .unwrap();
    let folder = s
        .nodes
        .create(
            &o,
            NewNode {
                parent_id: team.root_node_id,
                name: "Projects".into(),
                kind: NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    World {
        s,
        team,
        owner: owner.id,
        member: member.id,
        folder,
    }
}

fn roomy() -> ImageRoom {
    ImageRoom {
        tenant_quota: u64::MAX / 4,
        budget: u64::MAX / 4,
        reserve: 1,
        grace: Duration::ZERO,
        ..ImageRoom::default()
    }
}

async fn image_world(room: ImageRoom) -> (World, Arc<MemoryRegistry>) {
    let mut w = world().await;
    let registry = MemoryRegistry::new();
    let usage = Arc::new(MemoryUsage::new());
    let mut parts = AppParts::memory(None);
    parts.runtime = Arc::new(MemoryDriver::new(registry.clone(), usage.clone()));
    super::install(&mut w.s, parts).unwrap();
    w.s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(registry.clone(), usage)),
        settings: Node22Settings::default(),
        tokens: None,
    });
    w.s.apps.set_image_registry(registry.clone(), room);
    (w, registry)
}

impl World {
    fn m(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    async fn app(&self, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.m(),
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: self.folder,
                    name: name.into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    async fn folder(&self, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let c = self.m();
        let folder = self
            .s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: self.folder,
                    name: name.into(),
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
        for (path, data) in files {
            let node = self
                .s
                .nodes
                .create(
                    &c,
                    NewNode {
                        parent_id: folder,
                        name: (*path).into(),
                        kind: NodeKind::File,
                        node_type: None,
                        link: None,
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value
                .id;
            self.s
                .transfers
                .put_content(&c, node, Bytes::copy_from_slice(data), None, None)
                .await
                .unwrap();
        }
        folder
    }

    async fn agent(&self, max_role: Role) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &self.m(),
                NewAgent {
                    name: format!("agent {}", Uuid::now_v7().simple()),
                    description: None,
                    scope: AgentScope {
                        subtree: None,
                        max_role,
                        expires_at: None,
                        budget: Budget::default(),
                    },
                },
            )
            .await
            .unwrap();
        Context {
            tenant: self.team.id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(self.member),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    async fn preview(&self, app: NodeId, folder: NodeId) -> AppDeployment {
        let d = self
            .s
            .apps
            .create_deployment(
                &self.m(),
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: folder,
                        version_id: None,
                    },
                    label: None,
                    draft: None,
                },
            )
            .await
            .unwrap();
        for _ in 0..200 {
            let cur = self
                .s
                .apps
                .get_deployment(&self.m(), app, d.id, Duration::from_millis(200))
                .await
                .unwrap();
            if !cur.state.is_moving() {
                assert_eq!(cur.state, DeploymentState::Ready, "{:?}", cur.stages);
                return cur;
            }
        }
        panic!("deployment {} did not settle", d.id);
    }

    async fn server_preview(&self, app: NodeId, tag: &str) -> AppDeployment {
        let js = format!(
            "require('http').createServer((q, s) => s.end('{tag}')).listen(process.env.PORT)\n"
        );
        let src = self
            .folder(
                &format!("srv-{tag}-{}", Uuid::now_v7().simple()),
                &[("app.yaml", SERVER_YAML), ("server.js", js.as_bytes())],
            )
            .await;
        self.preview(app, src).await
    }

    async fn static_preview(&self, app: NodeId, files: &[(&str, &[u8])]) -> AppDeployment {
        let mut all = vec![("app.yaml", STATIC_YAML)];
        all.extend_from_slice(files);
        let src = self
            .folder(&format!("st-{}", Uuid::now_v7().simple()), &all)
            .await;
        self.preview(app, src).await
    }

    async fn publish(&self, c: &Context, app: NodeId, id: Uuid) -> crate::error::Result<Published> {
        self.s
            .apps
            .publish_deployment(c, app, id, PublishDeployment::default(), URL)
            .await
    }

    /// Publishes a preview, and ends it as its last day does: an open preview keeps its image and
    /// files for itself.
    async fn publish_live(&self, app: NodeId, preview_id: Uuid) -> AppDeployment {
        let Published::Live(dep) = self.publish(&self.m(), app, preview_id).await.unwrap() else {
            panic!("expected live release");
        };
        let store = self.s.apps.store();
        let ended = store.set_deployment_state(self.team.id, preview_id, DeploymentState::Expired);
        assert!(ended.await.unwrap());
        *dep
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
            .expect("image digest");
        OciDigest::parse(&d).unwrap()
    }

    async fn live(&self, app: NodeId) -> Option<Uuid> {
        self.s
            .apps
            .store()
            .get_app(self.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id
    }

    async fn sweep_twice(&self) -> super::image_gc::ImageSweepReport {
        // First pass marks newly unkept rows; second pass sees grace=0 elapsed and sweeps them.
        self.s.apps.sweep_images(self.team.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.s.apps.sweep_images(self.team.id).await.unwrap()
    }
}

fn api_reason(err: Error) -> (ErrorCode, Option<String>) {
    let api = err.to_api();
    let reason = api
        .details
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(|r| r.as_str())
        .map(str::to_owned);
    (api.code, reason)
}

fn push_into(registry: &MemoryRegistry, tenant: TenantId, app: NodeId, seed: &[u8]) -> OciDigest {
    let digest = OciDigest::of(seed);
    registry.push_sized(
        &WorkloadIdentity {
            tenant,
            app,
            deployment: Uuid::now_v7(),
            environment: crate::runtime::Environment::Preview,
        },
        &digest,
        10,
    );
    digest
}

async fn has_image(
    registry: &MemoryRegistry,
    tenant: TenantId,
    app: NodeId,
    digest: &OciDigest,
) -> bool {
    ImageRegistry::contains(registry, ImageRepo { tenant, app }, digest)
        .await
        .unwrap()
}

/// every new deletion switch defaults to `false` in `AppConfig`, `AppConfig::from_lookup`
/// and `AppService`.
#[tokio::test]
async fn default_config_disables_all_new_deletions() {
    let def = AppConfig::default();
    assert!(!def.reclaim_old_versions);
    assert!(!def.tombstone_erase);
    assert!(!def.delete_legacy_static);

    let none = AppConfig::from_lookup(|_| None);
    assert!(!none.reclaim_old_versions);
    assert!(!none.tombstone_erase);
    assert!(!none.delete_legacy_static);

    let on = AppConfig::from_lookup(|k| match k {
        "RUUM_APP_VERSION_RECLAIM" => Some("on".into()),
        "RUUM_APP_TOMBSTONE_ERASE" => Some("true".into()),
        "RUUM_STATIC_DELETE_LEGACY" => Some("1".into()),
        _ => None,
    });
    assert!(on.reclaim_old_versions);
    assert!(on.tombstone_erase);
    assert!(on.delete_legacy_static);

    let w = world().await;
    assert!(!w.s.apps.reclaim_old_versions());
    assert!(!w.s.apps.tombstone_erase());
    assert!(!w.s.apps.delete_legacy_static());
}

/// backlog T-304: a space that publishes 50 times under a
/// bounded image quota still can once old-version reclamation is enabled; the live version and
/// the last 10 versions keep their images and can always be rolled back to; older versions are
/// marked reclaimed, refuse rollback clearly before anything changes, and are never rebuilt by
/// `image_heal`.
#[tokio::test]
async fn fifty_publishes_succeed_under_quota_and_kept_versions_roll_back() {
    let (w, registry) = image_world(roomy()).await;
    w.s.apps.set_reclaim_old_versions(true);
    let t = w.team.id;
    let app = w.app("Fifty").await;

    // Publish version 1 first to measure one image's size and set a quota that fits ~16 images,
    // far less than 50 distinct versions.
    let p1 = w.server_preview(app, "v01").await;
    let l1 = w.publish_live(app, p1.id).await;
    let one_image = w.s.apps.image_bytes(t).await.unwrap();
    assert!(one_image > 0);
    w.s.apps.set_image_registry(
        registry.clone(),
        ImageRoom {
            tenant_quota: one_image * 18,
            budget: u64::MAX / 4,
            reserve: one_image,
            grace: Duration::ZERO,
            ..ImageRoom::default()
        },
    );

    let mut releases = vec![l1];
    for n in 2..=50 {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let p = w.server_preview(app, &format!("v{n:02}")).await;
        let live = w.publish_live(app, p.id).await;
        releases.push(live);
        // Periodically reclaim old versions so the 18-image quota never blocks publishing to 50.
        if n % 4 == 0 || n == 50 {
            w.sweep_twice().await;
        }
    }
    assert_eq!(releases.len(), 50);

    // The live version (index 49) and the last 10 previous versions (indices 39..49) still have
    // their images and are not reclaimed.
    for dep in &releases[releases.len() - KEPT_RELEASES - 1..] {
        let row =
            w.s.apps
                .store()
                .get_deployment(t, app, dep.id)
                .await
                .unwrap()
                .unwrap();
        assert!(
            row.artifacts_reclaimed_at.is_none(),
            "kept release reclaimed"
        );
        let d = w.digest(app, dep.id).await;
        assert!(has_image(&registry, t, app, &d).await, "kept image deleted");
    }

    // Older versions (e.g., index 0) are marked reclaimed, their images are gone, and rolling
    // back via publish_deployment, restore_version, or an agent refuses immediately with 409
    // version_reclaimed before changing anything.
    let oldest = &releases[0];
    let oldest_row =
        w.s.apps
            .store()
            .get_deployment(t, app, oldest.id)
            .await
            .unwrap()
            .unwrap();
    assert!(oldest_row.artifacts_reclaimed_at.is_some());
    let old_digest = w.digest(app, oldest.id).await;
    assert!(!has_image(&registry, t, app, &old_digest).await);

    let live_before = w.live(app).await;
    let (code, reason) = api_reason(w.publish(&w.m(), app, oldest.id).await.unwrap_err());
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));
    assert_eq!(w.live(app).await, live_before);

    let (code, reason) = api_reason(
        w.s.apps
            .restore_version(&w.m(), app, oldest.version_id.unwrap())
            .await
            .unwrap_err(),
    );
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));
    assert_eq!(w.live(app).await, live_before);

    // An agent also gets 409 version_reclaimed immediately without opening an approval.
    let agent = w.agent(Role::Edit).await;
    let (code, reason) = api_reason(w.publish(&agent, app, oldest.id).await.unwrap_err());
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));

    // image_heal never rebuilds a reclaimed release.
    assert_eq!(
        w.s.apps
            .request_image_heal(&oldest_row, HealTrigger::Release)
            .await,
        HealAnswer::NotPossible
    );

    // Rolling back to the oldest kept version (10th previous) succeeds.
    let tenth_previous = &releases[releases.len() - KEPT_RELEASES - 1];
    let restored =
        w.s.apps
            .restore_version(&w.m(), app, tenth_previous.version_id.unwrap())
            .await
            .unwrap();
    assert_eq!(restored.value.restored_from, tenth_previous.version_id);
    assert_ne!(w.live(app).await, live_before);
}

/// when an old (>10th) release shares an image digest with the live version or an open
/// preview, sweeping never deletes that shared digest from the registry.
#[tokio::test]
async fn shared_image_digest_is_never_deleted_while_kept_version_needs_it() {
    let (w, registry) = image_world(roomy()).await;
    w.s.apps.set_reclaim_old_versions(true);
    let t = w.team.id;
    let app = w.app("Shared").await;

    // v1 and the live version v13 share the exact same image digest (identical source).
    // v2 shares its digest with an open preview.
    // v3 has an unshared digest.
    let p1 = w.server_preview(app, "shared-with-live").await;
    let l1 = w.publish_live(app, p1.id).await;
    let d_live_shared = w.digest(app, l1.id).await;

    let p2 = w.server_preview(app, "shared-with-preview").await;
    let l2 = w.publish_live(app, p2.id).await;
    let d_preview_shared = w.digest(app, l2.id).await;

    let p3 = w.server_preview(app, "only-old").await;
    let l3 = w.publish_live(app, p3.id).await;
    let d_old_only = w.digest(app, l3.id).await;

    for i in 4..=13 {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let p = w.server_preview(app, &format!("mid-{i}")).await;
        w.publish_live(app, p.id).await;
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    // Live version 14 uses the exact same content as v1 -> same digest.
    let p14 = w.server_preview(app, "shared-with-live").await;
    let l14 = w.publish_live(app, p14.id).await;
    assert_eq!(w.digest(app, l14.id).await, d_live_shared);

    // An open preview uses the exact same content as v2 -> same digest.
    let open = w.server_preview(app, "shared-with-preview").await;
    assert_eq!(w.digest(app, open.id).await, d_preview_shared);

    w.sweep_twice().await;

    // Shared digests stay in the registry; unshared old digest is deleted.
    assert!(
        has_image(&registry, t, app, &d_live_shared).await,
        "digest shared with live release was deleted"
    );
    assert!(
        has_image(&registry, t, app, &d_preview_shared).await,
        "digest shared with open preview was deleted"
    );
    assert!(
        !has_image(&registry, t, app, &d_old_only).await,
        "unshared old digest was not deleted"
    );
}

/// with `RUUM_APP_VERSION_RECLAIM` off (the default), ended previews are still deleted
/// as before, while old (>10th) releases stay usable and the sweep only counts what it would
/// reclaim and delete (excluding shared digests).
#[tokio::test]
async fn old_version_reclamation_is_count_only_when_disabled() {
    let (w, registry) = image_world(roomy()).await;
    assert!(!w.s.apps.reclaim_old_versions());
    let t = w.team.id;
    let app = w.app("DryRun").await;

    // v1 is the content that is live again as v13, so it counts as the newest; v2 is old.
    let p1 = w.server_preview(app, "same-as-live").await;
    let l1 = w.publish_live(app, p1.id).await;
    let p2 = w.server_preview(app, "old-unique").await;
    let l2 = w.publish_live(app, p2.id).await;
    let d2 = w.digest(app, l2.id).await;

    for i in 3..=12 {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let p = w.server_preview(app, &format!("kept-{i}")).await;
        w.publish_live(app, p.id).await;
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    let p13 = w.server_preview(app, "same-as-live").await;
    w.publish_live(app, p13.id).await;

    // An expired preview: existing deletion must still remove it even with the new switch off.
    let ended = w.server_preview(app, "ended-preview").await;
    let d_ended = w.digest(app, ended.id).await;
    assert!(
        w.s.apps
            .store()
            .set_deployment_state(t, ended.id, DeploymentState::Expired)
            .await
            .unwrap()
    );

    let r = w.sweep_twice().await;
    assert_eq!(r.deleted, 1, "ended preview should still be deleted: {r:?}");
    assert!(!has_image(&registry, t, app, &d_ended).await);
    assert_eq!(r.would_reclaim_releases, 1, "v2: {r:?}");
    assert_eq!(
        r.would_delete_release_images, 1,
        "only v2's unshared digest: {r:?}"
    );
    assert!(r.would_free_release_bytes > 0, "{r:?}");

    // Nothing was reclaimed on v1 or v2, and v2's image stays usable for rollback.
    for id in [l1.id, l2.id] {
        let row =
            w.s.apps
                .store()
                .get_deployment(t, app, id)
                .await
                .unwrap()
                .unwrap();
        assert!(row.artifacts_reclaimed_at.is_none());
    }
    assert!(has_image(&registry, t, app, &d2).await);
    let Published::Live(_) = w.publish(&w.m(), app, l2.id).await.unwrap() else {
        panic!("rollback to un-reclaimed old release should succeed while switch is off");
    };
}

/// backlog W2S-4 (2026-11-13): static site GC keeps live + last 10
/// versions, counts old releases when reclamation is off, reclaims old releases and frees quota
/// when enabled (keeping files shared with kept versions), and refuses rollback clearly before
/// anything changes when a version was reclaimed or its files are gone.
#[tokio::test]
async fn static_release_retention_reclaims_old_versions_and_keeps_shared_files() {
    let w = world().await;
    let t = w.team.id;
    let app = w.app("StaticLife").await;

    let shared_css = b"body { color: green; }\n";
    let mut releases = Vec::new();
    for i in 1..=14usize {
        let unique = format!("<h1>Version {i} {}</h1>", "x".repeat(256));
        let p = w
            .static_preview(
                app,
                &[
                    ("index.html", unique.as_bytes()),
                    ("shared.css", shared_css),
                ],
            )
            .await;
        let live = w.publish_live(app, p.id).await;
        releases.push(live);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // Also add an expired static preview: existing deletion must still collect it when off.
    let exp = w
        .static_preview(app, &[("index.html", b"<h1>Expired preview</h1>")])
        .await;
    assert!(
        w.s.apps
            .store()
            .set_deployment_state(t, exp.id, DeploymentState::Expired)
            .await
            .unwrap()
    );

    // Switch off (default): expired preview goes, old releases (v1..v3) stay and are counted.
    let dry =
        w.s.apps
            .collect_static(t, time::Duration::ZERO, Duration::from_secs(5))
            .await
            .unwrap();
    assert!(dry.indexes_deleted >= 1, "expired preview index: {dry:?}");
    assert_eq!(dry.would_reclaim_releases, 3, "v1..v3: {dry:?}");
    assert_eq!(
        dry.would_delete_release_files, 3,
        "exclusive htmls: {dry:?}"
    );
    assert!(dry.would_free_release_bytes > 0, "{dry:?}");
    assert!(
        w.s.apps
            .sites()
            .read_index(t, releases[0].id)
            .await
            .unwrap()
            .is_some()
    );

    // Turn switch on: v1..v3 are marked reclaimed and collected; live + last 10 + shared.css stay.
    w.s.apps.set_reclaim_old_versions(true);
    let bytes_before = w.s.apps.sites().stored_bytes(t).await.unwrap();
    let gc =
        w.s.apps
            .collect_static(t, time::Duration::ZERO, Duration::from_secs(5))
            .await
            .unwrap();
    assert_eq!(gc.indexes_deleted, 3, "{gc:?}");
    assert_eq!(
        gc.files_deleted, 3,
        "exclusive files only, not shared.css: {gc:?}"
    );
    let bytes_after = w.s.apps.sites().stored_bytes(t).await.unwrap();
    assert!(bytes_after < bytes_before);

    // Live (v14) still serves shared.css and can be checked cleanly.
    let live_id = releases.last().unwrap().id;
    w.s.apps
        .sites()
        .check_site_present(t, live_id)
        .await
        .unwrap();

    // Rolling back to reclaimed v1 refuses immediately with 409 version_reclaimed.
    let live_before = w.live(app).await;
    let (code, reason) = api_reason(w.publish(&w.m(), app, releases[0].id).await.unwrap_err());
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));
    assert_eq!(w.live(app).await, live_before);

    // Rolling back to kept v4 (10th previous) succeeds.
    let kept = &releases[3];
    let Published::Live(_) = w.publish(&w.m(), app, kept.id).await.unwrap() else {
        panic!("kept static version should roll back");
    };

    // If a kept version's static index disappears without `artifacts_reclaimed_at`, rollback
    // still refuses clearly with 409 version_files_gone before changing anything.
    let missing = &releases[4];
    w.s.apps.sites().delete_index(t, missing.id).await.unwrap();
    let live_before = w.live(app).await;
    let (code, reason) = api_reason(w.publish(&w.m(), app, missing.id).await.unwrap_err());
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_files_gone"));
    assert_eq!(w.live(app).await, live_before);
}

/// Counting wrapper over [`MemoryRegistry`] that counts `repositories()` calls.
struct CountingCatalog {
    inner: Arc<MemoryRegistry>,
    catalog_calls: AtomicUsize,
}

#[async_trait]
impl ImageRegistry for CountingCatalog {
    fn name(&self) -> &str {
        "counting-catalog"
    }
    async fn repositories(&self) -> Result<Vec<ImageRepo>, RuntimeError> {
        self.catalog_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.repositories().await
    }
    async fn tagged(&self, repo: ImageRepo) -> Result<Vec<StoredImage>, RuntimeError> {
        self.inner.tagged(repo).await
    }
    async fn image(
        &self,
        repo: ImageRepo,
        digest: &OciDigest,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        self.inner.image(repo, digest).await
    }
    async fn contains(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        ImageRegistry::contains(&*self.inner, repo, digest).await
    }
    async fn delete(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        self.inner.delete(repo, digest).await
    }
}

/// backlog T-303: two servers sharing one store never do the periodic
/// image sweep or static GC twice; and `image_bytes` derives tenant repositories from app rows
/// without paging the global `_catalog`.
#[tokio::test]
async fn two_servers_never_run_image_or_static_sweep_twice() {
    let (w, registry) = image_world(roomy()).await;
    let app = w.app("LeaseApp").await;
    let p = w.server_preview(app, "live").await;
    w.publish_live(app, p.id).await;

    let counting = Arc::new(CountingCatalog {
        inner: registry.clone(),
        catalog_calls: AtomicUsize::new(0),
    });
    w.s.apps.set_image_registry(counting.clone(), roomy());

    // T-303: tenant_bytes / image_bytes never calls repositories() (_catalog).
    let used = w.s.apps.image_bytes(w.team.id).await.unwrap();
    assert!(used > 0);
    assert_eq!(counting.catalog_calls.load(Ordering::SeqCst), 0);

    // Second server replica sharing the same store and registry.
    let replica = AppService::new(w.s.apps.deps().clone());
    replica.set_image_registry(counting.clone(), roomy());

    let lease = Duration::from_secs(60);
    let cooldown = Duration::from_secs(60);
    let first =
        w.s.apps
            .sweep_images_all_scheduled(lease, cooldown)
            .await
            .unwrap();
    assert!(first.is_some());
    assert_eq!(counting.catalog_calls.load(Ordering::SeqCst), 1);

    let second = replica
        .sweep_images_all_scheduled(lease, cooldown)
        .await
        .unwrap();
    assert!(second.is_none(), "second server must not sweep twice");
    assert_eq!(
        counting.catalog_calls.load(Ordering::SeqCst),
        1,
        "second server must make zero registry catalog calls"
    );

    // Static GC lease: only the first server runs within the cooldown window.
    let s1 =
        w.s.apps
            .collect_static_all_scheduled(time::Duration::ZERO, lease, cooldown)
            .await
            .unwrap();
    assert!(s1.is_some());
    let s2 = replica
        .collect_static_all_scheduled(time::Duration::ZERO, lease, cooldown)
        .await
        .unwrap();
    assert!(s2.is_none(), "second server must not run static GC twice");
}

/// Registry wrapper that checks `artifacts_reclaimed_at` is already committed BEFORE `delete()`
/// runs, then simulates a mid-sweep crash by returning an error on the first delete.
struct CrashOnDelete {
    inner: Arc<MemoryRegistry>,
    store: Arc<dyn super::store::AppStore>,
    target_dep: Uuid,
    saw_reclaimed_before_delete: AtomicUsize,
}

#[async_trait]
impl ImageRegistry for CrashOnDelete {
    fn name(&self) -> &str {
        "crash-on-delete"
    }
    async fn repositories(&self) -> Result<Vec<ImageRepo>, RuntimeError> {
        self.inner.repositories().await
    }
    async fn tagged(&self, repo: ImageRepo) -> Result<Vec<StoredImage>, RuntimeError> {
        self.inner.tagged(repo).await
    }
    async fn image(
        &self,
        repo: ImageRepo,
        digest: &OciDigest,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        self.inner.image(repo, digest).await
    }
    async fn contains(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        ImageRegistry::contains(&*self.inner, repo, digest).await
    }
    async fn delete(&self, repo: ImageRepo, _digest: &OciDigest) -> Result<bool, RuntimeError> {
        let row = self
            .store
            .get_deployment(repo.tenant, repo.app, self.target_dep)
            .await
            .unwrap()
            .unwrap();
        if row.artifacts_reclaimed_at.is_some() {
            self.saw_reclaimed_before_delete
                .fetch_add(1, Ordering::SeqCst);
        }
        Err(RuntimeError::Unavailable {
            reason: "simulated crash mid-delete".into(),
        })
    }
}

/// `artifacts_reclaimed_at` is committed BEFORE any registry manifest delete; a crash
/// mid-sweep never leaves a version that looks usable, and a later sweep finishes deleting its
/// image even if `RUUM_APP_VERSION_RECLAIM` was turned off afterwards.
#[tokio::test]
async fn crash_mid_sweep_leaves_no_version_that_looks_usable() {
    let (w, registry) = image_world(roomy()).await;
    w.s.apps.set_reclaim_old_versions(true);
    let t = w.team.id;
    let app = w.app("CrashSafe").await;

    let mut releases = Vec::new();
    for i in 1..=(KEPT_RELEASES + 2) {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let p = w.server_preview(app, &format!("r{i}")).await;
        releases.push(w.publish_live(app, p.id).await);
    }
    let old = &releases[0];
    let old_digest = w.digest(app, old.id).await;

    // First sweep marks the old release unkept; second sweep attempts deletion under CrashOnDelete.
    w.s.apps.sweep_images(t).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    let crash = Arc::new(CrashOnDelete {
        inner: registry.clone(),
        store: w.s.apps.store().clone(),
        target_dep: old.id,
        saw_reclaimed_before_delete: AtomicUsize::new(0),
    });
    w.s.apps.set_image_registry(crash.clone(), roomy());
    let r = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(r.delete_failed, 1, "{r:?}");
    assert_eq!(
        crash.saw_reclaimed_before_delete.load(Ordering::SeqCst),
        1,
        "artifacts_reclaimed_at must be committed BEFORE calling registry.delete"
    );

    // Even though the delete failed mid-sweep, the version already refuses rollback clearly.
    let (code, reason) = api_reason(w.publish(&w.m(), app, old.id).await.unwrap_err());
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));

    // Restore the registry and turn the reclamation switch OFF: the already-reclaimed version's
    // orphaned image still finishes getting deleted on the next sweep.
    w.s.apps.set_image_registry(registry.clone(), roomy());
    w.s.apps.set_reclaim_old_versions(false);
    let finish = w.s.apps.sweep_images(t).await.unwrap();
    assert_eq!(finish.deleted, 1, "{finish:?}");
    assert!(!has_image(&registry, t, app, &old_digest).await);
}

/// Card IMAGE-LIFE (Kimi review, 3): an image that a build pushes after the purge of its app counts
/// for the space's quota until the sweep erases it.
#[tokio::test]
async fn a_late_image_of_a_purged_app_counts_for_the_quota() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Purged").await;
    let preview = w.server_preview(app, "purged").await;
    let digest = w.digest(app, preview.id).await;
    let repo = ImageRepo { tenant: t, app };
    registry.delete(repo, &digest).await.unwrap();
    w.s.apps.store().remove_app(t, app).await.unwrap();
    assert_eq!(w.s.apps.image_bytes(t).await.unwrap(), 0);
    let late = push_into(&registry, t, app, b"late");
    let used = w.s.apps.image_bytes(t).await.unwrap();
    assert!(used > 0);
    let full = ImageRoom {
        tenant_quota: used,
        ..roomy()
    };
    w.s.apps.set_image_registry(registry.clone(), full);
    let e = w.s.apps.check_image_room(t, true).await.unwrap_err();
    assert_eq!(api_reason(e).0, ErrorCode::QuotaExceeded);
    // Another space pays nothing for it.
    assert_eq!(w.s.apps.image_bytes(TenantId::new()).await.unwrap(), 0);
    registry.delete(repo, &late).await.unwrap();
    w.s.apps.check_image_room(t, true).await.unwrap();
}

/// backlog T-301 (erasure half): durable purge tombstones are recorded when apps are
/// purged; while `RUUM_APP_TOMBSTONE_ERASE` is off, tombstoned repos still obey the ghost brake
/// and count `would_erase_tombstoned`; when enabled, tombstoned repos are erased immediately
/// even above `GHOST_BRAKE`, while non-tombstoned ghosts above the brake stay held.
#[tokio::test]
async fn tombstone_erasure_is_off_by_default_and_bypasses_brake_when_enabled() {
    let (w, registry) = image_world(roomy()).await;
    assert!(!w.s.apps.tombstone_erase());
    let t = w.team.id;

    // Create and remove GHOST_BRAKE + 1 apps so each gets a durable purge tombstone, then push
    // a late image into each of their repositories.
    let mut tomb_repos = Vec::new();
    for i in 0..=GHOST_BRAKE {
        let a = w.app(&format!("Purged{i}")).await;
        w.server_preview(a, &format!("purged-{i}")).await;
        w.s.apps.store().remove_app(t, a).await.unwrap();
        let d = push_into(&registry, t, a, format!("tomb-{i}").as_bytes());
        tomb_repos.push((a, d));
    }

    // Switch off: brake holds all of them and counts `would_erase_tombstoned`.
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!(r.erased, 0, "{r:?}");
    assert_eq!(r.held, (GHOST_BRAKE + 1) as u64, "{r:?}");
    assert_eq!(r.would_erase_tombstoned, (GHOST_BRAKE + 1) as u64, "{r:?}");
    for (a, d) in &tomb_repos {
        assert!(has_image(&registry, t, *a, d).await);
    }

    // Also add GHOST_BRAKE + 1 non-tombstoned ghost apps (no remove_app).
    let mut untomb_repos = Vec::new();
    for i in 0..=GHOST_BRAKE {
        let a = NodeId(Uuid::now_v7());
        let d = push_into(&registry, t, a, format!("ghost-{i}").as_bytes());
        untomb_repos.push((a, d));
    }

    // Switch on: tombstoned repos are erased immediately; non-tombstoned ghosts over the brake
    // still stay held.
    w.s.apps.set_tombstone_erase(true);
    let r = w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!(r.erased, (GHOST_BRAKE + 1) as u64, "{r:?}");
    assert_eq!(r.held, (GHOST_BRAKE + 1) as u64, "{r:?}");
    for (a, d) in &tomb_repos {
        assert!(!has_image(&registry, t, *a, d).await);
    }
    for (a, d) in &untomb_repos {
        assert!(has_image(&registry, t, *a, d).await);
    }
    // The tombstones stay while a build of the app could still push, and go after that; one whose
    // repository has an image again stays.
    let left = || async {
        let mut left = 0;
        for (a, _) in &tomb_repos {
            let there = w.s.apps.store().purge_tombstone(t, *a).await.unwrap();
            left += usize::from(there.is_some());
        }
        left
    };
    assert_eq!(left().await, tomb_repos.len());
    w.s.apps.set_tombstone_erase(false);
    push_into(&registry, t, tomb_repos[0].0, b"late");
    let drained = ImageRoom {
        drain: Duration::ZERO,
        ..roomy()
    };
    w.s.apps.set_image_registry(registry.clone(), drained);
    w.s.apps.sweep_images_all().await.unwrap();
    assert_eq!(left().await, 1);
}

/// A sweep gives a version up while a rollback to it waits for the app's live switch: nothing goes
/// live, and the answer says why. While a person thinks about an agent's request, no sweep gives the
/// version up.
#[tokio::test]
async fn a_version_given_up_meanwhile_does_not_go_live() {
    let (w, _registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Meanwhile").await;
    let mut releases = Vec::new();
    for i in 1..=3 {
        let p = w.server_preview(app, &format!("m{i}")).await;
        releases.push(w.publish_live(app, p.id).await);
    }
    let live = w.live(app).await;
    let store = w.s.apps.store();

    let switch = w.s.apps.lock_live_switch(t, app).await.unwrap();
    let (apps, member, version) = (w.s.apps.clone(), w.m(), releases[0].version_id.unwrap());
    let waits =
        tokio::spawn(async move { apps.restore_version(&member, app, version).await.map(drop) });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waits.is_finished(), "it waits for the switch");
    let marked = store.mark_versions_reclaimed(t, &[releases[0].id]).await;
    assert_eq!(marked.unwrap(), vec![releases[0].id]);
    drop(switch);
    let (code, reason) = api_reason(waits.await.unwrap().unwrap_err());
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));
    assert_eq!(w.live(app).await, live);

    // Given up before it asks: refused at once, without the switch.
    let switch = w.s.apps.lock_live_switch(t, app).await.unwrap();
    let (member, version) = (w.m(), releases[0].version_id.unwrap());
    let at_once = w.s.apps.restore_version(&member, app, version);
    let at_once = tokio::time::timeout(Duration::from_secs(5), at_once).await;
    let (_, reason) = api_reason(at_once.expect("it waits").map(drop).unwrap_err());
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));
    drop(switch);

    // A static site: its collection marks under the site lock, for which a rollback waits last.
    let still = w.app("Meanwhile site").await;
    let mut sites = Vec::new();
    for i in 1..=2 {
        let page = format!("<h1>{i}</h1>");
        let p = w
            .static_preview(still, &[("index.html", page.as_bytes())])
            .await;
        sites.push(w.publish_live(still, p.id).await);
    }
    let live_site = w.live(still).await;
    let wait = Duration::from_secs(5);
    let lock = w.s.apps.lock_sites(t, true, wait).await.unwrap();
    let (apps, member, version) = (w.s.apps.clone(), w.m(), sites[0].version_id.unwrap());
    let waits = tokio::spawn(async move {
        apps.restore_version(&member, still, version)
            .await
            .map(drop)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waits.is_finished(), "it waits for the site lock");
    let marked = store.mark_versions_reclaimed(t, &[sites[0].id]).await;
    assert_eq!(marked.unwrap(), vec![sites[0].id]);
    drop(lock);
    let (_, reason) = api_reason(waits.await.unwrap().unwrap_err());
    assert_eq!(reason.as_deref(), Some("version_reclaimed"));
    assert_eq!(w.live(still).await, live_site);

    let agent = w.agent(Role::Manage).await;
    let Published::ApprovalRequired(v) = w.publish(&agent, app, releases[1].id).await.unwrap()
    else {
        panic!("an agent's rollback waits for a person");
    };
    // While the request is open no sweep gives the version up, so a yes takes it live.
    let marked = store.mark_versions_reclaimed(t, &[releases[1].id]).await;
    assert_eq!(marked.unwrap(), Vec::<Uuid>::new());
    let id: Uuid = v["approval"]["id"].as_str().unwrap().parse().unwrap();
    let yes = serde_json::from_value(serde_json::json!({
        "decision": "approve", "review_rules": super::approvals::REVIEW_RULES,
    }))
    .unwrap();
    w.s.apps
        .decide_approval(&w.s, &w.m(), app, id, yes, URL)
        .await
        .unwrap();
    let req = serde_json::from_value(serde_json::json!({ "approval_id": id })).unwrap();
    let done =
        w.s.apps
            .publish_deployment(&agent, app, releases[1].id, req, URL)
            .await
            .unwrap();
    assert!(matches!(done, Published::Live(_)));
    assert_ne!(w.live(app).await, live);
}

/// A sweep that takes longer than its lease keeps it; one that lost it, or cannot renew it, stops
/// before another server begins (backlog T-303).
#[tokio::test]
async fn a_long_sweep_keeps_its_lease_and_a_late_holder_stops() {
    use super::store::SweepKind::ImageGc;
    let w = world().await;
    let other = AppService::new(w.s.apps.deps().clone());
    let (lease, none) = (Duration::from_millis(300), Duration::ZERO);
    let long = w.s.apps.under_sweep_lease(ImageGc, lease, none, async {
        tokio::time::sleep(lease * 4).await;
        Ok(1)
    });
    let second = async {
        // Later than the first lease without a renewal.
        tokio::time::sleep(lease * 2).await;
        other
            .under_sweep_lease(ImageGc, lease, none, async { Ok(2) })
            .await
            .unwrap()
    };
    let (long, second) = tokio::join!(long, second);
    assert_eq!((long.unwrap(), second), (Some(1), None));

    // This server sleeps past its lease, and another one takes it: the delete that runs ends, no
    // other one begins, and the other one's lease stays.
    let (ended, went_on) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let store = w.s.apps.store();
    let thief = Uuid::now_v7();
    let late = w.s.apps.under_sweep_lease(ImageGc, lease, none, async {
        std::thread::sleep(lease * 2);
        assert!(store.claim_sweep_lease(ImageGc, thief, lease * 100).await?);
        tokio::time::sleep(lease).await;
        ended.fetch_add(1, Ordering::SeqCst);
        if !super::sweep_lease::must_stop() {
            went_on.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    });
    assert_eq!(late.await.unwrap(), None);
    assert_eq!(ended.load(Ordering::SeqCst), 1, "the delete was dropped");
    assert_eq!(went_on.load(Ordering::SeqCst), 0);
    assert!(!super::sweep_lease::must_stop(), "only inside a sweep");
    assert!(
        store
            .renew_sweep_lease(ImageGc, thief, lease)
            .await
            .unwrap()
    );
    store
        .finish_sweep_lease(ImageGc, thief, none)
        .await
        .unwrap();

    // The answer to the claim comes when the lease is over already: nothing begins.
    let begun = AtomicUsize::new(0);
    let too_late = w.s.apps.under_sweep_lease(ImageGc, none, none, async {
        begun.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_eq!(too_late.await.unwrap(), None);
    assert_eq!(begun.load(Ordering::SeqCst), 0);
}

/// Registry wrapper that refuses to delete any digest in `refuse`.
struct RefuseSet {
    inner: Arc<MemoryRegistry>,
    refuse: Mutex<HashSet<OciDigest>>,
}

#[async_trait]
impl ImageRegistry for RefuseSet {
    fn name(&self) -> &str {
        "refuse-set"
    }
    async fn repositories(&self) -> Result<Vec<ImageRepo>, RuntimeError> {
        self.inner.repositories().await
    }
    async fn tagged(&self, repo: ImageRepo) -> Result<Vec<StoredImage>, RuntimeError> {
        self.inner.tagged(repo).await
    }
    async fn image(
        &self,
        repo: ImageRepo,
        digest: &OciDigest,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        self.inner.image(repo, digest).await
    }
    async fn contains(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        ImageRegistry::contains(&*self.inner, repo, digest).await
    }
    async fn delete(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        if self.refuse.lock().unwrap().contains(digest) {
            return Err(RuntimeError::Unavailable {
                reason: "refused by test".into(),
            });
        }
        self.inner.delete(repo, digest).await
    }
}

/// Backlog T-311: digests that failed on an earlier sweep are recorded (`image_delete_failed_at`)
/// and tried after never-failed candidates, so a new deletable image is deleted in one run even
/// when many refused digests are present.
#[tokio::test]
async fn refused_digests_do_not_delay_new_deletable_image() {
    let (w, registry) = image_world(roomy()).await;
    let t = w.team.id;
    let app = w.app("Priority").await;

    let mut refused = HashSet::new();
    // Create DELETE_FAILURES_MAX refused previews so one run hits the consecutive-failure cap
    // and marks all of them as `image_delete_failed_at`.
    for i in 0..DELETE_FAILURES_MAX {
        let p = w.server_preview(app, &format!("bad-{i}")).await;
        refused.insert(w.digest(app, p.id).await);
        assert!(
            w.s.apps
                .store()
                .set_deployment_state(t, p.id, DeploymentState::Expired)
                .await
                .unwrap()
        );
    }
    let wrapper = Arc::new(RefuseSet {
        inner: registry.clone(),
        refuse: Mutex::new(refused.clone()),
    });
    w.s.apps.set_image_registry(wrapper, roomy());

    // Sweep twice so all refused previews become ripe, fail, and get `image_delete_failed_at`.
    let r = w.sweep_twice().await;
    assert_eq!(r.deleted, 0, "{r:?}");
    assert_eq!(r.delete_failed, DELETE_FAILURES_MAX as u64, "{r:?}");

    // Now add one new deletable preview and end it.
    let good = w.server_preview(app, "good-new").await;
    let good_digest = w.digest(app, good.id).await;
    assert!(
        w.s.apps
            .store()
            .set_deployment_state(t, good.id, DeploymentState::Expired)
            .await
            .unwrap()
    );
    // Mark `good` unkept, then wait past grace=0 and run a single sweep: `good` must be tried
    // before the previously refused digests and deleted immediately.
    let r = w.sweep_twice().await;
    assert_eq!(
        r.deleted, 1,
        "new deletable image must go in one sweep: {r:?}"
    );
    assert!(!has_image(&registry, t, app, &good_digest).await);
    for d in &refused {
        assert!(has_image(&registry, t, app, d).await);
    }
}

/// backlog I6-3D-3: legacy static site deletion from the blob bucket is off by default
/// (copies and counts `would_delete`), and deletes from the blob bucket once enabled.
#[tokio::test]
async fn legacy_static_deletion_is_off_by_default_and_counts_would_delete() {
    let mut w = world().await;
    let static_store: Arc<dyn object_store::ObjectStore> =
        Arc::new(object_store::memory::InMemory::new());
    let blob_store: Arc<dyn object_store::ObjectStore> =
        Arc::new(object_store::memory::InMemory::new());
    let sites = StaticSites::new(static_store.clone()).with_legacy(blob_store.clone());
    let legacy_writer = StaticSites::new(blob_store.clone());

    let mut parts = AppParts::memory(None);
    parts.sites = sites;
    super::install(&mut w.s, parts).unwrap();

    let t = w.team.id;
    let dep = Uuid::now_v7();
    let files = vec![
        (
            "index.html".to_string(),
            Bytes::from_static(b"<h1>Old</h1>"),
        ),
        ("app.css".to_string(), Bytes::from_static(b"body{}")),
    ];
    legacy_writer
        .write_site(t, dep, &files, None)
        .await
        .unwrap();

    // Default (delete_legacy_static == false): copies to static bucket, deletes nothing from
    // blob bucket, and reports would_delete == 3 (1 index + 2 files).
    assert!(!w.s.apps.delete_legacy_static());
    let dry =
        w.s.apps
            .migrate_legacy_sites(w.s.apps.delete_legacy_static())
            .await
            .unwrap();
    assert_eq!(dry.indexes, 1, "{dry:?}");
    assert_eq!(dry.files_copied, 2, "{dry:?}");
    assert_eq!(dry.deleted, 0, "{dry:?}");
    assert_eq!(dry.would_delete, 3, "{dry:?}");
    assert!(legacy_writer.read_index(t, dep).await.unwrap().is_some());

    // Turn switch on: legacy copies are deleted from the blob bucket while static bucket stays.
    w.s.apps.set_delete_legacy_static(true);
    let gone =
        w.s.apps
            .migrate_legacy_sites(w.s.apps.delete_legacy_static())
            .await
            .unwrap();
    assert_eq!(gone.deleted, 3, "{gone:?}");
    assert_eq!(gone.would_delete, 0, "{gone:?}");
    assert!(legacy_writer.read_index(t, dep).await.unwrap().is_none());
    assert!(w.s.apps.sites().read_index(t, dep).await.unwrap().is_some());
}

/// A sweep that lost its lease deletes nothing more: no image and no static object.
#[tokio::test]
async fn a_sweep_without_its_lease_deletes_nothing() {
    use super::store::SweepKind::{ImageGc, StaticGc};
    let (w, _registry) = image_world(roomy()).await;
    let t = w.team.id;
    let (server, still) = (w.app("Late").await, w.app("Late site").await);
    let p = w.server_preview(server, "gone").await;
    let q = w
        .static_preview(still, &[("index.html", b"<h1>gone</h1>")])
        .await;
    let store = w.s.apps.store();
    for id in [p.id, q.id] {
        let ended = store.set_deployment_state(t, id, DeploymentState::Expired);
        assert!(ended.await.unwrap());
    }
    w.s.apps.sweep_images(t).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let lease = Duration::from_millis(100);
    let apps = &w.s.apps;
    for kind in [ImageGc, StaticGc] {
        let lost = apps.under_sweep_lease(kind, lease, Duration::ZERO, async {
            std::thread::sleep(lease * 2);
            let thief = Uuid::now_v7();
            assert!(store.claim_sweep_lease(kind, thief, lease * 100).await?);
            tokio::time::sleep(lease).await;
            let images = apps.sweep_images(t).await?;
            assert_eq!(images.deleted, 0, "{images:?}");
            let sites = apps
                .collect_static(t, time::Duration::ZERO, Duration::from_secs(5))
                .await?;
            assert_eq!((sites.indexes_deleted, sites.files_deleted), (0, 0));
            Ok(())
        });
        assert_eq!(lost.await.unwrap(), None);
    }
    // The next sweep does it.
    assert_eq!(apps.sweep_images(t).await.unwrap().deleted, 1);
    let sites = apps
        .collect_static(t, time::Duration::ZERO, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!((sites.indexes_deleted, sites.files_deleted), (1, 1));
}

/// Card TRASHSTOP: the hooks are in place. The delivery of a trash stops the live instance and the
/// preview, and a purge deletes the rows of the app only when nothing runs or starts any more.
#[tokio::test]
async fn the_trash_and_a_purge_stop_the_instances_of_an_app() {
    use super::store::{Environment as RecordEnv, SlotClaim};
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    use crate::runtime::{
        Environment, ImageRef, InstanceId, Limits, SecretValue, ServiceSpec, WorkloadKind,
        WorkloadSpec,
    };
    let (w, _registry) = image_world(roomy()).await;
    let (t, store) = (w.team.id, w.s.apps.store().clone());
    let driver = w.s.apps.deps().runtime.clone();
    let app = w.app("Stops").await;
    let preview = w.server_preview(app, "stops").await;
    let image = w.digest(app, preview.id).await;
    let live = w.publish_live(app, preview.id).await;
    let preview = w.server_preview(app, "next").await;
    let identity = |deployment, environment| WorkloadIdentity {
        tenant: t,
        app,
        deployment,
        environment,
    };
    let both = [
        identity(live.id, Environment::Live),
        identity(preview.id, Environment::Preview),
    ];
    let start = async |identity: WorkloadIdentity| {
        let image = match identity.environment {
            Environment::Live => image.clone(),
            Environment::Preview => w.digest(app, preview.id).await,
        };
        let spec = WorkloadSpec {
            identity,
            kind: WorkloadKind::Service(ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: ImageRef::Oci(image),
            command: Vec::new(),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("stops"),
            limits: Limits {
                cpu_millis: 100,
                memory_bytes: 1 << 26,
                disk_bytes: 1 << 26,
            },
            routes: Vec::new(),
            egress_allow: None,
        };
        driver.start(spec).await.unwrap().id
    };
    let running = async || {
        let mut n = 0;
        for i in &both {
            n += driver.instances_of(i).await.unwrap().len();
        }
        n
    };
    // At once: a delivery that failed comes again in the next round.
    let deliver = async || {
        let backoff = Backoff {
            first: Duration::ZERO,
            max: Duration::ZERO,
        };
        DeliveryWorker::new(w.s.typed_nodes.clone(), w.s.providers.clone(), backoff)
            .run_once(100)
            .await
            .unwrap();
    };
    deliver().await;
    for i in both {
        start(i).await;
    }
    assert!(running().await >= 2);
    w.s.nodes.trash(&w.m(), app, None).await.unwrap();
    deliver().await;
    assert_eq!(running().await, 0);

    // The purge: one instance runs, and a start is under way.
    let left = start(both[0]).await;
    let claim = SlotClaim {
        pending: InstanceId::new().0,
        token: Uuid::now_v7(),
        lease: Duration::from_secs(600),
        replaces: None,
        abandoned: None,
    };
    let claimed = store.claim_sandbox_slot(t, preview.id, RecordEnv::Preview, claim);
    assert!(claimed.await.unwrap().is_none());
    w.s.nodes.purge(&ctx(t, w.owner), app).await.unwrap();
    deliver().await;
    assert_eq!(running().await, 0, "{left:?}");
    assert!(store.get_app(t, app).await.unwrap().is_some());
    let ended = store.abandon_sandbox_start(t, preview.id, RecordEnv::Preview, claim.token);
    ended.await.unwrap();
    deliver().await;
    assert!(store.get_app(t, app).await.unwrap().is_none());
}

/// Card PROVSAFE: the state of an app follows its hooks from any stored generation, also one that
/// the clock of another server wrote far ahead, and the late answer of its create changes nothing.
#[tokio::test]
async fn the_state_of_an_app_does_not_depend_on_a_clock() {
    use crate::providers::ProviderState;
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    use crate::providers::store::status;
    let w = world().await;
    let app = w.app("Clocks").await;
    let typed = w.s.typed_nodes.clone();
    let deliver = async || {
        DeliveryWorker::new(typed.clone(), w.s.providers.clone(), Backoff::default())
            .run_once(100)
            .await
            .unwrap()
    };
    let row = async || typed.get(w.team.id, app).await.unwrap().unwrap();
    deliver().await;
    assert_eq!(row().await.state, ProviderState::Ready);
    assert_eq!(row().await.generation, 1, "no clock");
    let ahead = (crate::now().unix_timestamp() + 100_000_000) * 1_000_000;
    let version = row().await.desired_version;
    let other = status(app, ProviderState::Ready, ahead, Some(version));
    typed.report(w.team.id, &other).await.unwrap();
    w.s.nodes.trash(&w.m(), app, None).await.unwrap();
    deliver().await;
    let now = row().await;
    assert_eq!(
        (now.state, now.reason.as_deref(), now.generation),
        (ProviderState::Suspended, Some("trashed"), ahead + 1)
    );
    let late = status(app, ProviderState::Ready, 0, Some(version));
    let provider = &w.s.apps.deps().provider;
    provider.report_created(w.team.id, &late).await.unwrap();
    assert_eq!(row().await.state, ProviderState::Suspended);
    w.s.nodes
        .restore(&w.m(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    deliver().await;
    assert_eq!(row().await.state, ProviderState::Ready);

    // A copy whose row was written and whose report was lost: the next delivery reports it, with
    // what it was made from.
    let request = crate::nodes::CopyRequest {
        parent_id: w.team.root_node_id,
        name: Some("Clocks copy".into()),
        on_conflict: OnConflict::Fail,
    };
    let copy = w.s.nodes.copy(&w.m(), app, request).await.unwrap().value.id;
    let new = super::store::NewApp {
        node_id: copy,
        slug: "clocks-copy".into(),
        settings: Default::default(),
    };
    let store = w.s.apps.store();
    store.insert_app(&w.m(), new).await.unwrap().unwrap();
    deliver().await;
    let copied = typed.get(w.team.id, copy).await.unwrap().unwrap();
    assert_eq!(copied.state, ProviderState::Ready);
    assert_eq!(copied.detail["copy_of"], serde_json::json!(app));
}

/// Card PROVSAFE: the start of a preview and the start before a release ask the whole rule: a cap
/// and the trash refuse them, and nothing starts.
#[tokio::test]
async fn a_start_check_asks_the_run_gate() {
    use super::run_gate::RunGate;
    use super::store::{Environment as RecordEnv, memory::MemoryAppStore};
    let (w, _registry) = image_world(roomy()).await;
    let store = w.s.apps.store().clone();
    let capped = |of: RecordEnv| RunGate::new(store.clone(), Arc::new(move |_, env| env == of));
    let app = w.app("Gate").await;
    let source = w
        .folder(
            "gate-source",
            &[
                ("app.yaml", SERVER_YAML),
                (
                    "server.js",
                    b"require('http').createServer((q, s) => s.end('x')).listen(process.env.PORT)",
                ),
            ],
        )
        .await;
    let preview = async || {
        let req = CreateDeployment {
            source: SourceRequest {
                kind: "folder".into(),
                node_id: source,
                version_id: None,
            },
            label: None,
            draft: None,
        };
        let d = w.s.apps.create_deployment(&w.m(), app, req).await.unwrap();
        loop {
            let wait = Duration::from_secs(5);
            let d = w.s.apps.get_deployment(&w.m(), app, d.id, wait).await;
            let d = d.unwrap();
            if !d.state.is_moving() {
                return d;
            }
        }
    };
    // An app in the trash: a store that says so.
    let trashed = MemoryAppStore::new(None);
    trashed
        .faults
        .trashed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let trashed = RunGate::uncapped(Arc::new(trashed));
    for (gate, why) in [
        (capped(RecordEnv::Preview), "over its usage limit"),
        (trashed.clone(), "in the trash"),
    ] {
        w.s.apps.set_run_gate(gate);
        let d = preview().await;
        assert_eq!(d.state, DeploymentState::Failed);
        let stages = serde_json::to_value(&d.stages).unwrap();
        let start = stages
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "start");
        let start = start.unwrap();
        assert_eq!(start["state"], "failed");
        assert!(start["message"].as_str().unwrap().contains(why), "{start}");
    }
    // The cap of the live environment does not hold up a preview, and refuses its release.
    w.s.apps.set_run_gate(capped(RecordEnv::Live));
    let d = preview().await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    for gate in [capped(RecordEnv::Live), trashed] {
        w.s.apps.set_run_gate(gate);
        assert!(w.publish(&w.m(), app, d.id).await.is_err());
        let row = store.get_app(w.team.id, app).await.unwrap().unwrap();
        assert_eq!(row.live_deployment_id, None);
    }
    w.s.apps.set_run_gate(capped(RecordEnv::Preview));
    let Published::Live(_) = w.publish(&w.m(), app, d.id).await.unwrap() else {
        panic!("expected live release");
    };
}
