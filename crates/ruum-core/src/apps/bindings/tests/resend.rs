//! Card R-6d1: what a person sends again goes past no check of the delivery, and who may do it. The rules of
//! the queue are in `apps/events/conformance/resend.rs`.

use super::deliveries::{BAD, Deliveries, HALF_DAY, HOLD, OK, deliveries, no, not, sha256, valid};
use super::subscriptions::{receiver, to_shop};
use super::*;
use crate::apps::events::delivery::EventDelivery;
use crate::apps::events::delivery::wire::{NotCalled, StartAnswer};
use crate::apps::events::resend::{
    Acted, Action, AppEventActionResult, AppEventDelivery, AppEventSelection, AppEventSubscription,
    Letters, ListedState, ReplayAppEvents,
};
use crate::apps::events::{AppEvents, EventLimits, EventStore, PlainEvent};
use crate::paging::PageRequest;

const MARKER: &str = "resend-marker";
const WAYS: [Way; 2] = [Way::Redeliver, Way::Replay];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Redeliver,
    Replay,
}

fn everything() -> AppEventSelection {
    AppEventSelection {
        delivery_ids: None,
        all: Some(true),
    }
}

fn last_week() -> ReplayAppEvents {
    let now = crate::now();
    ReplayAppEvents {
        from: now - time::Duration::days(7),
        to: now + time::Duration::minutes(1),
        dry_run: false,
    }
}

async fn subscriptions(
    s: &Services,
    c: &Context,
    app: NodeId,
) -> Result<Vec<AppEventSubscription>> {
    let found = s
        .apps
        .list_app_event_subscriptions(c, app, PageRequest::default());
    Ok(found.await?.items)
}

/// The only subscription of the app.
async fn subscription(s: &Services, c: &Context, app: NodeId) -> AppEventSubscription {
    let mut found = subscriptions(s, c, app).await.unwrap();
    assert_eq!(found.len(), 1);
    found.remove(0)
}

async fn listed(
    s: &Services,
    c: &Context,
    app: NodeId,
    subscription: Uuid,
) -> Result<Vec<AppEventDelivery>> {
    let page = PageRequest::default();
    let found = s
        .apps
        .list_app_event_deliveries(c, app, subscription, None, page);
    Ok(found.await?.items)
}

async fn again(
    s: &Services,
    c: &Context,
    app: NodeId,
    subscription: Uuid,
    way: Way,
) -> Result<AppEventActionResult> {
    match way {
        Way::Redeliver => {
            let req = everything();
            s.apps.redeliver_app_events(c, app, subscription, req).await
        }
        Way::Replay => {
            let req = last_week();
            s.apps.replay_app_events(c, app, subscription, req).await
        }
    }
}

/// What a server writes that read the bindings before the app got its present one: they bound nothing.
async fn read_before(
    events: &dyn EventStore,
    c: &Context,
    app: NodeId,
    subscription: Uuid,
    way: Way,
) -> Acted {
    let action = match way {
        Way::Redeliver => Action::Redeliver(Letters::All),
        Way::Replay => {
            let ReplayAppEvents { from, to, dry_run } = last_week();
            Action::Replay { from, to, dry_run }
        }
    };
    let limits = EventLimits::of(crate::tenants::Plan::Team);
    let acted = events.act(c, app, subscription, &action, &[], &limits);
    acted.await.unwrap()
}

impl Deliveries {
    async fn sub(&self) -> Uuid {
        let w = &self.e.w;
        subscription(&w.s, &w.m(), self.e.app).await.id
    }

    async fn again(&self, way: Way) -> Result<AppEventActionResult> {
        let w = &self.e.w;
        again(&w.s, &w.m(), self.e.app, self.sub().await, way).await
    }

    /// An event that `way` sends again: a dead letter, or one that was delivered.
    async fn over(&self, way: Way) -> Uuid {
        let data = format!("{{\"a\":\"{MARKER}\"}}");
        let id = self.publish("orders.created", &data, None).await;
        if way == Way::Replay {
            assert_eq!(self.once(OK).await, id);
            return id;
        }
        for _ in 0..10 {
            assert_eq!(self.once(BAD).await, id);
            self.pass(HALF_DAY);
        }
        id
    }

    async fn states(&self) -> Vec<ListedState> {
        let w = &self.e.w;
        let sub = self.sub().await;
        let found = listed(&w.s, &w.m(), self.e.app, sub).await.unwrap();
        found.into_iter().map(|d| d.state).collect()
    }
}

const ONE: AppEventActionResult = AppEventActionResult {
    count: 1,
    more: false,
};
const NONE: AppEventActionResult = AppEventActionResult {
    count: 0,
    more: false,
};
const ONE_ACTED: Acted = Acted::Done {
    count: 1,
    more: false,
};

/// The binding, its scope, the relationship and who may run are asked at the delivery, as for a new event.
#[tokio::test]
async fn what_is_sent_again_passes_every_check() {
    for way in WAYS {
        for how in ["ended", "narrowed", "no relationship", "suspended", "off"] {
            let d = deliveries().await;
            let e = &d.e;
            let w = &e.w;
            d.listens_with("orders.read, orders.finance").await;
            let id = d.over(way).await;
            assert_eq!(d.claim().await, None);
            let reason = match how {
                "ended" => {
                    d.end_bindings().await;
                    NotCalled::SubscriptionEnded
                }
                "narrowed" => {
                    e.store.narrow_bindings("orders.read");
                    NotCalled::SubscriptionEnded
                }
                "no relationship" => {
                    let row = e.binding_rows().await.remove(0);
                    let gone = crate::apps::bindings::binding_tuples(&row);
                    let gone = gone.into_iter().map(RelationshipUpdate::Delete).collect();
                    w.s.authz.write(gone).await.unwrap();
                    NotCalled::NotAllowed
                }
                "suspended" => {
                    let typed = &w.s.typed_nodes;
                    let row = typed.get(w.team.id, e.app).await.unwrap().unwrap();
                    let status = crate::providers::ProviderStatus {
                        node_id: e.app,
                        state: crate::providers::ProviderState::Suspended,
                        generation: row.generation + 1,
                        observed_version_id: None,
                        reason: Some("legal".into()),
                        message: None,
                        detail: None,
                        export: None,
                        at: crate::now(),
                    };
                    typed.report(w.team.id, &status).await.unwrap();
                    NotCalled::Stopped
                }
                _ => NotCalled::Stopped,
            };
            assert_eq!(d.again(way).await.unwrap(), ONE, "{way:?} {how}");
            if how == "off" {
                w.s.apps.set_events_enabled(false);
                assert_eq!(d.claim().await, None, "{way:?}: nothing starts");
                w.s.apps.set_events_enabled(true);
                assert_eq!(d.once(OK).await, id, "{way:?}");
                continue;
            }
            let r = d.due().await;
            assert_eq!(d.svc.start(&r).await.unwrap(), no(reason), "{way:?} {how}");
            d.end(&r, not(reason)).await;
            assert_eq!(d.claim().await, None);
        }
    }
}

/// It goes to the version that is live now, with the same ID; an app in the trash gets nothing, and a
/// subscription that ended neither.
#[tokio::test]
async fn it_goes_to_the_live_version_or_nowhere() {
    for way in WAYS {
        let d = deliveries().await;
        let e = &d.e;
        let w = &e.w;
        e.listens("orders.created").await;
        let id = d.over(way).await;
        let yaml = |topic| receiver(&to_shop(e.shop, "orders.read"), &[("shop", topic, "/new")]);
        let new = e.live(e.app, &yaml("orders.created")).await;
        assert_eq!(d.again(way).await.unwrap(), ONE);
        let r = d.due().await;
        let got = d.ready(&r).await;
        assert_eq!((got.deployment_id, got.path.as_str()), (new, "/new"));
        let content: Value = serde_json::from_str(&got.body.0).unwrap();
        assert_eq!(content["id"], json!(id), "the same ID");
        assert_eq!(content["attempt"], 1);
        assert_eq!(content["replay"], way == Way::Replay);
        d.end(&r, OK).await;

        let conflict = async |sub| {
            let refused = again(&w.s, &w.m(), e.app, sub, way).await.unwrap_err();
            let (status, code, ..) = refusal(&refused);
            assert_eq!((status, code.as_str()), (409, "conflict"), "{way:?}");
        };
        let sub = d.sub().await;
        w.s.nodes.trash(&w.m(), e.app, None).await.unwrap();
        conflict(sub).await;
        w.s.nodes
            .restore(&w.m(), e.app, Default::default())
            .await
            .unwrap();
        e.live(e.app, &yaml("orders.paid")).await;
        conflict(sub).await;
        assert_eq!(d.claim().await, None);
    }
}

/// The request of an event that is sent again is made where every request is made: its token covers its own
/// body and names the subscription (card EVTBIND).
#[tokio::test]
async fn the_token_of_what_is_sent_again_covers_its_own_body() {
    for way in WAYS {
        let d = deliveries().await;
        d.listens_with("orders.read").await;
        let id = d.over(way).await;
        assert_eq!(d.again(way).await.unwrap(), ONE);
        let r = d.due().await;
        let got = d.ready(&r).await;
        let sent = super::deliveries::body(&got);
        assert_eq!(sent["id"], json!(id));
        assert_eq!(sent["replay"], way == Way::Replay);
        let claims = d.user_keys.verify(got.user_token.expose()).unwrap();
        valid("user-token.schema.json", &claims);
        let event = &claims["event"];
        assert_eq!(event["body_sha256"], sha256(&got.body.0), "{way:?}");
        assert_eq!(event["subscription"], "orders.*", "{way:?}");
    }
}

/// The app gets its binding back: what was published before that stays undelivered, whoever sends it again
/// and whatever its delivery was made.
#[tokio::test]
async fn an_event_from_before_the_present_binding_never_comes() {
    for way in WAYS {
        let d = deliveries().await;
        let e = &d.e;
        let live = e.listens("orders.created").await;
        d.over(way).await;
        d.end_bindings().await;
        e.w.publish(&e.w.m(), e.app, live).await;
        assert_eq!(e.binding_rows().await.len(), 1, "a new row");
        // The new binding gets older too. The time of the delivery, which is new, says nothing.
        d.pass(HOLD);
        // It is not counted, and a dead letter stays.
        let before = d.states().await;
        assert_eq!(d.again(way).await.unwrap(), NONE, "{way:?}");
        assert_eq!(d.states().await, before);
        assert_eq!(d.claim().await, None);
        // The binding changed after the action read it: the delivery still sees the old event.
        let (m, sub) = (e.w.m(), d.sub().await);
        let acted = read_before(&*e.events, &m, e.app, sub, way).await;
        assert_eq!(acted, ONE_ACTED, "{way:?}");
        let old = NotCalled::BeforeBinding;
        let r = d.due().await;
        assert_eq!(d.svc.start(&r).await.unwrap(), no(old), "{way:?}");
        d.end(&r, not(old)).await;
        assert_eq!(d.claim().await, None);
        // Nobody sees that Ruum dropped it, and it cannot be sent again.
        assert!(!d.states().await.contains(&ListedState::Waiting));
        if way == Way::Redeliver {
            assert!(d.states().await.is_empty());
            assert_eq!(d.again(way).await.unwrap().count, 0);
        }
        let new = d.order().await;
        assert_eq!(d.once(OK).await, new);
    }
}

/// A release that only adds a scope makes a new binding row and keeps the subscription. A dead letter from
/// before it cannot arrive any more: it stays listed, no count promises it, and a person can delete it.
#[tokio::test]
async fn a_release_that_adds_a_scope_loses_no_dead_letter() {
    for way in WAYS {
        let d = deliveries().await;
        let e = &d.e;
        let (w, m) = (&e.w, e.w.m());
        d.listens_with("orders.read").await;
        d.over(way).await;
        let (sub, row) = (subscription(&w.s, &m, e.app).await, e.binding_rows().await);
        d.pass(HOLD);
        d.listens_with("orders.read, orders.finance").await;
        let (now, rows) = (subscription(&w.s, &m, e.app).await, e.binding_rows().await);
        assert_eq!(now.id, sub.id);
        assert!(now.active_since < rows[0].created_at, "it was kept");
        assert!(rows.len() == 1 && rows[0].id != row[0].id, "a new row");

        let before = d.states().await;
        assert_eq!(d.again(way).await.unwrap(), NONE, "{way:?}");
        let counted = ReplayAppEvents {
            dry_run: true,
            ..last_week()
        };
        let counted = w.s.apps.replay_app_events(&m, e.app, sub.id, counted);
        assert_eq!(counted.await.unwrap(), NONE);
        assert_eq!(d.claim().await, None);
        assert_eq!(d.states().await, before);
        if way == Way::Redeliver {
            assert_eq!(before, [ListedState::Dead]);
            assert_eq!(subscription(&w.s, &m, e.app).await.dead, 1);
            let gone = w.s.apps.discard_app_events(&m, e.app, sub.id, everything());
            assert_eq!(gone.await.unwrap(), ONE);
        }
        // An event of the present binding is sent again.
        let new = d.over(way).await;
        assert_eq!(d.again(way).await.unwrap(), ONE, "{way:?}");
        assert_eq!(d.once(OK).await, new);
    }
}

/// A range whose ends do not fit the calendar in UTC is refused with its place, and nothing is written.
#[tokio::test]
async fn a_range_at_the_edge_of_the_calendar_is_refused() {
    let d = deliveries().await;
    let e = &d.e;
    let (w, m) = (&e.w, e.w.m());
    e.listens("orders.created").await;
    d.over(Way::Replay).await;
    let sub = d.sub().await;
    let replay = async |from: &str, to: &str, dry_run: bool| {
        let req = json!({ "from": from, "to": to, "dry_run": dry_run });
        let req: ReplayAppEvents = serde_json::from_value(req).unwrap();
        w.s.apps.replay_app_events(&m, e.app, sub, req).await
    };
    let (early, late) = ("0000-01-01T00:00:00+01:00", "9999-12-31T23:59:59-01:00");
    for dry_run in [true, false] {
        for (from, to, pointer) in [
            ("2026-01-01T00:00:00Z", late, "/to"),
            (early, "9999-01-01T00:00:00Z", "/from"),
        ] {
            let refused = replay(from, to, dry_run).await.unwrap_err();
            let (status, code, _, details) = refusal(&refused);
            assert_eq!((status, code.as_str()), (422, "validation_failed"));
            assert_eq!(details["pointer"], pointer);
        }
    }
    assert_eq!(d.states().await, [ListedState::Delivered]);
    assert!(w.entries(EventType::AppEventsReplayed).is_empty());
    // The first and the last time that fit, with the entry that the schema wants.
    let (from, to) = ("0000-01-01T00:00:00Z", "9999-12-31T23:59:59Z");
    assert_eq!(replay(from, to, false).await.unwrap(), ONE);
    let entry = w.entries(EventType::AppEventsReplayed).remove(0).data;
    assert_eq!((&entry["from"], &entry["to"]), (&json!(from), &json!(to)));
}

/// The same with real rows: the times of the event and of the binding are both from the database.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_event_from_before_the_present_binding_never_comes(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        for way in WAYS {
            before_the_binding_on_postgres(&pool, way).await;
        }
    })
    .await;
}

async fn system(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn before_the_binding_on_postgres(pool: &sqlx::PgPool, way: Way) {
    use crate::apps::deployments::node22::{Node22, Node22Settings};
    use crate::runtime::{MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage};
    let mut s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
    s.sharing = Arc::new(crate::sharing::postgres::PgSharingStore::new(
        pool.clone(),
        s.authz.clone(),
        s.nodes.clone(),
    ));
    let (registry, usage) = (MemoryRegistry::new(), Arc::new(MemoryUsage::new()));
    let mut parts = crate::apps::AppParts::postgres(pool.clone());
    parts.runtime = Arc::new(MemoryDriver::new(registry.clone(), usage.clone()));
    crate::apps::install(&mut s, parts).unwrap();
    s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(registry, usage)),
        settings: Node22Settings {
            start_wait: Duration::from_secs(5),
            ..Node22Settings::default()
        },
        tokens: None,
    });
    s.apps.set_events_enabled(true);
    let key = crate::apps::workload_tokens::Ed25519Key::from_seed([7; 32]).unwrap();
    s.app_user_tokens = Some(Arc::new(key));
    let workload =
        crate::apps::workload_tokens::WorkloadTokenIssuer::generate("https://ruum.example");
    s.workload_tokens = Some(Arc::new(workload));
    let w = world_of(s, Arc::new(MemoryJournal::default())).await;
    let (m, t) = (w.m(), w.team.id);
    let shop = w.app_in(&m, w.projects, "Shop").await;
    let app = w.app_in(&m, w.projects, "Invoices").await;
    let live = async |app, yaml: &str| {
        let dep = w.ready(&m, app, yaml, w.projects).await;
        w.publish(&m, app, dep).await
    };
    live(shop, super::subscriptions::SHOP).await;
    let yaml = receiver(
        &to_shop(shop, "orders.read"),
        &[("shop", "orders.created", "/hook")],
    );
    let version = live(app, &yaml).await;

    let svc = EventDelivery::new(&w.s);
    let events = AppEvents::new(w.s.apps.deps().events.clone(), w.s.tenant_keys.clone());
    let publish = async || {
        let event = PlainEvent {
            tenant: t,
            app: shop,
            topic: "orders.created",
            scope: "orders.read",
            content: b"{}",
            idempotency_key: None,
            on_behalf_of: None,
            trace: None,
        };
        let limits = EventLimits::of(crate::tenants::Plan::Team);
        events.publish(event, &limits).await.unwrap();
    };
    publish().await;
    // Its first delivery ends, as a dead letter or as delivered.
    let state = match way {
        Way::Redeliver => "dead",
        Way::Replay => "delivered",
    };
    let sql = "update app_event_deliveries set state = $2, \
               finished_at = now() where tenant_id = $1";
    let mut tx = system(pool).await;
    let n = sqlx::query(sql).bind(t).bind(state).execute(&mut *tx).await;
    assert_eq!(n.unwrap().rows_affected(), 1);
    let sql = "update app_event_subscriptions set waiting = 0 where tenant_id = $1";
    sqlx::query(sql).bind(t).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    // The binding ends, the subscription stays (a sync that was late), and the app gets a new binding.
    let of = |active_only| BindingQuery {
        principal: Some(app.0),
        active_only,
        ..Default::default()
    };
    let rows = w.rows(of(true)).await;
    let ids: Vec<Uuid> = rows.iter().map(|b| b.id).collect();
    let store = w.s.apps.store();
    let gone = RevokeReason::TargetGone;
    store
        .revoke_bindings(&app_ctx(t, app), &*w.s.authz, &ids, gone)
        .await
        .unwrap();
    w.publish(&m, app, version).await;
    let new = w.rows(of(true)).await;
    assert!(new.len() == 1 && new[0].id != ids[0], "a new row");

    let sub = subscription(&w.s, &m, app).await.id;
    let none = again(&w.s, &m, app, sub, way).await.unwrap();
    assert_eq!(none, NONE, "{way:?}");
    // A server that read the bindings before the new one came.
    let store = &*w.s.apps.deps().events;
    let acted = read_before(store, &m, app, sub, way).await;
    assert_eq!(acted, ONE_ACTED, "{way:?}");
    let queued = "select max(queued_at) from app_event_deliveries where tenant_id = $1";
    let mut tx = system(pool).await;
    let queued: time::OffsetDateTime = sqlx::query_scalar(queued)
        .bind(t)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    drop(tx);
    assert!(queued > new[0].created_at, "the delivery itself is new");
    let due = svc.claim(32).await.unwrap();
    assert_eq!(due.len(), 1);
    let old = NotCalled::BeforeBinding;
    assert_eq!(svc.start(&due[0]).await.unwrap(), no(old), "{way:?}");
    let done = crate::apps::events::delivery::wire::DeliveryDone {
        delivery: due[0],
        deployment_id: None,
        end: not(old),
        duration_ms: 1,
    };
    assert!(svc.done(&done).await.unwrap().recorded);
    // The same way with an event of the present binding: it comes.
    publish().await;
    let due = svc.claim(32).await.unwrap();
    let got = svc.start(&due[0]).await.unwrap();
    assert!(matches!(got, StartAnswer::Ready(_)), "{got:?}");
}

/// The lists need `edit`, the actions a person with `manage`, and both the app that receives the events.
#[tokio::test]
async fn who_sees_and_who_sends_again() {
    let d = deliveries().await;
    let e = &d.e;
    let w = &e.w;
    e.listens("orders.created").await;
    d.over(Way::Redeliver).await;
    let sub = d.sub().await;
    let status = |r: Result<()>| match r {
        Ok(()) => (200, None),
        Err(e) => {
            let (status, code, ..) = refusal(&e);
            (status, Some(code))
        }
    };
    // Each call with a body that is not valid too: who may not, learns nothing of the request.
    let lists = async |c: &Context| {
        let a = subscriptions(&w.s, c, e.app).await.map(drop);
        let b = listed(&w.s, c, e.app, sub).await.map(drop);
        let (a, b) = (status(a), status(b));
        assert_eq!(a, b);
        a
    };
    let actions = async |c: &Context| {
        let apps = &w.s.apps;
        let bad = AppEventSelection::default;
        let mut all = vec![
            status(
                apps.redeliver_app_events(c, e.app, sub, bad())
                    .await
                    .map(drop),
            ),
            status(
                apps.discard_app_events(c, e.app, sub, bad())
                    .await
                    .map(drop),
            ),
        ];
        let mut bad = last_week();
        bad.to = bad.from;
        all.push(status(
            apps.replay_app_events(c, e.app, sub, bad).await.map(drop),
        ));
        all.dedup();
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    };
    let no = |status, code: &str| (status, Some(code.to_owned()));
    let (denied, person) = (no(403, "permission_denied"), no(403, "user_required"));

    // `view` comes from the folder.
    assert_eq!(lists(&w.g()).await, denied);
    assert_eq!(actions(&w.g()).await, denied);
    let to = Grantee::User { id: w.guest };
    let grant = w.s.sharing.add_grant(&w.o(), e.app, to, Role::Edit).await;
    let grant = grant.unwrap().value.id;
    assert_eq!(lists(&w.g()).await, (200, None));
    assert_eq!(actions(&w.g()).await, denied);
    w.s.sharing
        .update_grant(&w.o(), e.app, grant, Role::Manage)
        .await
        .unwrap();
    assert_eq!(actions(&w.g()).await, no(422, "validation_failed"));
    // An agent reads, and never acts, whatever its person may do.
    let agent = w.agent(w.owner, None, Role::Manage).await;
    assert_eq!(lists(&agent).await, (200, None));
    assert_eq!(actions(&agent).await, person);
    let reader = w.agent(w.owner, None, Role::View).await;
    assert_eq!(lists(&reader).await, no(403, "scope_exceeded"));
    let mut link = w.m();
    link.actor = Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::ShareLink,
            id: crate::ids::PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: None,
    };
    assert_eq!(lists(&link).await.0, 403);
    assert_eq!(actions(&link).await, person);
    // One who does not see the app hears of no app; the publisher's people get no word of the receiver.
    let hidden = w.app_in(&w.o(), w.private, "Hidden").await;
    let unseen = refusal(&listed(&w.s, &w.g(), hidden, sub).await.unwrap_err());
    let unknown = NodeId::new();
    let nothing = refusal(&listed(&w.s, &w.g(), unknown, sub).await.unwrap_err());
    assert_eq!((unseen.0, &unseen), (404, &nothing));
    // A subscription of another app is as unknown as one that never was.
    for way in WAYS {
        let other = again(&w.s, &w.m(), e.shop, sub, way).await.unwrap_err();
        let never = again(&w.s, &w.m(), e.shop, Uuid::now_v7(), way).await;
        assert_eq!(body(&other), body(&never.unwrap_err()));
        assert_eq!(refusal(&other).0, 404);
    }
    let other = listed(&w.s, &w.m(), e.shop, sub).await.unwrap_err();
    let never = listed(&w.s, &w.m(), e.shop, Uuid::now_v7()).await;
    assert_eq!(body(&other), body(&never.unwrap_err()));
    assert_eq!(d.states().await, [ListedState::Dead], "nothing changed");
}

/// The lists, the journal and the logs of the app name the event, never its content; the entry names the
/// person, and only one who edits the app reads it.
#[tokio::test]
async fn the_content_is_nowhere_and_the_entry_names_the_person() {
    let d = deliveries().await;
    let e = &d.e;
    let w = &e.w;
    e.listens("orders.created").await;
    let id = d.over(Way::Redeliver).await;
    let sub = subscription(&w.s, &w.m(), e.app).await;
    assert_eq!(sub.dead_reasons, [("app_error".to_owned(), 1)].into());
    let found = listed(&w.s, &w.m(), e.app, sub.id).await.unwrap();
    assert_eq!(found[0].event_id, id);
    assert_eq!(found[0].reason.as_deref(), Some("app_error"));
    assert_eq!(found[0].last_status, Some(500));
    let shown = serde_json::to_string(&(&sub, &found)).unwrap();

    assert_eq!(d.again(Way::Redeliver).await.unwrap(), ONE);
    assert_eq!(d.once(OK).await, id);
    assert_eq!(d.again(Way::Replay).await.unwrap(), ONE);
    let one = AppEventSelection {
        delivery_ids: Some(vec![found[0].id]),
        all: None,
    };
    // It is no dead letter now: the same answer as for any other ID, and no entry.
    let m = w.m();
    let none = w.s.apps.discard_app_events(&m, e.app, sub.id, one);
    assert_eq!(none.await.unwrap().count, 0);
    let entries: Vec<_> = [
        EventType::AppEventsRedelivered,
        EventType::AppEventsReplayed,
        EventType::AppEventsDiscarded,
    ]
    .into_iter()
    .flat_map(|t| w.entries(t))
    .collect();
    assert_eq!(entries.len(), 2);
    for entry in &entries {
        assert_eq!(entry.node_id, Some(e.app));
        assert_eq!(entry.actor, Actor::user(w.member));
        assert_eq!(entry.data["subscription_id"], json!(sub.id));
        assert_eq!(entry.data["count"], 1);
    }
    let logs = d.records(e.app).await;
    for text in [
        shown,
        format!("{entries:?}"),
        format!("{logs:?}"),
        format!("{:?}", d.records(e.shop).await),
    ] {
        assert!(!text.contains(MARKER), "{text}");
    }

    // The feed: the guest sees the app, and reads the entries only with `edit`.
    let read = async || {
        let c = w.g();
        let access = crate::journal::feed::ServicesAccess {
            services: &w.s,
            ctx: &c,
        };
        let query = crate::journal::feed::ChangesQuery {
            limit: Some(500),
            ..Default::default()
        };
        let feed = crate::journal::feed::list_changes(&*w.s.journal, &access, &c, query).await;
        let items = feed.unwrap().items;
        assert!(!items.is_empty());
        let ours = |e: &&crate::journal::JournalEntry| e.event.as_str().starts_with("app.events_");
        items.iter().filter(ours).count()
    };
    assert_eq!(read().await, 0);
    let to = Grantee::User { id: w.guest };
    w.s.sharing
        .add_grant(&w.o(), e.app, to, Role::Edit)
        .await
        .unwrap();
    assert_eq!(read().await, 2);
}
