//! Card DB-RENEW end to end on the data cluster: a node22 app with a database, two server
//! replicas (two sandbox directories over one store and one runtime), passwords that live a few
//! seconds, and real logins with the values that the instance got at its start.

use super::*;
use crate::apps::bindings::database::DatabaseBindings;
use crate::apps::renewal::RenewalAges;
use crate::apps::sandboxes::{Locator, SandboxDirectory, SpecMaker, Upstream};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
use crate::runtime::{EnvValue, InstanceId, InstanceState, InstanceStatus, WorkloadKind};
use sqlx::Connection;
use std::sync::Mutex;
use tokio::sync::Notify;

/// Long enough for a slow machine: a running instance is replaced with 1/24 of it left at least,
/// and the last password outlives a deployment.
const LIFETIME: Duration = Duration::from_secs(20);

/// Whether the connection URL logs in; a refusal is a wrong or ended password, nothing else.
async fn logs_in(url: &str) -> bool {
    match sqlx::PgConnection::connect(url).await {
        Ok(c) => {
            c.close().await.unwrap();
            true
        }
        Err(e) => {
            let code = e.as_database_error().and_then(|d| d.code());
            assert_eq!(code.as_deref(), Some("28P01"), "{e}");
            false
        }
    }
}

/// What the starts of both replicas were given, in order.
struct Starts {
    /// The idle time of the next starts.
    idle: Mutex<Option<Duration>>,
    urls: Mutex<Vec<(Uuid, String)>>,
    /// The next start stands still before its values are made: it notifies the first and waits
    /// for the second.
    stall: Mutex<Option<Arc<(Notify, Notify)>>>,
}

impl Starts {
    fn last(&self, deployment: Uuid) -> String {
        let urls = self.urls.lock().unwrap();
        let (_, url) = urls.iter().rfind(|(d, _)| *d == deployment).unwrap();
        url.clone()
    }

    fn count(&self) -> usize {
        self.urls.lock().unwrap().len()
    }
}

fn replica(w: &World, starts: &Arc<Starts>) -> SandboxDirectory {
    let locator: Locator = Arc::new(|st: &InstanceStatus| {
        Some(Upstream {
            host: format!("{}.internal", st.id.0.simple()),
            port: 3000,
        })
    });
    let (make, starts) = (w.s.apps.spec_maker(), starts.clone());
    let spec: SpecMaker = Arc::new(move |row| {
        let (made, starts) = (make(row), starts.clone());
        Box::pin(async move {
            let stall = starts.stall.lock().unwrap().take();
            if let Some(stall) = stall {
                stall.0.notify_one();
                stall.1.notified().await;
            }
            let mut spec = made.await?;
            let url = spec.env.iter().find_map(|e| match &e.value {
                EnvValue::Secret(s) if e.name.ends_with("_BINDING_DB") => {
                    Some(s.expose().to_string())
                }
                _ => None,
            });
            let made = (spec.identity.deployment, url.expect("the database URL"));
            starts.urls.lock().unwrap().push(made);
            if let WorkloadKind::Service(s) = &mut spec.kind {
                s.idle_timeout = *starts.idle.lock().unwrap();
            }
            Some(spec)
        })
    });
    SandboxDirectory::new(
        w.s.apps.store().clone(),
        w.s.apps.deps().runtime.clone(),
        locator,
    )
    .with_wait(Duration::from_secs(20))
    .with_spec_maker(spec)
    .with_renewal(
        RenewalAges::for_lifetime(LIFETIME),
        w.s.apps.holds_database_password(),
    )
}

fn url_of(id: InstanceId) -> UpstreamAnswer {
    UpstreamAnswer::Ready {
        url: format!("http://{}.internal:3000", id.0.simple()),
    }
}

/// Deploys the app with its database and publishes it: the query of the new live version.
async fn release(w: &World, app: NodeId, live: NodeId) -> UpstreamQuery {
    let yaml = format!(
        "runtime: node22\nstart: node server.js\nbindings:\n  db:\n    \
             node: \"node:{live}\"\n    role: edit\n"
    );
    let files: Vec<(&str, &[u8])> = vec![
        ("app.yaml", yaml.as_bytes()),
        ("server.js", b"require('http')\n"),
    ];
    let d = w.deploy_files(&w.a(), app, &files, Some("next")).await;
    let d = w.settled(&w.a(), app, d.unwrap().id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let published =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap();
    let Published::Live(live) = published else {
        panic!("an approval");
    };
    UpstreamQuery {
        tenant_id: w.team.id,
        app_id: app,
        deployment_id: live.id,
        environment: AppEnv::Live,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_keeps_its_database_over_sleep_a_long_run_and_a_release() {
    let Some(engine) = pg_engine().await else {
        return;
    };
    let w = world_on(pg_services(engine), true).await;
    let roles = w.s.apps.database_bindings().unwrap().roles().clone();
    w.s.apps.set_database_bindings(Arc::new(
        DatabaseBindings::new(roles, w.s.databases.clone())
            .with_branch_wait(Duration::from_secs(60))
            .with_credential_lifetime(LIFETIME),
    ));
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let release = async || release(&w, app, live).await;
    let starts = Arc::new(Starts {
        idle: Mutex::new(Some(Duration::from_millis(300))),
        urls: Mutex::new(Vec::new()),
        stall: Mutex::new(None),
    });
    let (d1, d2) = (replica(&w, &starts), replica(&w, &starts));
    let runtime = w.s.apps.deps().runtime.clone();

    // Asleep past the end of the password.
    let v1 = release().await;
    d1.upstream(&v1).await.unwrap();
    let id = d1.instance_of(&v1).unwrap();
    let first = starts.last(v1.deployment_id);
    assert!(logs_in(&first).await);
    tokio::time::sleep(LIFETIME + Duration::from_millis(500)).await;
    assert!(!logs_in(&first).await, "the password has ended");
    let asleep = runtime.status(w.team.id, id).await.unwrap().state;
    assert_eq!(asleep, InstanceState::ScaledToZero);
    // Both replicas get a request; the new instance runs on.
    *starts.idle.lock().unwrap() = None;
    let (a, b) = tokio::join!(d1.upstream(&v1), d2.upstream(&v1));
    let id = d1.instance_of(&v1).unwrap();
    assert_eq!((a.unwrap(), b.unwrap()), (url_of(id), url_of(id)));
    assert_eq!(starts.count(), 2, "one new instance");
    let second = starts.last(v1.deployment_id);
    let mut held = sqlx::PgConnection::connect(&second)
        .await
        .expect("a login after the sleep");

    // A long run: replaced while its password still works, and an open session stays.
    let begun = std::time::Instant::now();
    let runs =
        async || runtime.status(w.team.id, id).await.unwrap().state == InstanceState::Running;
    while runs().await {
        // The replacement goes on in the background: it stops the instance first.
        assert!(
            logs_in(&second).await || !runs().await,
            "the running app lost its database"
        );
        assert!(begun.elapsed() < LIFETIME, "never replaced");
        tokio::time::sleep(Duration::from_millis(100)).await;
        tokio::join!(d1.sweep(), d2.sweep());
    }
    // It starts again without a request.
    while starts.count() == 2 {
        assert!(begun.elapsed() < LIFETIME * 2, "never started again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(d2.upstream(&v1).await.unwrap(), {
        let new = d2.instance_of(&v1).unwrap();
        assert_ne!(new, id);
        url_of(new)
    });
    let third = starts.last(v1.deployment_id);
    assert!(logs_in(&third).await);
    sqlx::query("select 1").execute(&mut held).await.unwrap();

    // A release: the new version starts, and the old one still opens connections.
    let v2 = release().await;
    d2.upstream(&v2).await.unwrap();
    let new = starts.last(v2.deployment_id);
    assert!(logs_in(&new).await);
    assert!(logs_in(&third).await, "the release cut the old version off");
    // The old instance stops, the new one stays.
    d1.sweep().await;
    d2.sweep().await;
    assert_eq!(d2.instance_of(&v1), None);
    assert!(d2.instance_of(&v2).is_some());
    assert!(logs_in(&new).await);
    assert_eq!(starts.count(), 4);
}

/// Kimi review 2, finding 3: a start stands still until another server took it over and started
/// the app, then it goes on. It gets no password, and the running instance keeps its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_was_taken_over_takes_no_password() {
    let Some(engine) = pg_engine().await else {
        return;
    };
    let w = world_on(pg_services(engine), true).await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let v1 = release(&w, app, live).await;
    let stall = Arc::new((Notify::new(), Notify::new()));
    let starts = Arc::new(Starts {
        idle: Mutex::new(None),
        urls: Mutex::new(Vec::new()),
        stall: Mutex::new(Some(stall.clone())),
    });
    let slow = replica(&w, &starts).with_lease(Duration::from_millis(500));
    let other = replica(&w, &starts);
    let (late, id) = tokio::join!(slow.upstream(&v1), async {
        stall.0.notified().await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let answer = other.upstream(&v1).await.unwrap();
        let id = other.instance_of(&v1).unwrap();
        assert_eq!(answer, url_of(id));
        stall.1.notify_one();
        id
    });
    assert_ne!(late.unwrap(), url_of(id), "the late start made nothing");
    assert_eq!(starts.count(), 1, "the late start got a password");
    assert!(
        logs_in(&starts.last(v1.deployment_id)).await,
        "the running instance lost its password"
    );
    assert_eq!(slow.upstream(&v1).await.unwrap(), url_of(id));
}
