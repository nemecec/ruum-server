//! Card R-6b2: the event subscriptions of an app follow its live version and its bindings
//! ([`crate::apps::events::subscriptions`]).

use super::*;
use crate::apps::deployments::node22::{Node22, Node22Settings};
use crate::apps::events::memory::MemoryEventStore;
use crate::apps::events::{
    CLAIM_LEASE, ClaimRound, EventLimits, EventSource, EventStore, NewEvent, Published as Accepted,
    SubscriptionsOf, WantedSubscription,
};
use crate::apps::provider::LifecycleHook;
use crate::apps::store::memory::MemoryAppStore;
use crate::apps::store::{AppStore, ReleaseKind, RollbackDetails, RollbackReason};
use crate::runtime::{MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage};
use std::sync::atomic::Ordering::SeqCst;

pub(super) const SHOP: &str = "runtime: static\napis:\n  orders:\n    visibility: internal\n    \
    protocol: events\n    spec: orders.yaml\n    scopes: [orders.read, orders.finance]\n    \
    topics:\n      orders.created: { scope: orders.read }\n      \
    orders.paid: { scope: orders.read }\n      orders.books: { scope: orders.finance }\n";

/// A subscription as the tests compare it: binding, topic, target, scopes.
type Sub = (String, String, NodeId, Vec<String>);

pub(super) struct Events {
    pub(super) w: World,
    pub(super) events: Arc<MemoryEventStore>,
    pub(super) store: Arc<MemoryAppStore>,
    pub(super) metering: crate::usage::UsageParts,
    pub(super) shop: NodeId,
    pub(super) app: NodeId,
}

/// A world with the switch of events on, a publisher that is live and an app that is not yet.
pub(super) async fn events_world() -> Events {
    let mut w = world().await;
    let events = Arc::new(MemoryEventStore::new(Some(w.journal.clone())));
    let store = Arc::new(MemoryAppStore::new(Some(w.journal.clone())));
    let (registry, usage) = (MemoryRegistry::new(), Arc::new(MemoryUsage::new()));
    let mut parts = crate::apps::AppParts::memory(Some(w.journal.clone()));
    parts.store = store.clone();
    parts.events = events.clone();
    parts.runtime = Arc::new(MemoryDriver::new(registry.clone(), usage.clone()));
    let metering = parts.metering.clone();
    crate::apps::install(&mut w.s, parts).unwrap();
    w.s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(registry, usage)),
        settings: Node22Settings {
            start_wait: Duration::from_secs(5),
            ..Node22Settings::default()
        },
        tokens: None,
    });
    w.s.apps.set_events_enabled(true);
    let shop = w.app_in(&w.m(), w.projects, "Shop").await;
    let app = w.app_in(&w.m(), w.projects, "Invoices").await;
    let e = Events {
        w,
        events,
        store,
        metering,
        shop,
        app,
    };
    e.live(shop, SHOP).await;
    e
}

pub(super) fn to_shop(shop: NodeId, scopes: &str) -> String {
    format!("  shop: {{ node: \"node:{shop}\", api: orders, scopes: [{scopes}] }}\n")
}

/// The `app.yaml` of a receiver with these bindings and entries of binding, topic and path.
pub(super) fn receiver(bindings: &str, subs: &[(&str, &str, &str)]) -> String {
    let subs: String = subs
        .iter()
        .map(|(b, t, p)| format!("    - {{ binding: {b}, topic: \"{t}\", path: {p} }}\n"))
        .collect();
    format!(
        "runtime: node22\nstart: node s.js\nbindings:\n{bindings}events:\n  subscribes:\n{subs}"
    )
}

impl Events {
    pub(super) async fn live(&self, app: NodeId, yaml: &str) -> Uuid {
        let (w, m) = (&self.w, self.w.m());
        let dep = w.ready(&m, app, yaml, w.projects).await;
        w.publish(&m, app, dep).await
    }

    /// The app with one topic of the shop.
    pub(super) async fn listens(&self, topic: &str) -> Uuid {
        let bindings = to_shop(self.shop, "orders.read");
        self.live(self.app, &receiver(&bindings, &[("shop", topic, "/hook")]))
            .await
    }

    async fn subs(&self) -> Vec<Sub> {
        let of = SubscriptionsOf::Receiver(self.app);
        let found = self.events.subscriptions(self.w.team.id, of).await.unwrap();
        let mut subs: Vec<Sub> = found
            .into_iter()
            .map(|(_, s)| match s.source {
                EventSource::App { app, scopes, .. } => (s.binding, s.topic, app, scopes),
                EventSource::Node(node) => (s.binding, s.topic, node, Vec::new()),
            })
            .collect();
        subs.sort();
        subs
    }

    async fn topics(&self) -> Vec<String> {
        self.subs().await.into_iter().map(|s| s.1).collect()
    }

    /// How many subscriptions get an event of `app` now.
    pub(super) async fn send(&self, app: NodeId, topic: &str) -> u32 {
        let e = NewEvent {
            tenant: self.w.team.id,
            app,
            id: Uuid::now_v7(),
            topic: topic.into(),
            scope: "orders.read".into(),
            on_behalf_of: None,
            trace: None,
            content: topic.into(),
            key_hash: None,
            content_hash: [1; 32],
        };
        let limits = EventLimits::of(crate::tenants::Plan::Team);
        match self.events.publish(&e, &limits).await.unwrap() {
            Accepted::Accepted { subscribers, .. } => subscribers,
            other => panic!("{other:?}"),
        }
    }

    /// The deliveries that may start now.
    async fn due(&self) -> usize {
        let round = ClaimRound {
            limit: 100,
            tenant_leases: 100,
            lease: CLAIM_LEASE,
            after: None,
        };
        self.events.claim(&round).await.unwrap().0.len()
    }

    pub(super) async fn binding_rows(&self) -> Vec<BindingRow> {
        self.w
            .rows(BindingQuery {
                principal: Some(self.app.0),
                active_only: true,
                ..Default::default()
            })
            .await
    }

    async fn refused(&self, yaml: &str) -> (u16, Option<String>, Value) {
        let w = &self.w;
        let e = w.deploy(&w.m(), self.app, yaml, w.projects).await;
        let (status, _, hint, details) = refusal(&e.unwrap_err());
        (status, hint, details)
    }
}

fn sub(topic: &str, shop: NodeId) -> Sub {
    let scopes = vec!["orders.read".to_owned()];
    ("shop".into(), topic.into(), shop, scopes)
}

#[tokio::test]
async fn a_release_that_changes_only_the_subscriptions_changes_the_rows() {
    let e = events_world().await;
    let (w, m) = (&e.w, e.w.m());
    let first = e.listens("orders.created").await;
    assert_eq!(e.subs().await, [sub("orders.created", e.shop)]);
    let rows = e.binding_rows().await;
    // A preview has none, and it changes nothing for the live app.
    let bindings = to_shop(e.shop, "orders.read")
        + &format!("  docs: {{ node: \"node:{}\", role: view }}\n", w.docs);
    let more = receiver(
        &bindings,
        &[
            ("shop", "orders.paid", "/hook"),
            ("docs", "node.created", "/files"),
        ],
    );
    let preview = w.ready(&m, e.app, &more, w.projects).await;
    assert_eq!(e.subs().await, [sub("orders.created", e.shop)]);
    e.listens("orders.paid").await;
    assert_eq!(e.subs().await, [sub("orders.paid", e.shop)]);
    assert_eq!(e.binding_rows().await, rows, "no binding changed");
    w.publish(&m, e.app, preview).await;
    let files = ("docs".into(), "node.created".into(), w.docs, Vec::new());
    assert_eq!(e.subs().await, [files, sub("orders.paid", e.shop)]);
    // Back to the first version by a person.
    w.publish(&m, e.app, first).await;
    assert_eq!(e.subs().await, [sub("orders.created", e.shop)]);
}

/// Only the path changes: the same subscription, and its waiting event goes on.
#[tokio::test]
async fn another_path_keeps_the_waiting_events() {
    let e = events_world().await;
    e.listens("orders.created").await;
    assert_eq!(e.send(e.shop, "orders.created").await, 1);
    let bindings = to_shop(e.shop, "orders.read");
    let yaml = receiver(&bindings, &[("shop", "orders.created", "/other")]);
    e.live(e.app, &yaml).await;
    assert_eq!(e.due().await, 1);
}

#[tokio::test]
async fn an_automatic_rollback_takes_the_subscriptions_back() {
    let e = events_world().await;
    let w = &e.w;
    // To a folder: the automatic rollback keeps no binding whose target the app itself cannot see.
    let bindings = format!("  docs: {{ node: \"node:{}\", role: view }}\n", w.docs);
    let yaml = |topic| receiver(&bindings, &[("docs", topic, "/hook")]);
    // Only a version that replaced another one is watched, and so proven.
    e.live(e.app, &yaml("node.moved")).await;
    let v1 = e.live(e.app, &yaml("node.created")).await;
    let passed =
        w.s.apps
            .store()
            .resolve_rollback_watch(
                w.team.id,
                v1,
                None,
                crate::apps::store::RollbackWatchState::Passed,
                crate::now(),
                Some(crate::apps::rollback::PASSED_CLEAN),
                None,
                None,
            )
            .await
            .unwrap();
    assert!(passed);
    let v2 = e.live(e.app, &yaml("node.trashed")).await;
    assert_eq!(e.topics().await, ["node.trashed"]);
    let store = w.s.apps.store();
    let row = store.get_app(w.team.id, e.app).await.unwrap().unwrap();
    let prev = store.get_deployment(w.team.id, e.app, v1).await;
    let prev = prev.unwrap().unwrap();
    let now = crate::now();
    let until = now + crate::apps::rollback::WATCH_LEASE;
    let watches = store.claim_rollback_watches(now, until, 10, 10).await;
    let watch = watches.unwrap().into_iter().find(|w| w.deployment_id == v2);
    let details = RollbackDetails {
        reason: RollbackReason::ErrorRate,
        error_rate_before: Some(0.0),
        error_rate_after: Some(0.5),
        claim: watch.unwrap().claim_token,
    };
    w.s.apps
        .go_live_as(
            &auto_ctx(w, e.app),
            &row,
            &prev,
            ReleaseKind::Rollback,
            prev.version_id,
            None,
            false,
            Some(details),
            0,
        )
        .await
        .unwrap();
    assert_eq!(e.topics().await, ["node.created"]);
    assert_eq!(e.binding_rows().await.len(), 1, "the binding stays");
}

/// A sync that fails after the release: its record brings it back, and without a record the round of
/// upkeep and a new publish of a person do, whether rows are missing, stale or too many.
#[tokio::test]
async fn a_failed_sync_is_repaired_by_the_next_round_and_by_a_new_publish() {
    for how in ["the record", "the round", "a publish"] {
        for before in [None, Some("orders.created"), Some("orders.*")] {
            let e = events_world().await;
            let (w, m) = (&e.w, e.w.m());
            if let Some(topic) = before {
                e.listens(topic).await;
            }
            let old = e.topics().await;
            e.events.fail_sets.store(1, SeqCst);
            let live = e.listens("orders.paid").await;
            assert_eq!(e.events.fail_sets.load(SeqCst), 0);
            assert_eq!(e.topics().await, old, "the fault did not hit");
            if how != "the record" {
                let runs = e.store.release_runs(10).await.unwrap();
                assert_eq!(runs.len(), 1, "the record stays after a failure");
                let fence = Some(runs[0].fence());
                e.store
                    .end_release_run(w.team.id, e.app, fence)
                    .await
                    .unwrap();
            }
            match how {
                "a publish" => assert_eq!(w.publish(&m, e.app, live).await, live),
                "the record" => {
                    w.s.apps.finish_cut_releases().await.unwrap();
                }
                _ => {
                    w.s.apps.repair_bindings_round().await.unwrap();
                }
            }
            assert_eq!(e.topics().await, ["orders.paid"], "{how}, {before:?}");
        }
    }
}

#[tokio::test]
async fn the_round_ends_what_no_version_asks_for() {
    let e = events_world().await;
    let tenant = e.w.team.id;
    let plain = "runtime: node22\nstart: node s.js\n";
    e.listens("orders.created").await;
    e.live(e.app, plain).await;
    let stale = WantedSubscription {
        binding: "shop".into(),
        topic: "orders.created".into(),
        source: EventSource::App {
            app: e.shop,
            api: "orders".into(),
            scopes: vec!["orders.read".into()],
        },
    };
    let plant = async || {
        let subs = [stale.clone()];
        let n = e.events.set_subscriptions(tenant, e.app, &subs).await;
        assert_eq!(n.unwrap(), 1);
    };
    plant().await;
    e.w.s.apps.repair_bindings_round().await.unwrap();
    assert_eq!(e.subs().await, []);
    // Also of an app in the trash whose hook did not come to it.
    e.listens("orders.created").await;
    e.w.s.nodes.trash(&e.w.m(), e.app, None).await.unwrap();
    plant().await;
    e.w.s.apps.repair_subscribed_apps(tenant).await.unwrap();
    assert_eq!(e.subs().await, []);
}

#[tokio::test]
async fn the_same_name_with_another_target_is_a_new_subscription() {
    let e = events_world().await;
    let w = &e.w;
    let other = w.app_in(&w.m(), w.projects, "Other shop").await;
    e.live(other, SHOP).await;
    e.listens("orders.created").await;
    assert_eq!(e.send(e.shop, "orders.created").await, 1);
    let bindings = to_shop(other, "orders.read");
    let yaml = receiver(&bindings, &[("shop", "orders.created", "/hook")]);
    e.live(e.app, &yaml).await;
    assert_eq!(e.subs().await, [sub("orders.created", other)]);
    assert_eq!(e.due().await, 0, "the event of the first target");
    assert_eq!(e.send(e.shop, "orders.created").await, 0);
    assert_eq!(e.send(other, "orders.created").await, 1);
    assert_eq!(e.due().await, 1);
}

#[tokio::test]
async fn trash_restore_and_publish_keep_what_waited_and_give_nothing_from_between() {
    let e = events_world().await;
    let (w, m) = (&e.w, e.w.m());
    let live = e.listens("orders.created").await;
    assert_eq!(e.send(e.shop, "orders.created").await, 1);
    w.s.nodes.trash(&m, e.app, None).await.unwrap();
    let hooks = w.s.apps.binding_hooks();
    hooks.app_trashed(w.team.id, e.app).await.unwrap();
    assert_eq!(e.subs().await, []);
    assert_eq!(e.due().await, 0);
    assert_eq!(e.send(e.shop, "orders.created").await, 0);
    w.s.nodes
        .restore(&m, e.app, Default::default())
        .await
        .unwrap();
    hooks.app_restored(w.team.id, e.app).await.unwrap();
    // Neither the restore nor the round gives a right back.
    w.s.apps.repair_bindings_round().await.unwrap();
    assert_eq!(e.send(e.shop, "orders.created").await, 0);
    w.publish(&m, e.app, live).await;
    assert_eq!(e.subs().await, [sub("orders.created", e.shop)]);
    assert_eq!(e.due().await, 1, "what waited, once");
}

/// A binding that ends takes its subscription with it, however it ends; also one that a sync wrote
/// again meanwhile.
#[tokio::test]
async fn a_binding_that_ends_takes_its_subscription() {
    let e = events_world().await;
    let w = &e.w;
    e.listens("orders.created").await;
    let app_ctx = app_ctx(w.team.id, e.app);
    let rows = e.binding_rows().await;
    // Before the binding: when its own end fails, the app gets less, never more.
    let gone = RevokeReason::TargetGone;
    e.store.fail_revokes(gone, 1);
    let failed = w.s.apps.ends().revoke(&app_ctx, &rows, gone).await;
    assert!(failed.is_err());
    assert_eq!(e.subs().await, []);
    assert_eq!(e.binding_rows().await, rows);
    let synced = w.s.apps.sync_event_subscriptions(w.team.id, e.app).await;
    assert!(synced.unwrap());
    // And after it: a sync wrote the subscription again in between.
    e.events.late_sync.store(true, SeqCst);
    let ended = w.s.apps.ends().revoke(&app_ctx, &rows, gone).await;
    assert_eq!(ended.unwrap().len(), 1);
    assert!(!e.events.late_sync.load(SeqCst));
    assert_eq!(e.subs().await, []);
    assert_eq!(e.send(e.shop, "orders.created").await, 0);
    // The version still asks for it; without the binding it gets nothing.
    let synced = w.s.apps.sync_event_subscriptions(w.team.id, e.app).await;
    assert!(!synced.unwrap());
    assert_eq!(e.subs().await, []);
}

/// A preview often gets no scope at all; the check looks at what the manifest asks for.
#[tokio::test]
async fn a_preview_with_capped_scopes_passes() {
    let e = events_world().await;
    let (w, m) = (&e.w, e.w.m());
    let bindings = to_shop(e.shop, "orders.read");
    let yaml = receiver(&bindings, &[("shop", "orders.*", "/hook")]);
    let dep = w.ready(&m, e.app, &yaml, w.projects).await;
    let of_preview = BindingQuery {
        principal: Some(dep),
        ..Default::default()
    };
    assert!(w.rows(of_preview).await.iter().all(|b| b.scopes.is_empty()));
    assert_eq!(e.subs().await, []);
    w.publish(&m, e.app, dep).await;
    assert_eq!(e.subs().await, [sub("orders.*", e.shop)]);
}

#[tokio::test]
async fn a_deploy_with_a_subscription_that_gives_nothing_is_refused() {
    let e = events_world().await;
    let docs = format!("  docs: {{ node: \"node:{}\", role: view }}\n", e.w.docs);
    let read = to_shop(e.shop, "orders.read") + &docs;
    let finance = to_shop(e.shop, "orders.finance");
    let topic = "/events/subscribes/0/topic";
    let binding = "/events/subscribes/0/binding";
    for (bindings, name, pattern, pointer, code) in [
        // Without the scope, in both forms, and a topic that nobody publishes.
        (
            &finance,
            "shop",
            "orders.created",
            topic,
            "topic_not_covered",
        ),
        (&read, "shop", "orders.books", topic, "topic_not_covered"),
        (
            &read,
            "shop",
            "orders.created.*",
            topic,
            "topic_not_covered",
        ),
        (&read, "shop", "orders.gone", topic, "topic_not_covered"),
        (&read, "shop", "node.created", topic, "topic_not_covered"),
        (&read, "docs", "orders.created", topic, "topic_unknown"),
        (&read, "docs", "node.*", topic, "topic_unknown"),
        (&read, "store", "orders.created", binding, "binding_unknown"),
    ] {
        let yaml = receiver(bindings, &[(name, pattern, "/hook")]);
        let (status, hint, details) = e.refused(&yaml).await;
        assert_eq!((status, hint.as_deref()), (422, Some(pointer)), "{yaml}");
        assert_eq!(details["code"], code);
    }
    // One pair twice, also with another path.
    let entry = |path| ("shop", "orders.created", path);
    let (status, hint, _) = e
        .refused(&receiver(&read, &[entry("/a"), entry("/b")]))
        .await;
    let second = Some("/events/subscribes/1/topic");
    assert_eq!((status, hint.as_deref()), (422, second));
    // The same with the scope passes.
    e.listens("orders.created").await;
}

/// A binding to an API without events.
#[tokio::test]
async fn a_subscription_needs_an_api_with_events() {
    let e = events_world().await;
    e.live(e.shop, API_MANIFEST).await;
    let bindings = to_shop(e.shop, "orders.read");
    let yaml = receiver(&bindings, &[("shop", "orders.created", "/hook")]);
    let (status, hint, details) = e.refused(&yaml).await;
    let pointer = Some("/events/subscribes/0/binding");
    assert_eq!((status, hint.as_deref()), (422, pointer));
    assert_eq!(details["code"], "binding_without_events");
}

#[tokio::test]
async fn a_topic_has_at_most_twenty_subscriptions() {
    let e = events_world().await;
    let other = |topic: &str| WantedSubscription {
        binding: "shop".into(),
        topic: topic.into(),
        source: EventSource::App {
            app: e.shop,
            api: "orders".into(),
            scopes: vec!["orders.read".into()],
        },
    };
    for i in 0..19 {
        let topic = ["orders.created", "orders.*"][i % 2];
        let app = NodeId::new();
        let subs = [other(topic)];
        let set = e.events.set_subscriptions(e.w.team.id, app, &subs).await;
        set.unwrap();
    }
    e.listens("orders.created").await;
    // The twentieth is its own: it may deploy again, but not listen twice.
    e.listens("orders.created").await;
    let bindings = to_shop(e.shop, "orders.read");
    let twice = [
        ("shop", "orders.created", "/hook"),
        ("shop", "orders.*", "/hook"),
    ];
    let (status, hint, details) = e.refused(&receiver(&bindings, &twice)).await;
    let want = (409, Some("too_many_subscriptions"));
    assert_eq!((status, hint.as_deref()), want, "{details}");
    e.listens("orders.paid").await;
}

/// The summary of a publish shows them; the other changes stay as they are.
#[tokio::test]
async fn the_summary_of_a_publish_shows_the_subscriptions() {
    let e = events_world().await;
    let (w, m) = (&e.w, e.w.m());
    e.listens("orders.created").await;
    let bindings = to_shop(e.shop, "orders.read");
    let next = [
        ("shop", "orders.created", "/new"),
        ("shop", "orders.paid", "/hook"),
    ];
    let yaml = receiver(&bindings, &next);
    let dep = w.ready(&m, e.app, &yaml, w.projects).await;
    let summary = w.s.apps.publish_changes(&m, e.app, dep, false).await;
    assert_eq!(
        summary.unwrap().changes["subscriptions_changed"],
        json!([
            { "binding": "shop", "topic": "orders.created",
              "from": { "path": "/hook" }, "to": { "path": "/new" } },
            { "binding": "shop", "topic": "orders.paid",
              "from": null, "to": { "path": "/hook" } },
        ])
    );
}

/// With the switch off everything answers as before the card.
#[tokio::test]
async fn without_the_switch_nothing_with_events_is_accepted() {
    let e = events_world().await;
    let w = &e.w;
    w.s.apps.set_events_enabled(false);
    let bindings = to_shop(e.shop, "orders.read");
    let yaml = receiver(&bindings, &[("shop", "orders.created", "/hook")]);
    let (status, hint, details) = e.refused(&yaml).await;
    assert_eq!((status, hint.as_deref()), (409, Some("runtime_not_ready")));
    assert_eq!(details["pointer"], "/events");
    let only_bound = format!("runtime: static\nbindings:\n{bindings}");
    let (status, hint, _) = e.refused(&only_bound).await;
    assert_eq!((status, hint.as_deref()), (409, Some("bindings_not_ready")));
}
