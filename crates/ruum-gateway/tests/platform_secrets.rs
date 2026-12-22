//! The log of a refused platform secret (card GW-2): one `ruum::security` event that names the
//! kind and the app, never the value. A test binary of its own: it sets the process's subscriber.

mod support;

use support::*;

use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_platform_secret_is_logged_without_its_value() {
    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .json()
        .init();
    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let d = w
        .seed_deployment(&a, Env::Live, &[("index.html".into(), b"x".to_vec())], None)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let body = "t6secretvalue".repeat(4);
    let req = Req::get(&format!("garden.acme.{APPS_DOMAIN}"), "/")
        .header("Authorization", &format!("Bearer ruum_agent_{body}"));
    let r = gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .unwrap();
    assert_eq!(r.status, 401);
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let events: Vec<serde_json::Value> = text
        .lines()
        .filter(|l| l.contains("gateway.platform_secret_refused"))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["target"], "ruum::security");
    assert_eq!(events[0]["fields"]["kind"], "ruum_agent_");
    assert_eq!(events[0]["fields"]["app"], a.id);
    assert!(!text.contains("t6secretvalue"), "the log holds the secret");
}
