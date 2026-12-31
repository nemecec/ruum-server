//! A fresh preview through the whole pipeline with the run tokens on (card PREV-START): create,
//! build, image, start, check, ready, on the in-memory services with the server's run token
//! source ([`ServingRunTokens`]) behind the driver.
//!
//! Card RT-TOKEN let every run start ask that source, and the source answered only for a
//! deployment that serves. A new preview serves only once it is ready, so its own start in the
//! stage `start` got no token and no new app or new version could start (staging, 2026-12-18).
//! No test ran a fresh preview through `start` with the source on: this one does.

use super::*;
use crate::apps::deployments::node22::{Node22, Node22Settings};
use crate::apps::sandboxes::ServingRunTokens;
use crate::apps::workload_tokens::WorkloadTokenIssuer;
use crate::runtime::{
    InstanceId, InstanceStatus, LogLine, MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage,
    RunTokens, RuntimeDriver, RuntimeError, SecretValue, WorkloadIdentity, WorkloadSpec,
};

const SERVER: &[u8] = b"runtime: node22\nstart: node server.js\n";

/// One ask of the run token source: for whom, the deployment's state and the state of its
/// stage `start` when the source was asked, and whether a token came back.
#[derive(Clone, Debug)]
struct Ask {
    identity: WorkloadIdentity,
    state: Option<DeploymentState>,
    start_stage: Option<String>,
    token: bool,
}

/// The memory driver behind the server's run token source, as the Docker and Kubernetes
/// drivers use it (`ruum_runtime` `run_token` and `supervisor_launch`): every run start (a start
/// or a wake) asks the source first, and a run without a token does not start. While the start
/// runs, the driver asks once more, as the renewal of a run's token does.
struct TokenGated {
    inner: MemoryDriver,
    source: std::sync::OnceLock<Arc<ServingRunTokens>>,
    store: std::sync::OnceLock<Arc<dyn crate::apps::store::AppStore>>,
    asks: Mutex<Vec<Ask>>,
}

impl TokenGated {
    async fn ask(
        &self,
        identity: &WorkloadIdentity,
    ) -> std::result::Result<Option<SecretValue>, RuntimeError> {
        let source = self.source.get().expect("the source is set");
        let token = source.mint(identity).await?;
        let row = self
            .store
            .get()
            .expect("the store is set")
            .get_deployment(identity.tenant, identity.app, identity.deployment)
            .await
            .unwrap();
        let start_stage = row.as_ref().and_then(|r| {
            r.stages.as_array().and_then(|s| {
                s.iter()
                    .find(|s| s["name"] == "start")
                    .and_then(|s| s["state"].as_str())
                    .map(str::to_owned)
            })
        });
        self.asks.lock().unwrap().push(Ask {
            identity: *identity,
            state: row.map(|r| r.state),
            start_stage,
            token: token.is_some(),
        });
        Ok(token)
    }

    /// A run of `identity` starts: a token, or the drivers' refusal.
    async fn run_token(
        &self,
        identity: &WorkloadIdentity,
    ) -> std::result::Result<(), RuntimeError> {
        match self.ask(identity).await? {
            Some(_) => Ok(()),
            None => Err(RuntimeError::InvalidState {
                operation: "start a run of".to_owned(),
                state: "a deployment that no longer serves".to_owned(),
            }),
        }
    }

    fn asks(&self) -> Vec<Ask> {
        self.asks.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl RuntimeDriver for TokenGated {
    fn name(&self) -> &str {
        "token-gated"
    }
    async fn start(&self, spec: WorkloadSpec) -> std::result::Result<InstanceStatus, RuntimeError> {
        let identity = spec.identity;
        self.run_token(&identity).await?;
        let st = self.inner.start(spec).await?;
        // The renewal of the run's token while it runs (the start check waits for it).
        if self.ask(&identity).await?.is_none() {
            return Err(RuntimeError::InvalidState {
                operation: "renew the token of".to_owned(),
                state: "a deployment that no longer serves".to_owned(),
            });
        }
        Ok(st)
    }
    async fn status(
        &self,
        t: TenantId,
        i: InstanceId,
    ) -> std::result::Result<InstanceStatus, RuntimeError> {
        self.inner.status(t, i).await
    }
    async fn instances_of(
        &self,
        identity: &WorkloadIdentity,
    ) -> std::result::Result<Vec<InstanceId>, RuntimeError> {
        self.inner.instances_of(identity).await
    }
    async fn stop(&self, t: TenantId, i: InstanceId) -> std::result::Result<(), RuntimeError> {
        self.inner.stop(t, i).await
    }
    async fn touch(&self, t: TenantId, i: InstanceId) -> std::result::Result<(), RuntimeError> {
        self.inner.touch(t, i).await
    }
    async fn wake(
        &self,
        t: TenantId,
        i: InstanceId,
    ) -> std::result::Result<InstanceStatus, RuntimeError> {
        let identity = self.inner.status(t, i).await?.identity;
        self.run_token(&identity).await?;
        self.inner.wake(t, i).await
    }
    async fn logs(
        &self,
        t: TenantId,
        i: InstanceId,
        after: Option<u64>,
        limit: usize,
    ) -> std::result::Result<Vec<LogLine>, RuntimeError> {
        self.inner.logs(t, i, after, limit).await
    }
    async fn rotate_token(
        &self,
        t: TenantId,
        i: InstanceId,
        token: SecretValue,
    ) -> std::result::Result<(), RuntimeError> {
        self.inner.rotate_token(t, i, token).await
    }
}

/// A world whose node22 runs start through [`TokenGated`] with the server's source.
async fn token_world() -> (World, Arc<TokenGated>) {
    let mut w = world().await;
    let registry = MemoryRegistry::new();
    let usage = Arc::new(MemoryUsage::new());
    let driver = Arc::new(TokenGated {
        inner: MemoryDriver::new(registry.clone(), usage.clone()),
        source: std::sync::OnceLock::new(),
        store: std::sync::OnceLock::new(),
        asks: Mutex::default(),
    });
    let mut parts = crate::apps::AppParts::memory(None);
    parts.runtime = driver.clone();
    crate::apps::install(&mut w.s, parts).unwrap();
    let issuer = Arc::new(WorkloadTokenIssuer::generate("https://ruum.test"));
    let store = w.s.apps.store().clone();
    assert!(
        driver
            .source
            .set(Arc::new(ServingRunTokens::new(
                w.s.run_gate(),
                issuer.clone()
            )))
            .is_ok()
    );
    assert!(driver.store.set(store).is_ok());
    w.s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(registry, usage)),
        settings: Node22Settings {
            start_wait: Duration::from_secs(5),
            ..Node22Settings::default()
        },
        tokens: Some(issuer),
    });
    (w, driver)
}

impl World {
    /// A node22 app's source whose server answers `text`.
    async fn server_src(&self, text: &str) -> NodeId {
        let js = format!(
            "require('http').createServer((q, s) => s.end('{text}')).listen(process.env.PORT)\n"
        );
        self.folder(
            &format!("src {text}"),
            &[("app.yaml", SERVER), ("server.js", js.as_bytes())],
        )
        .await
    }
}

fn preview_identity(w: &World, app: NodeId, id: Uuid) -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: w.team.id,
        app,
        deployment: id,
        environment: crate::runtime::Environment::Preview,
    }
}

/// Create, build, image, start, check, ready with the run tokens on: the new preview's own start
/// gets a token while its stages run (and a renewal of it), for the first version of a new app
/// and for a new version of it. Once ready, a run of the preview still gets one.
#[tokio::test]
async fn a_new_preview_runs_its_pipeline_with_run_tokens() {
    let (w, driver) = token_world().await;
    let app = w.app("Greeter").await;
    for (n, text) in ["v1", "v2"].into_iter().enumerate() {
        let src = w.server_src(text).await;
        let created = w.deploy(&w.m(), app, src, None).await.unwrap();
        let d = w.settled(app, created.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{text}: {:?}", d.stages);
        for s in ["build", "image", "start", "check"] {
            assert_eq!(stage(&d, s)["state"], "done", "{text}: stage {s}");
        }
        let id = preview_identity(&w, app, d.id);
        let asks: Vec<Ask> = driver
            .asks()
            .into_iter()
            .filter(|a| a.identity == id)
            .collect();
        // The start's launch and its renewal, both while the stages ran (`start` running).
        assert_eq!(asks.len(), 2, "{text}: {asks:?}");
        for a in &asks {
            assert!(a.token, "{text}: the start got a token: {a:?}");
            assert_eq!(a.state, Some(DeploymentState::Running), "{text}: {a:?}");
            assert_eq!(a.start_stage.as_deref(), Some("running"), "{text}: {a:?}");
        }
        assert_eq!(
            driver.asks().len(),
            4 * n + 2,
            "only this app's previews asked"
        );
        // Ready: a later run of the preview (a start by the sandbox directory) gets one too.
        let row =
            w.s.apps
                .store()
                .get_deployment(w.team.id, app, d.id)
                .await
                .unwrap()
                .unwrap();
        let spec = w.s.apps.server_spec(&row).await.unwrap().expect("a spec");
        let st = driver.start(spec).await.expect("a ready preview starts");
        driver.stop(w.team.id, st.id).await.unwrap();
        assert!(
            driver
                .asks()
                .iter()
                .filter(|a| a.identity == id)
                .skip(2)
                .all(|a| a.token && a.state == Some(DeploymentState::Ready))
        );
    }
}

/// A preview whose stages ended without a ready state (it failed, a newer draft superseded it,
/// it expired) starts no run: the source gives its runs no token. The ready preview of the same
/// app still starts.
#[tokio::test]
async fn an_ended_preview_starts_no_run() {
    let (w, driver) = token_world().await;
    let app = w.app("Greeter").await;
    let store = w.s.apps.store().clone();
    let ready = w.preview(app, w.server_src("ready").await, None).await;
    // The spec is made while the preview is ready (`server_spec` itself refuses a deployment
    // that does not run); the start comes after the preview ended.
    for (text, state) in [
        ("failed", DeploymentState::Failed),
        ("superseded", DeploymentState::Superseded),
        ("expired", DeploymentState::Expired),
    ] {
        let d = w.preview(app, w.server_src(text).await, None).await;
        let row = store
            .get_deployment(w.team.id, app, d.id)
            .await
            .unwrap()
            .unwrap();
        let spec = w.s.apps.server_spec(&row).await.unwrap().expect("a spec");
        assert!(
            store
                .set_deployment_state(w.team.id, d.id, state)
                .await
                .unwrap()
        );
        let e = driver.start(spec).await.unwrap_err();
        assert!(
            matches!(e, RuntimeError::InvalidState { .. }),
            "{text}: {e:?}"
        );
        let last = driver.asks().pop().unwrap();
        assert_eq!(last.identity, preview_identity(&w, app, d.id));
        assert!(!last.token, "{text}: no token");
    }
    let row = store
        .get_deployment(w.team.id, app, ready.id)
        .await
        .unwrap()
        .unwrap();
    let spec = w.s.apps.server_spec(&row).await.unwrap().expect("a spec");
    let st = driver.start(spec).await.expect("the ready preview starts");
    driver.stop(w.team.id, st.id).await.unwrap();
}

/// The publish of a node22 app without bindings starts its image once as the live environment
/// before the switch (`go_live_as`), as the new live deployment whose row only the release
/// writes: that start gets a token too, while the release's record of the start is open (card
/// RT-SEC, backlog T-307; `AppStore::open_release_start`), and the published version then runs
/// as the app's live deployment. The record ends with the start.
#[tokio::test]
async fn a_publish_without_bindings_starts_with_run_tokens() {
    let (w, driver) = token_world().await;
    let app = w.app("Greeter").await;
    let mut lives = Vec::new();
    for text in ["v1", "v2"] {
        let d = w.preview(app, w.server_src(text).await, None).await;
        let before = driver.asks().len();
        let published = w.publish(&w.m(), app, d.id).await;
        let asks = driver.asks().split_off(before);
        let p = published.unwrap_or_else(|e| panic!("{text}: {e:?} {asks:?}"));
        let Published::Live(p) = p else {
            panic!("{text}: an approval was asked for");
        };
        let live = p.id;
        lives.push(live);
        // Card RT-SEC (backlog T-307): the release ended the record of its start.
        assert!(
            !w.s.apps
                .store()
                .release_start_open(w.team.id, app, live, crate::now())
                .await
                .unwrap(),
            "{text}: the record of the start ended"
        );
        // The start before the switch: as the live environment of the new ID, with no row yet.
        assert_eq!(asks.len(), 2, "{text}: {asks:?}");
        for a in &asks {
            assert_eq!(
                a.identity.environment,
                crate::runtime::Environment::Live,
                "{a:?}"
            );
            assert_eq!(a.identity.deployment, live, "{a:?}");
            assert_eq!(a.state, None, "no row before the release: {a:?}");
            assert!(a.token, "{a:?}");
        }
        // Now live: a run of it gets a token as the live deployment.
        let row =
            w.s.apps
                .store()
                .get_deployment(w.team.id, app, live)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(row.state, DeploymentState::Live);
        let spec = w.s.apps.server_spec(&row).await.unwrap().expect("a spec");
        let st = driver
            .start(spec)
            .await
            .expect("the live deployment starts");
        driver.stop(w.team.id, st.id).await.unwrap();
        assert!(driver.asks().last().unwrap().token);
    }
    // The first live version no longer serves: its runs get no token.
    let first =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, lives[0])
            .await
            .unwrap()
            .unwrap();
    assert_ne!(first.state, DeploymentState::Live);
    let id = WorkloadIdentity {
        tenant: w.team.id,
        app,
        deployment: lives[0],
        environment: crate::runtime::Environment::Live,
    };
    assert!(
        driver
            .source
            .get()
            .unwrap()
            .mint(&id)
            .await
            .unwrap()
            .is_none()
    );
    // Card RT-SEC (backlog T-307): a live identity of a new UUIDv7 without a row and without a
    // release in progress gets none, however recent the ID is.
    let fresh = WorkloadIdentity {
        deployment: uuid::Uuid::now_v7(),
        ..id
    };
    assert!(
        driver
            .source
            .get()
            .unwrap()
            .mint(&fresh)
            .await
            .unwrap()
            .is_none()
    );
}
