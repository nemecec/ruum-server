//! Card R-6c: the core's side of the delivery of events ([`crate::apps::events::delivery`]) with real
//! releases and bindings, and a clock that the tests move. The request to the app is in the tests of
//! `ruum-runtime-api` (`t6/deliveries.rs`).

use super::subscriptions::{Events, events_world, receiver, to_shop};
use super::*;
use crate::apps::events::delivery::EventDelivery;
use crate::apps::events::delivery::wire::{
    AddressAnswer, AddressQuery, ClaimQuery, DeliveryDone, DeliveryEnd, DeliveryRef, DoneAnswer,
    EventRequest, NotCalled, StartAnswer,
};
use crate::apps::events::{
    AppEvents, EventLimits, EventSource, EventStore, LONGEST_LOOK, PlainEvent,
    Published as Accepted, WantedSubscription,
};
use crate::apps::runtime_tokens::KeySet;
use crate::apps::store::AppStore;
use crate::apps::workload_tokens::{Ed25519Key, WorkloadTokenIssuer};
use crate::privacy::keys::{
    LocalKekWrapper, MemoryTenantKeyStore, PURPOSE_APP_EVENTS, PURPOSE_PSEUDONYM, StoredKey,
    TenantKeyStore, TenantKeys, WrappedKey,
};
use crate::telemetry::query::LogQuery;
use crate::telemetry::{
    ATTR_ATTEMPT, ATTR_EVENT, ATTR_OUTCOME, ATTR_REASON, ATTR_STATUS, ATTR_SUBSCRIBERS, ATTR_TOPIC,
    Severity, StoredValue,
};

const ISSUER: &str = "https://ruum.example";
const TRACE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
pub(super) const OK: DeliveryEnd = DeliveryEnd::Answered {
    status: 204,
    retry_after: None,
};
pub(super) const BAD: DeliveryEnd = DeliveryEnd::Answered {
    status: 500,
    retry_after: None,
};
pub(super) const HOLD: Duration = Duration::from_secs(30);
pub(super) const HALF_DAY: Duration = Duration::from_secs(15 * 3600);

pub(super) struct Deliveries {
    pub(super) e: Events,
    pub(super) svc: EventDelivery,
    user_keys: KeySet,
}

pub(super) async fn deliveries() -> Deliveries {
    let mut e = events_world().await;
    let key = Ed25519Key::from_seed([7; 32]).unwrap();
    let user_keys = KeySet::from_jwks(&json!({ "keys": [key.jwks()["keys"][0]] })).unwrap();
    e.w.s.app_user_tokens = Some(Arc::new(key));
    e.w.s.workload_tokens = Some(Arc::new(WorkloadTokenIssuer::generate(ISSUER)));
    Deliveries {
        svc: EventDelivery::new(&e.w.s),
        user_keys,
        e,
    }
}

pub(super) fn no(reason: NotCalled) -> StartAnswer {
    StartAnswer::No { reason }
}

pub(super) fn not(reason: NotCalled) -> DeliveryEnd {
    DeliveryEnd::NotCalled { reason }
}

impl Deliveries {
    pub(super) async fn publish(&self, topic: &str, content: &str, person: Option<UserId>) -> Uuid {
        let e = &self.e;
        let limits = EventLimits::of(crate::tenants::Plan::Team);
        let event = PlainEvent {
            tenant: e.w.team.id,
            app: e.shop,
            topic,
            scope: "orders.read",
            content: content.as_bytes(),
            idempotency_key: None,
            on_behalf_of: person,
            trace: Some(TRACE),
        };
        let events = AppEvents::new(e.events.clone(), e.w.s.tenant_keys.clone());
        match events.publish(event, &limits).await.unwrap() {
            Accepted::Accepted { event, .. } => event,
            other => panic!("{other:?}"),
        }
    }

    pub(super) async fn order(&self) -> Uuid {
        self.publish("orders.created", "{}", None).await
    }

    pub(super) async fn claim(&self) -> Option<DeliveryRef> {
        let mut all = self.svc.claim(&ClaimQuery::any(32)).await.unwrap();
        assert!(all.len() <= 1, "one of a subscription");
        all.pop()
    }

    pub(super) async fn due(&self) -> DeliveryRef {
        self.claim().await.expect("a due event")
    }

    pub(super) async fn ready(&self, r: &DeliveryRef) -> EventRequest {
        match self.svc.start(r).await.unwrap() {
            StartAnswer::Ready(request) => request,
            other => panic!("{other:?}"),
        }
    }

    pub(super) async fn end(&self, r: &DeliveryRef, end: DeliveryEnd) -> DoneAnswer {
        let done = DeliveryDone {
            delivery: *r,
            deployment_id: None,
            end,
            duration_ms: 12,
        };
        self.svc.done(&done).await.unwrap()
    }

    /// One try of the next due event. Which event it was.
    pub(super) async fn once(&self, end: DeliveryEnd) -> Uuid {
        let r = self.due().await;
        let request = self.ready(&r).await;
        assert!(self.end(&r, end).await.recorded);
        body(&request)["id"].as_str().unwrap().parse().unwrap()
    }

    pub(super) async fn address(&self, r: &DeliveryRef, deployment_id: Uuid) -> AddressAnswer {
        let q = AddressQuery {
            delivery: *r,
            deployment_id,
        };
        self.svc.address(&q).await.unwrap()
    }

    /// Time goes by, for the events and for the bindings.
    pub(super) fn pass(&self, by: Duration) {
        self.e.events.age(by);
        self.e.store.age_bindings(by);
    }

    /// The records of events in the logs of `app`: severity, outcome, reason or status, attempt.
    pub(super) async fn records(&self, app: NodeId) -> Vec<(Severity, String)> {
        // They are written on the side.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let s = &self.e.w.s;
        let query = LogQuery::default();
        let logs = s.telemetry.search_logs(s, &self.e.w.m(), app, query).await;
        let text = |v: &StoredValue| match v {
            StoredValue::Text(s) => s.clone(),
            StoredValue::Int(n) => n.to_string(),
            other => panic!("{other:?}"),
        };
        let mut all: Vec<(Severity, String)> = logs
            .unwrap()
            .items
            .iter()
            .filter(|l| l.fields.contains_key(ATTR_EVENT))
            .map(|l| {
                let keys = [
                    ATTR_TOPIC,
                    ATTR_ATTEMPT,
                    ATTR_OUTCOME,
                    ATTR_REASON,
                    ATTR_STATUS,
                    ATTR_SUBSCRIBERS,
                ];
                let found = keys.iter().filter_map(|k| l.fields.get(*k).map(text));
                (l.level, found.collect::<Vec<_>>().join(" "))
            })
            .collect();
        all.sort_by(|a, b| a.1.cmp(&b.1));
        all
    }

    /// Ends the active bindings of the app and leaves the subscriptions, as a sync does that was late.
    pub(super) async fn end_bindings(&self) {
        let e = &self.e;
        let ids: Vec<Uuid> = e.binding_rows().await.iter().map(|b| b.id).collect();
        let ctx = app_ctx(e.w.team.id, e.app);
        let gone = RevokeReason::TargetGone;
        let ended = e
            .store
            .revoke_bindings(&ctx, &*e.w.s.authz, &ids, gone)
            .await;
        assert_eq!(ended.unwrap().len(), ids.len());
    }

    /// Writes the subscription as it was with both scopes: a sync that read the old binding.
    pub(super) async fn late_sync(&self) {
        let e = &self.e;
        let wanted = WantedSubscription {
            binding: "shop".into(),
            topic: "orders.*".into(),
            source: EventSource::App {
                app: e.shop,
                api: "orders".into(),
                scopes: vec!["orders.finance".into(), "orders.read".into()],
            },
        };
        let n = e
            .events
            .set_subscriptions(e.w.team.id, e.app, &[wanted])
            .await;
        assert_eq!(n.unwrap(), 1);
    }

    pub(super) async fn listens_with(&self, scopes: &str) -> Uuid {
        let e = &self.e;
        let yaml = receiver(&to_shop(e.shop, scopes), &[("shop", "orders.*", "/hook")]);
        e.live(e.app, &yaml).await
    }
}

pub(super) fn body(r: &EventRequest) -> Value {
    serde_json::from_str(&r.body.0).unwrap()
}

pub(super) fn valid(schema: &str, v: &Value) {
    let file = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/apps")
        .join(schema);
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let checked = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    let problems: Vec<String> = checked.iter_errors(v).map(|p| p.to_string()).collect();
    assert!(problems.is_empty(), "{problems:?}\n{v}");
}

#[tokio::test]
async fn an_event_comes_with_its_body_and_a_token_that_gives_no_right() {
    let d = deliveries().await;
    let e = &d.e;
    let live = e.listens("orders.created").await;
    // As the publisher wrote it: the order of the fields, the spaces and a long number stay.
    let data = "{ \"z\": 12345678901234567890.5, \"a\": \"hook-marker\" }";
    let id = d.publish("orders.created", data, Some(e.w.member)).await;
    let r = d.due().await;
    assert_eq!((r.tenant_id, r.app_id), (e.w.team.id, e.app));
    let got = d.ready(&r).await;
    assert_eq!((got.deployment_id, got.path.as_str()), (live, "/hook"));
    assert_eq!(got.trace.as_deref(), Some(TRACE));
    assert!(got.body.0.ends_with(&format!(",\"data\":{data}}}")));
    let shown = format!("{got:?}");
    assert!(!shown.contains("hook-marker") && !shown.contains(got.user_token.expose()));

    let b = body(&got);
    valid("event.schema.json", &b);
    let person = b["on_behalf_of"].as_str().unwrap().to_owned();
    let key = e.w.s.tenant_keys.tenant_key(e.w.team.id).await.unwrap();
    let as_known = |app| crate::identity::app_sign_in::pairwise(key.as_bytes(), app, e.w.member.0);
    assert_eq!(person, as_known(e.app));
    assert_ne!(
        person,
        as_known(e.shop),
        "another app cannot join the lists"
    );
    let shop = format!("app:{}", e.shop);
    for (field, want) in [
        ("id", json!(id)),
        ("topic", json!("orders.created")),
        ("binding", json!("shop")),
        ("source", json!(shop)),
        ("actor", json!(shop)),
        ("attempt", json!(1)),
        ("replay", json!(false)),
    ] {
        assert_eq!(b[field], want, "{field}");
    }

    let c = d.user_keys.verify(got.user_token.expose()).unwrap();
    valid("user-token.schema.json", &c);
    let times = c["exp"].as_i64().unwrap() - c["iat"].as_i64().unwrap();
    assert_eq!(times, 60);
    let mut names: Vec<&str> = c.as_object().unwrap().keys().map(String::as_str).collect();
    names.sort_unstable();
    // No `api`, no `scopes`, no `chain`, no name.
    assert_eq!(
        names,
        [
            "actor",
            "aud",
            "env",
            "event",
            "exp",
            "iat",
            "iss",
            "jti",
            "node_roles",
            "on_behalf_of",
            "roles",
            "sub",
            "tenant",
            "typ"
        ]
    );
    let event = json!({ "id": id, "topic": "orders.created", "binding": "shop" });
    for (claim, want) in [
        ("actor", json!("event")),
        ("aud", json!(format!("app:{}", e.app))),
        ("sub", json!(shop)),
        ("roles", json!([])),
        ("node_roles", json!({})),
        ("event", event),
        ("on_behalf_of", json!(person)),
    ] {
        assert_eq!(c[claim], want, "{claim}");
    }

    // Once for each claim, and the address only for the deployment that it is for.
    assert_eq!(d.svc.start(&r).await.unwrap(), no(NotCalled::NotClaimed));
    let there = AddressAnswer::Ready { upstream_url: None };
    assert!(d.address(&r, live).await == there);
    let gone = AddressAnswer::No {
        reason: NotCalled::Stopped,
    };
    assert!(d.address(&r, Uuid::now_v7()).await == gone);
    let ended = d.end(&r, OK).await;
    let want = DoneAnswer {
        recorded: true,
        more: false,
    };
    assert_eq!(ended, want);
    assert!(d.address(&r, live).await != there, "it is over");
    let log = d.records(e.app).await;
    assert_eq!(
        log,
        [(Severity::Info, "orders.created 1 delivered 204".into())]
    );
}

/// The subscription says yes each time (a sync was late), and the binding says no: no request, neither
/// before the start nor between the start and the connection.
#[tokio::test]
async fn a_binding_that_ended_or_was_narrowed_gives_no_request() {
    for started in [false, true] {
        for how in ["ended", "narrowed", "no relationship"] {
            let d = deliveries().await;
            let e = &d.e;
            let live = d.listens_with("orders.read, orders.finance").await;
            d.order().await;
            let r = d.due().await;
            if started {
                d.ready(&r).await;
            }
            match how {
                "ended" => d.end_bindings().await,
                "narrowed" => {
                    // The row itself loses the scope: no release, so only the binding can say no.
                    e.store.narrow_bindings("orders.read");
                }
                _ => {
                    let row = e.binding_rows().await.remove(0);
                    let gone = crate::apps::bindings::binding_tuples(&row);
                    let gone = gone.into_iter().map(RelationshipUpdate::Delete).collect();
                    e.w.s.authz.write(gone).await.unwrap();
                }
            }
            d.late_sync().await;
            let reason = match how {
                "no relationship" => NotCalled::NotAllowed,
                _ => NotCalled::SubscriptionEnded,
            };
            if started {
                let want = AddressAnswer::No { reason };
                assert!(d.address(&r, live).await == want, "{how}");
            } else {
                assert_eq!(d.svc.start(&r).await.unwrap(), no(reason), "{how}");
            }
            d.end(&r, not(reason)).await;
            assert_eq!(d.claim().await, None, "{how}: nothing at once");
            d.pass(HOLD);
            // The relationship can only be late; a binding that is gone ends the delivery.
            let again = d.claim().await.is_some();
            assert_eq!(again, how == "no relationship", "{how}");
        }
    }
}

/// The app gets the same binding again: what was published before it, also while there was none, is not
/// delivered.
#[tokio::test]
async fn an_event_from_before_the_present_binding_is_dropped() {
    let d = deliveries().await;
    let e = &d.e;
    let live = e.listens("orders.created").await;
    d.order().await;
    d.end_bindings().await;
    // The subscription was not ended, so this one waits too.
    d.order().await;
    let w = &e.w;
    w.publish(&w.m(), e.app, live).await;
    assert_eq!(e.binding_rows().await.len(), 1, "a new row");
    let new = d.order().await;
    for _ in 0..2 {
        let r = d.due().await;
        let old = NotCalled::BeforeBinding;
        assert_eq!(d.svc.start(&r).await.unwrap(), no(old));
        assert!(d.end(&r, not(old)).await.more);
    }
    assert_eq!(d.once(OK).await, new);
    assert_eq!(d.claim().await, None);
    let log = d.records(e.app).await;
    assert_eq!(
        log.len(),
        1,
        "the app hears nothing of the old ones: {log:?}"
    );
}

/// The rule of who may run (`apps::run_gate`), and a waiting event burns no attempt.
#[tokio::test]
async fn an_app_that_may_not_run_gets_nothing_and_loses_nothing() {
    let d = deliveries().await;
    let e = &d.e;
    let (w, m) = (&e.w, e.w.m());
    let live = e.listens("orders.created").await;
    let id = d.order().await;
    let r = d.due().await;
    let stopped = NotCalled::Stopped;
    // Off: nothing starts, and nothing is claimed.
    w.s.apps.set_events_enabled(false);
    assert_eq!(d.svc.start(&r).await.unwrap(), no(stopped));
    d.end(&r, not(stopped)).await;
    d.pass(HOLD);
    assert_eq!(d.claim().await, None);
    w.s.apps.set_events_enabled(true);

    let set = async |state, reason: Option<&str>| {
        let typed = &w.s.typed_nodes;
        let row = typed.get(w.team.id, e.app).await.unwrap().unwrap();
        let status = crate::providers::ProviderStatus {
            node_id: e.app,
            state,
            generation: row.generation + 1,
            observed_version_id: None,
            reason: reason.map(str::to_owned),
            message: None,
            detail: None,
            export: None,
            at: crate::now(),
        };
        typed.report(w.team.id, &status).await.unwrap();
    };
    use crate::providers::ProviderState::{Ready, Suspended};
    let over = NotCalled::OverLimit;
    for (reason, want) in [
        ("over_quota", over),
        ("over_limit", over),
        ("legal", stopped),
    ] {
        let r = d.due().await;
        set(Suspended, Some(reason)).await;
        let got = d.svc.start(&r).await.unwrap();
        // Which of the two words stands for a cap is the gate's matter.
        let StartAnswer::No { reason: got } = got else {
            panic!("{got:?}");
        };
        assert!(
            got == want || (reason != "legal" && got == stopped),
            "{reason}: {got:?}"
        );
        d.end(&r, not(got)).await;
        assert_eq!(d.claim().await, None);
        // The waits grow while nothing changes, up to this.
        d.pass(LONGEST_LOOK);
        set(Ready, None).await;
    }
    // In the trash after the start: no address.
    let r = d.due().await;
    d.ready(&r).await;
    w.s.nodes.trash(&m, e.app, None).await.unwrap();
    let want = AddressAnswer::No { reason: stopped };
    assert!(d.address(&r, live).await == want);
    d.end(&r, not(stopped)).await;
    w.s.nodes
        .restore(&m, e.app, Default::default())
        .await
        .unwrap();
    d.pass(LONGEST_LOOK);
    let r = d.due().await;
    let got = d.ready(&r).await;
    assert_eq!(body(&got)["attempt"], 1, "no attempt was burned");
    assert_eq!(body(&got)["id"], json!(id));
}

/// A release between two tries: what was made for the old version never goes to the new one, and the event
/// comes again for it, with its path.
#[tokio::test]
async fn a_release_between_two_tries_gives_no_address() {
    let d = deliveries().await;
    let e = &d.e;
    let old = e.listens("orders.created").await;
    let id = d.order().await;
    let r = d.due().await;
    assert_eq!(d.ready(&r).await.deployment_id, old);
    let bindings = to_shop(e.shop, "orders.read");
    let yaml = receiver(&bindings, &[("shop", "orders.created", "//new/hook")]);
    let new = e.live(e.app, &yaml).await;
    let stopped = NotCalled::Stopped;
    assert!(d.address(&r, old).await == AddressAnswer::No { reason: stopped });
    d.end(&r, not(stopped)).await;
    d.pass(HOLD);
    let r = d.due().await;
    let got = d.ready(&r).await;
    assert_eq!((got.deployment_id, got.path.as_str()), (new, "//new/hook"));
    assert_eq!(body(&got)["id"], json!(id));
}

/// One bad event: ten tries, then a dead letter, also when it is the only one; the next one does not wait
/// for it.
#[tokio::test]
async fn the_tenth_failure_is_a_dead_letter() {
    for others in [false, true] {
        let d = deliveries().await;
        d.e.listens("orders.created").await;
        let bad = d.order().await;
        for n in 1..=10 {
            assert_eq!(d.once(BAD).await, bad, "try {n}");
            if others {
                let good = d.order().await;
                assert_eq!(d.once(OK).await, good, "the next one goes on");
            }
            assert_eq!(d.claim().await, None, "it waits for its next try");
            d.pass(HALF_DAY);
        }
        assert_eq!(d.claim().await, None, "Ruum gave up");
        let log = d.records(d.e.app).await;
        let of = |s| log.iter().filter(|l| l.0 == s).count();
        assert_eq!(
            (of(Severity::Warn), of(Severity::Error)),
            (10, 1),
            "{log:?}"
        );
        let last = (
            Severity::Warn,
            "orders.created 10 dead status 500".to_owned(),
        );
        assert!(log.contains(&last), "{log:?}");
    }
}

/// Five different events fail: a pause that burns no attempts, whose trials take turns, so that it ends also
/// when the oldest event is bad.
#[tokio::test]
async fn five_different_failures_pause_and_one_success_ends_it() {
    let d = deliveries().await;
    d.e.listens("orders.created").await;
    let bad = d.order().await;
    for _ in 0..5 {
        d.order().await;
    }
    for _ in 0..5 {
        d.once(BAD).await;
    }
    assert_eq!(
        d.claim().await,
        None,
        "paused, though the sixth never failed"
    );
    // Trials: after 30 s, then the wait doubles to an hour.
    let mut wait = HOLD;
    let mut tried = Vec::new();
    for _ in 0..9 {
        d.pass(wait - Duration::from_secs(2));
        assert_eq!(d.claim().await, None);
        d.pass(Duration::from_secs(3));
        tried.push(d.once(BAD).await);
        wait = (wait * 2).min(Duration::from_secs(3600));
    }
    assert!(
        tried[..6]
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            == 6
    );
    assert!(tried.contains(&bad));
    d.pass(wait);
    // The oldest is still bad; the next trial is another one, and it is good.
    let mut left = 6;
    loop {
        let r = d.due().await;
        let got = body(&d.ready(&r).await);
        assert!(got["attempt"].as_u64().unwrap() <= 2, "{got}");
        if got["id"] == json!(bad) {
            d.end(&r, BAD).await;
        } else {
            d.end(&r, OK).await;
            left -= 1;
            break;
        }
        d.pass(Duration::from_secs(3601));
    }
    d.pass(HALF_DAY);
    while let Some(r) = d.claim().await {
        d.ready(&r).await;
        d.end(&r, OK).await;
        left -= 1;
    }
    assert_eq!(left, 0, "all came");
    let log = d.records(d.e.app).await;
    let errors = log.iter().filter(|l| l.0 == Severity::Error).count();
    assert_eq!(errors, 1, "one remark about the pause: {log:?}");
}

/// Each look may start the sandbox, so in the end there is one an hour.
#[tokio::test]
async fn an_app_that_crashes_is_looked_at_once_an_hour() {
    let d = deliveries().await;
    d.e.listens("orders.created").await;
    d.order().await;
    let minute = Duration::from_secs(60);
    let mut looks = Vec::new();
    for m in 0..600u32 {
        if let Some(r) = d.claim().await {
            looks.push(m);
            d.end(&r, not(NotCalled::NotRunning)).await;
        }
        d.pass(minute);
    }
    let gaps: Vec<u32> = looks.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[8..].iter().all(|g| *g >= 60), "{gaps:?}");
    d.pass(minute * 60);
    let r = d.due().await;
    let got = d.ready(&r).await;
    assert_eq!(body(&got)["attempt"], 1, "no attempt was burned");
    let log = d.records(d.e.app).await;
    let want = (
        Severity::Warn,
        "orders.created 1 not_ready not_running".to_owned(),
    );
    assert_eq!(
        log,
        [want],
        "one remark an hour of the process, not one for each look"
    );
}

/// The answer of `done` got lost, so it comes again: nothing changes, and the next event is there. An answer
/// after the lease went to somebody else changes nothing either.
#[tokio::test]
async fn a_lost_or_late_done_holds_nothing() {
    let d = deliveries().await;
    d.e.listens("orders.created").await;
    let (first, second) = (d.order().await, d.order().await);
    let r = d.due().await;
    assert_eq!(body(&d.ready(&r).await)["id"], json!(first));
    assert!(d.end(&r, OK).await.more);
    assert_eq!(d.end(&r, BAD).await, DoneAnswer::default());
    let r = d.due().await;
    assert_eq!(body(&d.ready(&r).await)["id"], json!(second));
    // The replica is gone. Nobody else gets the event while the lease holds.
    let other = EventDelivery::new(&d.e.w.s);
    d.pass(Duration::from_secs(239));
    assert!(other.claim(&ClaimQuery::any(32)).await.unwrap().is_empty());
    d.pass(Duration::from_secs(1));
    assert!(
        other.claim(&ClaimQuery::any(32)).await.unwrap().is_empty(),
        "a failed try waits"
    );
    d.pass(Duration::from_secs(12));
    let again = other.claim(&ClaimQuery::any(32)).await.unwrap().remove(0);
    assert_eq!(again.delivery_id, r.delivery_id);
    assert_eq!(d.end(&r, OK).await, DoneAnswer::default(), "late");
    let got = d.ready(&again).await;
    assert_eq!(
        (&body(&got)["id"], &body(&got)["attempt"]),
        (&json!(second), &json!(2))
    );
}

/// `Retry-After` counts on 429 and 503, at most an hour; a server that stops gives back at once.
#[tokio::test]
async fn retry_after_and_what_a_stopping_server_gives_back() {
    let d = deliveries().await;
    d.e.listens("orders.created").await;
    d.order().await;
    let r = d.due().await;
    d.end(&r, not(NotCalled::Stopping)).await;
    let r = d.due().await;
    assert_eq!(body(&d.ready(&r).await)["attempt"], 1);
    let answered = |status, after| DeliveryEnd::Answered {
        status,
        retry_after: Some(after),
    };
    d.end(&r, answered(429, u64::MAX)).await;
    d.pass(Duration::from_secs(3590));
    assert_eq!(d.claim().await, None);
    d.pass(Duration::from_secs(11));
    // The second failure waits 30 s to 36 s whatever a 500 says.
    d.once(answered(500, 3600)).await;
    d.pass(Duration::from_secs(37));
    d.once(OK).await;
}

/// A stored event that does not open is no loop without an end, and its content is in no log.
#[tokio::test]
async fn an_event_that_does_not_open_counts_as_a_failure() {
    let d = deliveries().await;
    d.e.listens("orders.created").await;
    assert_eq!(d.e.send(d.e.shop, "orders.created").await, 1);
    let r = d.due().await;
    let unreadable = NotCalled::Unreadable;
    assert_eq!(d.svc.start(&r).await.unwrap(), no(unreadable));
    d.end(&r, not(unreadable)).await;
    d.pass(Duration::from_secs(13));
    d.order().await;
    // It was tried first and waits; the good one comes when it is its turn.
    let r = d.due().await;
    assert_eq!(d.svc.start(&r).await.unwrap(), no(unreadable));
}

/// A key store that fails as often as the test says, for one purpose.
#[derive(Default)]
struct FlakyKeys {
    rows: MemoryTenantKeyStore,
    fails: std::sync::Mutex<(&'static str, u32)>,
}

#[async_trait::async_trait]
impl TenantKeyStore for FlakyKeys {
    async fn get_for(&self, t: TenantId, purpose: &str) -> crate::Result<Option<StoredKey>> {
        {
            let mut fails = self.fails.lock().unwrap();
            if fails.0 == purpose && fails.1 > 0 {
                fails.1 -= 1;
                return Err(crate::Error::Internal("the key store failed (test)".into()));
            }
        }
        self.rows.get_for(t, purpose).await
    }

    async fn insert_if_missing_for(
        &self,
        t: TenantId,
        purpose: &str,
        wrapped: &WrappedKey,
    ) -> crate::Result<StoredKey> {
        self.rows.insert_if_missing_for(t, purpose, wrapped).await
    }
}

/// A fault of Ruum is no fault of the event: no attempt counts, whatever fails and however often.
#[tokio::test]
async fn a_fault_of_ruum_burns_no_attempt() {
    let mut d = deliveries().await;
    let keys = Arc::new(FlakyKeys::default());
    let wrapper = Arc::new(LocalKekWrapper::from_bytes(&[9; 32]));
    d.e.w.s.tenant_keys = Arc::new(TenantKeys::new(keys.clone(), wrapper));
    d.svc = EventDelivery::new(&d.e.w.s);
    let d = d;
    d.e.listens("orders.created").await;
    let person = Some(d.e.w.member);
    let id = d.publish("orders.created", "{}", person).await;
    let fail = |purpose, n| *keys.fails.lock().unwrap() = (purpose, n);

    // The key of the content fails once: the delivery was not started, so the repeat gets it.
    let r = d.due().await;
    fail(PURPOSE_APP_EVENTS, 1);
    assert!(d.svc.start(&r).await.is_err());
    assert_eq!(body(&d.ready(&r).await)["attempt"], 1);
    d.end(&r, not(NotCalled::Stopping)).await;

    // It fails for longer than the runtime API asks, more often than an event has attempts.
    for _ in 0..12 {
        let r = d.due().await;
        fail(PURPOSE_APP_EVENTS, 1);
        assert!(d.svc.start(&r).await.is_err());
        d.end(&r, not(NotCalled::Error)).await;
        d.pass(HOLD);
    }

    // The key of the person is read after the start.
    let r = d.due().await;
    fail(PURPOSE_PSEUDONYM, 1);
    assert!(d.svc.start(&r).await.is_err());
    let lost = NotCalled::NotClaimed;
    assert_eq!(d.svc.start(&r).await.unwrap(), no(lost));
    d.end(&r, not(lost)).await;
    d.pass(HOLD);

    // A server without the key of the tokens starts nothing.
    let mut without = d.e.w.s.clone();
    without.app_user_tokens = None;
    let r = d.due().await;
    assert!(EventDelivery::new(&without).start(&r).await.is_err());
    let got = body(&d.ready(&r).await);
    assert_eq!((&got["id"], &got["attempt"]), (&json!(id), &json!(1)));
}

/// The binding gives the events of its target only, whatever the store says.
#[tokio::test]
async fn an_event_of_another_publisher_is_not_delivered() {
    for started in [false, true] {
        let d = deliveries().await;
        let live = d.e.listens("orders.created").await;
        d.order().await;
        let r = d.due().await;
        if started {
            d.ready(&r).await;
        }
        d.e.events.set_publisher(NodeId(Uuid::now_v7()));
        let reason = NotCalled::SubscriptionEnded;
        if started {
            assert!(d.address(&r, live).await == AddressAnswer::No { reason });
        } else {
            assert_eq!(d.svc.start(&r).await.unwrap(), no(reason));
        }
    }
}

/// A remark whose record had no place is made the next time, not an hour later.
#[tokio::test]
async fn a_lost_record_does_not_use_up_the_remark() {
    let d = deliveries().await;
    d.e.listens("orders.created").await;
    d.order().await;
    let silent = not(NotCalled::NotRunning);
    let full = d.svc.fill_records();
    let r = d.due().await;
    d.end(&r, silent).await;
    drop(full);
    assert!(d.records(d.e.app).await.is_empty(), "it was lost");
    let lost = || d.e.events.counters().counted()[2];
    assert_eq!(lost(), 1, "the alarm counts it");
    for _ in 0..2 {
        d.pass(HOLD * 4);
        let r = d.due().await;
        d.end(&r, silent).await;
    }
    assert_eq!(d.records(d.e.app).await.len(), 1);
    assert_eq!(lost(), 1);
}

/// One tenant holds at most four places, and a claim is bounded.
#[tokio::test]
async fn a_tenant_has_four_places() {
    let d = deliveries().await;
    let e = &d.e;
    let w = &e.w;
    let yaml = receiver(
        &to_shop(e.shop, "orders.read"),
        &[("shop", "orders.created", "/hook")],
    );
    for i in 0..6 {
        let app = w.app_in(&w.m(), w.projects, &format!("Listener {i}")).await;
        e.live(app, &yaml).await;
    }
    d.order().await;
    let all = d.svc.claim(&ClaimQuery::any(u32::MAX)).await.unwrap();
    assert_eq!(all.len(), 4);
    assert!(d.svc.claim(&ClaimQuery::any(32)).await.unwrap().is_empty());
    d.end(&all[0], OK).await;
    assert_eq!(d.svc.claim(&ClaimQuery::any(32)).await.unwrap().len(), 1);
}

/// The places that a replica keeps for quiet spaces: a space that holds a delivery gets none of them, and one
/// that holds none gets one (card R-6d2).
#[tokio::test]
async fn a_kept_place_is_only_for_a_space_that_holds_none() {
    let d = deliveries().await;
    let w = &d.e.w;
    let yaml = receiver(
        &to_shop(d.e.shop, "orders.read"),
        &[("shop", "orders.created", "/hook")],
    );
    for i in 0..3 {
        let app = w.app_in(&w.m(), w.projects, &format!("Listener {i}")).await;
        d.e.live(app, &yaml).await;
    }
    d.order().await;
    let kept = ClaimQuery {
        limit: 32,
        idle_spaces: true,
    };
    let one = d.svc.claim(&kept).await.unwrap();
    assert_eq!(one.len(), 1);
    assert!(d.svc.claim(&kept).await.unwrap().is_empty());
    d.end(&one[0], OK).await;
    assert_eq!(d.svc.claim(&kept).await.unwrap().len(), 1);
    assert_eq!(
        d.svc.claim(&ClaimQuery::any(32)).await.unwrap().len(),
        1,
        "the third"
    );
}

/// What a test run did is in the meters: what the publisher sent once, each try that called the receiver, and
/// the bytes, each for the app that pays (card R-6d2).
#[tokio::test]
async fn the_meters_equal_the_events_tries_and_bytes() {
    use crate::apps::runtime_api::RuntimeApiService;
    use crate::apps::runtime_api::wire::{Caller, EventQuery};
    use crate::usage::{EventUsage, Meter, UsageService};
    let d = deliveries().await;
    let e = &d.e;
    let (s, team) = (&e.w.s, e.w.team.id);
    let usage = UsageService::new(e.metering.clone(), s.apps.clone());
    let live = live_of(&e.w, e.shop).await.unwrap();
    let caller: Caller = crate::apps::jobs::live_caller(team, e.shop, live);
    let publish = async |key: &str| {
        let q: EventQuery = serde_json::from_value(json!({
            "caller": caller, "topic": "orders.created", "content": "{\"n\":1}",
            "idempotency_key": key,
        }))
        .unwrap();
        RuntimeApiService::new(s).publish_event(&q).await.unwrap();
    };
    publish("for nobody").await;
    e.listens("orders.created").await;
    for key in ["one", "one", "two"] {
        publish(key).await;
    }
    // Two failures, one success; a look at an app that is not there is no try.
    d.once(BAD).await;
    let r = d.due().await;
    d.end(&r, not(NotCalled::Stopped)).await;
    d.pass(HOLD);
    d.once(DeliveryEnd::TimedOut).await;
    d.pass(HALF_DAY);
    d.once(OK).await;
    // The server of this one is gone.
    d.pass(HALF_DAY);
    let r = d.due().await;
    d.ready(&r).await;
    d.pass(HALF_DAY);
    d.claim().await;

    // Two events of 7 bytes, sealed with a nonce and a tag, and a row for each and for each delivery.
    let want = EventUsage {
        accepted: 2,
        deliveries: 4,
        stored_bytes: 2 * (7 + 28 + 512 + 512),
    };
    usage.flush().await;
    let got = usage.app_usage(team).await.unwrap().events;
    assert_eq!(got, Some(want));
    let now = crate::now();
    usage.pass(now).await;
    usage.pass(now).await;
    let day = time::Duration::days(1);
    let rows = e.metering.store.counters(team, now - day, now + day).await;
    let mut of: Vec<(NodeId, Meter, i64)> = Vec::new();
    for (c, n) in rows.unwrap() {
        if c.meter.as_str().starts_with("event_") {
            match of.iter_mut().find(|o| (o.0, o.1) == (c.app, c.meter)) {
                Some(o) => o.2 += n,
                None => of.push((c.app, c.meter, n)),
            }
        }
    }
    of.sort_by_key(|o| o.1.as_str());
    let want = [
        (e.shop, Meter::EventBytes, want.stored_bytes),
        (e.app, Meter::EventDeliveries, 4),
        (e.shop, Meter::EventMessages, 2),
    ];
    assert_eq!(of, want);
    s.apps.set_events_enabled(false);
    assert_eq!(usage.app_usage(team).await.unwrap().events, None);
}

/// The publisher hears how many get it, not who.
#[tokio::test]
async fn the_publishers_log_has_the_count() {
    use crate::apps::runtime_api::RuntimeApiService;
    use crate::apps::runtime_api::wire::{Caller, EventAnswer, EventQuery};
    let d = deliveries().await;
    let e = &d.e;
    e.listens("orders.created").await;
    let live = live_of(&e.w, e.shop).await.unwrap();
    let caller: Caller = crate::apps::jobs::live_caller(e.w.team.id, e.shop, live);
    let q: EventQuery = serde_json::from_value(json!({
        "caller": caller,
        "topic": "orders.created",
        "content": "{\"secret\":\"hook-marker\"}",
        "idempotency_key": "one",
    }))
    .unwrap();
    let svc = RuntimeApiService::new(&e.w.s);
    for _ in 0..2 {
        let a = svc.publish_event(&q).await.unwrap();
        assert!(matches!(a, EventAnswer::Accepted { subscribers: 1, .. }));
    }
    let log = d.records(e.shop).await;
    assert_eq!(log, [(Severity::Info, "orders.created 1".into())], "once");
    let s = &e.w.s;
    let (m, query) = (e.w.m(), LogQuery::default());
    let logs = s.telemetry.search_logs(s, &m, e.shop, query).await;
    let shown = format!("{:?}", logs.unwrap().items);
    for secret in ["hook-marker", &e.app.to_string()] {
        assert!(!shown.contains(secret), "{secret}");
    }
}
