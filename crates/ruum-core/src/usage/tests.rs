//! The event type and the counting sink.

use super::*;
use crate::actor::PrincipalRef;
use crate::ids::{PrincipalId, UserId};

fn event(tenant: TenantId, app: NodeId, charged: Charged, meter: Meter, q: i64) -> UsageEvent {
    UsageEvent {
        tenant,
        app,
        deployment: None,
        charged,
        meter,
        quantity: q,
        at: crate::now(),
    }
}

#[tokio::test]
async fn counts_per_tenant_app_payer_and_meter() {
    let sink = MemoryUsageSink::new();
    let (t, u) = (TenantId::new(), TenantId::new());
    let app = NodeId::new();
    let user = UserId::new();
    let agent = Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: Some(user),
    };
    let by_agent = Charged::deployer(agent).unwrap();
    let by_user = Charged::deployer(Actor::user(user)).unwrap();
    sink.record(event(t, app, Charged::App, Meter::Requests, 3))
        .await
        .unwrap();
    sink.record(event(t, app, Charged::App, Meter::Requests, 4))
        .await
        .unwrap();
    sink.record(event(t, app, by_agent, Meter::BuildSeconds, 60))
        .await
        .unwrap();
    sink.record(event(u, app, Charged::App, Meter::Requests, 1))
        .await
        .unwrap();
    assert_eq!(sink.total(t, app, Charged::App, Meter::Requests), 7);
    assert_eq!(sink.total(u, app, Charged::App, Meter::Requests), 1);
    assert_eq!(sink.total(t, app, by_agent, Meter::BuildSeconds), 60);
    // The agent's build is charged to the agent's pair, not to its user alone.
    assert_eq!(sink.total(t, app, by_user, Meter::BuildSeconds), 0);
    assert_eq!(sink.counters(t).len(), 2);
    assert_eq!(sink.events(), 4);
}

#[tokio::test]
async fn refuses_negative_quantities_and_non_deployers() {
    let sink = MemoryUsageSink::new();
    let e = event(
        TenantId::new(),
        NodeId::new(),
        Charged::App,
        Meter::EgressBytes,
        -1,
    );
    assert!(sink.record(e).await.is_err());
    assert_eq!(sink.events(), 0);
    let link = Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::ShareLink,
            id: PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: None,
    };
    assert!(Charged::deployer(link).is_err());
}

/// The serialized event has no field that could name a visitor.
#[test]
fn an_event_names_no_visitor() {
    let e = event(
        TenantId::new(),
        NodeId::new(),
        Charged::App,
        Meter::Requests,
        1,
    );
    let v = serde_json::to_value(&e).unwrap();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "app",
            "at",
            "charged",
            "deployment",
            "meter",
            "quantity",
            "tenant"
        ]
    );
    assert_eq!(v["charged"], serde_json::json!({ "kind": "app" }));
}
