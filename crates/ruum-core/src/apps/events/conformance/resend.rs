//! Card R-6d1 on both stores: the lists, redelivery, replay and discard. What is asked again at the
//! delivery is tested with real bindings in `apps/bindings/tests/resend.rs`.

use super::super::resend::{
    Acted, Action, BindingStart, DeliveryRow, Letters, ListedState, MAX_LETTERS, MAX_REPLAY,
    RESEND_AGE, SubscriptionRow,
};
use super::*;
use crate::journal::EventType;

const MINUTE: Duration = Duration::from_secs(60);
const DEAD: Outcome = Outcome::SubscriptionEnded;

/// A subscription of `app` to the topics of `shop`, and who acts.
struct Listener<'a> {
    h: &'a Pair,
    t: TenantId,
    shop: NodeId,
    app: NodeId,
    id: Uuid,
    ctx: Context,
}

fn done(count: u32, more: bool) -> Acted {
    Acted::Done { count, more }
}

fn all() -> Action {
    Action::Redeliver(Letters::All)
}

fn named(ids: &[Uuid]) -> Action {
    Action::Redeliver(Letters::Ids(ids.to_vec()))
}

/// A replay of the last `by`.
fn last(by: Duration, dry_run: bool) -> Action {
    Action::Replay {
        from: crate::now() - by,
        to: crate::now() + MINUTE,
        dry_run,
    }
}

fn page(limit: u32) -> PageRequest {
    PageRequest {
        cursor: None,
        limit: Some(limit),
    }
}

impl<'a> Listener<'a> {
    async fn new(h: &'a Pair) -> Self {
        let (t, u) = h.tenant().await;
        let [shop, app] = h.apps(t, u).await;
        h.subscribe(t, shop, &[app], TOPIC).await;
        let ctx = Context {
            tenant: t,
            actor: By::user(u),
            scope: None,
            idempotency_key: None,
        };
        let mut me = Self {
            h,
            t,
            shop,
            app,
            id: Uuid::nil(),
            ctx,
        };
        me.id = me.subs().await[0].id;
        me
    }

    async fn subs(&self) -> Vec<SubscriptionRow> {
        let found = self.h.b.list_subscriptions(self.t, self.app, page(1000));
        found.await.unwrap().items
    }

    async fn sub(&self) -> SubscriptionRow {
        let found = self.subs().await;
        found.into_iter().find(|s| s.id == self.id).unwrap()
    }

    async fn list(&self, state: Option<ListedState>) -> Vec<DeliveryRow> {
        let found = self
            .h
            .b
            .list_deliveries(self.t, self.app, self.id, state, page(1000));
        found.await.unwrap().unwrap().items
    }

    async fn dead(&self) -> Vec<Uuid> {
        let dead = self.list(Some(ListedState::Dead)).await;
        dead.into_iter().map(|d| d.id).collect()
    }

    async fn publish(&self, n: usize) -> Vec<Uuid> {
        let mut ids = Vec::new();
        for _ in 0..n {
            let e = event(self.t, self.shop);
            assert_eq!(
                subscribers(self.h.a.publish(&e, &limits()).await.unwrap()),
                1
            );
            ids.push(e.id);
        }
        ids
    }

    /// Publishes `n` events whose deliveries end like this.
    async fn ended(&self, n: usize, outcome: Outcome) -> Vec<Uuid> {
        let ids = self.publish(n).await;
        for _ in 0..n {
            self.h.once(outcome).await;
        }
        ids
    }

    async fn act_with(&self, action: &Action, l: &EventLimits) -> Acted {
        let acted = self.h.a.act(&self.ctx, self.app, self.id, action, &[], l);
        let acted = acted.await.unwrap();
        self.h.seen(self.t).await;
        acted
    }

    async fn act(&self, action: &Action) -> Acted {
        self.act_with(action, &limits()).await
    }

    /// Takes the next delivery and ends it as delivered: the event, and whether it is a replay.
    async fn next(&self) -> Option<(Uuid, bool, u32)> {
        let c = self.h.claim(4).await.pop()?;
        let Some(Item::Event(e)) = self.h.a.start(&c.lease, LONG).await.unwrap() else {
            panic!("no event");
        };
        assert_eq!(e.content, event(self.t, self.shop).content);
        let done = self.h.b.done(&c.lease, Outcome::Delivered).await;
        done.unwrap().unwrap();
        Some((e.id, c.replay, c.attempts))
    }

    /// The type and the data of the entries that the actions wrote, each by the person on the app.
    async fn entries(&self) -> Vec<(EventType, serde_json::Value)> {
        let entries = self.h.journal(self.t).await.into_iter();
        entries
            .filter(|e| e.0.as_str().starts_with("app.events_"))
            .map(|(event, data, node, person)| {
                assert_eq!((node, person), (Some(self.app), self.person().0));
                (event, data)
            })
            .collect()
    }
}

/// What the lists show, and to whom: nothing of another app or tenant, no dropped delivery.
pub(super) async fn lists(h: &Pair) {
    let l = Listener::new(h).await;
    let s = l.sub().await;
    assert_eq!(s.wanted, wanted("shop", TOPIC, l.shop, &[SCOPE]));
    assert!(!s.paused && s.ended_at.is_none() && s.dead.is_empty() && s.oldest_waiting.is_none());
    assert!(s.created_at <= s.active_since + Duration::from_secs(1));

    // The four kinds of dead letters that have no record in the log of the app are counted here.
    let small = EventLimits {
        waiting: 1,
        ..limits()
    };
    l.publish(1).await;
    let full = event(l.t, l.shop);
    subscribers(h.a.publish(&full, &small).await.unwrap());
    h.once(DEAD).await;
    l.publish(1).await;
    h.age(DAY * 7 + MINUTE).await;
    h.a.clean(l.t, BATCH).await.unwrap();
    l.publish(1).await;
    for _ in 0..MAX_ATTEMPTS {
        let c = h.claim(4).await.remove(0);
        h.a.start(&c.lease, LONG).await.unwrap().unwrap();
        h.age(LONG + MINUTE).await;
        assert!(h.claim(4).await.is_empty(), "the lease ran out");
        h.age(DAY).await;
    }
    let dead: Vec<(String, u32)> = l.sub().await.dead.into_iter().collect();
    let kinds = [
        "backlog_full",
        "expired",
        "lease_ran_out",
        "subscription_ended",
    ];
    assert_eq!(dead, kinds.map(|k| (k.to_owned(), 1)));
    let letters = l.list(Some(ListedState::Dead)).await;
    let full_one = letters.iter().find(|d| d.event == full.id).unwrap();
    assert_eq!(full_one.reason.as_deref(), Some("backlog_full"));
    assert!(full_one.finished_at.is_some() && full_one.next_try.is_none());

    l.ended(1, Outcome::Delivered).await;
    l.ended(1, Outcome::NotVisible).await;
    l.ended(1, Outcome::BeforeBinding).await;
    l.publish(2).await;
    h.once(failed("status")).await;
    let s = l.sub().await;
    assert_eq!((s.waiting, s.dead.values().sum::<u32>()), (2, 4));
    let rows = l.list(None).await;
    assert_eq!(rows.len(), 7, "a dropped one is not shown");
    assert!(rows.is_sorted_by(|a, b| a.id > b.id), "the newest first");
    let of = |s| {
        rows.iter()
            .filter(move |d| ListedState::of(d.state) == Some(s))
    };
    for (state, n) in [
        (ListedState::Waiting, 2),
        (ListedState::Delivering, 0),
        (ListedState::Delivered, 1),
        (ListedState::Dead, 4),
    ] {
        assert_eq!(of(state).count(), n, "{state:?}");
        assert_eq!(l.list(Some(state)).await.len(), n, "{state:?}");
    }
    let tried = of(ListedState::Waiting).find(|d| d.attempts == 1).unwrap();
    assert_eq!(tried.reason.as_deref(), Some("status"));
    assert_eq!(tried.last_status, Some(500));
    assert!(tried.next_try > tried.last_try && tried.last_try.is_some());
    assert!(s.oldest_waiting <= Some(crate::now()) && s.oldest_waiting.is_some());
    h.claim(4).await.remove(0);
    assert_eq!(l.list(Some(ListedState::Delivering)).await.len(), 1);

    // In pages, each row once.
    let (mut seen, mut cursor) = (Vec::new(), None);
    loop {
        let request = PageRequest {
            cursor,
            limit: Some(3),
        };
        let p = h.a.list_deliveries(l.t, l.app, l.id, None, request);
        let p = p.await.unwrap().unwrap();
        assert!(p.items.len() <= 3);
        seen.extend(p.items.into_iter().map(|d| d.id));
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, rows.iter().map(|d| d.id).collect::<Vec<_>>());

    // The active ones first, also over pages.
    let more = ["a", "b", "c"].map(|b| wanted(b, TOPIC, l.shop, &[SCOPE]));
    h.a.set_subscriptions(l.t, l.app, &more).await.unwrap();
    let (mut seen, mut cursor) = (Vec::new(), None);
    loop {
        let request = PageRequest {
            cursor,
            limit: Some(1),
        };
        let p = h.a.list_subscriptions(l.t, l.app, request).await.unwrap();
        seen.extend(p.items.into_iter().map(|s| s.ended_at.is_some()));
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, [false, false, false, true]);
    assert!(
        l.list(Some(ListedState::Waiting))
            .await
            .iter()
            .all(|d| d.next_try.is_none()),
        "nothing comes of an ended one"
    );

    // Another app, the publisher too, and another tenant.
    let (other, u) = h.tenant().await;
    let [foreign] = h.apps(other, u).await;
    for (t, app) in [(l.t, l.shop), (other, l.app), (other, foreign)] {
        let subs = h.a.list_subscriptions(t, app, page(9)).await.unwrap();
        assert!(subs.items.is_empty());
        let none = h.a.list_deliveries(t, app, l.id, None, page(9)).await;
        assert!(none.unwrap().is_none());
        let ctx = Context {
            tenant: t,
            ..l.ctx.clone()
        };
        for action in [
            all(),
            last(DAY, false),
            last(DAY, true),
            Action::Discard(Letters::All),
        ] {
            let acted = h.a.act(&ctx, app, l.id, &action, &[], &limits()).await;
            assert_eq!(acted.unwrap(), Acted::NoSubscription, "{action:?}");
        }
    }
    assert_eq!(l.entries().await, []);
}

/// A dead letter waits again with the same event and new tries; every other ID changes nothing, with the
/// same answer.
pub(super) async fn redelivery(h: &Pair) {
    let l = Listener::new(h).await;
    let events = l.ended(3, DEAD).await;
    let sent = l.ended(1, Outcome::Delivered).await;
    let letters = l.list(Some(ListedState::Dead)).await;
    let of = |event| letters.iter().find(|d| d.event == event).unwrap().id;
    let delivered = l.list(Some(ListedState::Delivered)).await[0].id;

    // A dead letter of another subscription of the same app, and one of another app.
    let [other] = h.apps(l.t, l.person()).await;
    let two = [
        wanted("shop", TOPIC, l.shop, &[SCOPE]),
        wanted("more", "orders.paid", l.shop, &[SCOPE]),
    ];
    h.a.set_subscriptions(l.t, l.app, &two).await.unwrap();
    h.subscribe(l.t, l.shop, &[other], "orders.paid").await;
    let e = NewEvent {
        topic: "orders.paid".into(),
        ..event(l.t, l.shop)
    };
    assert_eq!(subscribers(h.a.publish(&e, &limits()).await.unwrap()), 2);
    for c in h.claim(4).await {
        h.a.done(&c.lease, DEAD).await.unwrap().unwrap();
    }
    let mut foreign = Vec::new();
    for app in [l.app, other] {
        let subs = h.a.list_subscriptions(l.t, app, page(9)).await.unwrap();
        for s in subs.items.iter().filter(|s| s.id != l.id) {
            let rows = h.a.list_deliveries(l.t, app, s.id, None, page(9)).await;
            foreign.extend(rows.unwrap().unwrap().items.into_iter().map(|d| d.id));
        }
    }
    assert_eq!(foreign.len(), 2);
    let before = h.seen(l.t).await;
    for unfit in [Uuid::now_v7(), delivered, foreign[0], foreign[1]] {
        assert_eq!(l.act(&named(&[unfit])).await, done(0, false));
        let gone = Action::Discard(Letters::Ids(vec![unfit]));
        assert_eq!(l.act(&gone).await, done(0, false));
    }
    assert_eq!(h.seen(l.t).await, before);
    assert_eq!(l.entries().await, [], "what changed nothing writes nothing");

    // Only the fit one of a mixed list.
    let mixed = [foreign[0], of(events[1]), Uuid::now_v7(), delivered];
    assert_eq!(l.act(&named(&mixed)).await, done(1, false));
    let waits = l.list(Some(ListedState::Waiting)).await;
    let d = &waits[0];
    assert_eq!(
        (waits.len(), d.id, d.event, d.attempts, d.replay),
        (1, of(events[1]), events[1], 0, false)
    );
    assert!(d.reason.is_none() && d.finished_at.is_none() && d.last_status.is_none());
    assert_eq!(l.act(&named(&[d.id])).await, done(0, false), "only once");
    assert_eq!(l.next().await, Some((events[1], false, 0)));
    // The rest, in the order of the events.
    assert_eq!(l.act(&all()).await, done(2, false));
    assert_eq!(l.next().await, Some((events[0], false, 0)));
    assert_eq!(l.next().await, Some((events[2], false, 0)));
    assert_eq!(l.next().await, None);
    assert_eq!(l.act(&all()).await, done(0, false));
    let data = |n| serde_json::json!({ "subscription_id": l.id, "count": n });
    let redelivered = EventType::AppEventsRedelivered;
    assert_eq!(
        l.entries().await,
        [(redelivered, data(1)), (redelivered, data(2))]
    );
    assert!(!sent.is_empty());

    // It waits anew: 7 days from now, also for an event that waited before.
    let old = l.ended(1, DEAD).await;
    h.age(DAY * 8).await;
    assert_eq!(l.act(&all()).await, done(1, false));
    h.age(DAY * 7 - MINUTE).await;
    h.a.clean(l.t, BATCH).await.unwrap();
    assert_eq!(l.sub().await.waiting, 1);
    assert_eq!(l.next().await, Some((old[0], false, 0)));
}

/// What can not be sent again: an event from before `active_since`, of a lost scope, or too old; and
/// nothing of a subscription that ended.
pub(super) async fn redelivery_has_bounds(h: &Pair) {
    let l = Listener::new(h).await;
    l.ended(1, DEAD).await;
    let id = l.dead().await;
    let first = wanted("shop", TOPIC, l.shop, &[SCOPE]);
    h.a.set_subscriptions(l.t, l.app, &[]).await.unwrap();
    for action in [all(), named(&id), last(DAY, false), last(DAY, true)] {
        assert_eq!(l.act(&action).await, Acted::Ended, "{action:?}");
    }
    // It comes back with the same ID and starts from now.
    h.a.set_subscriptions(l.t, l.app, std::slice::from_ref(&first))
        .await
        .unwrap();
    assert!(l.sub().await.ended_at.is_none());
    assert_eq!(l.act(&named(&id)).await, done(0, false));
    assert_eq!(l.act(&all()).await, done(0, false));
    let gone = Action::Discard(Letters::All);
    assert_eq!(l.act(&gone).await, done(1, false));

    // The binding lost the scope of the event.
    l.ended(1, DEAD).await;
    let other = [wanted("shop", TOPIC, l.shop, &["orders.finance"])];
    h.a.set_subscriptions(l.t, l.app, &other).await.unwrap();
    assert_eq!(l.act(&all()).await, done(0, false));
    h.a.set_subscriptions(l.t, l.app, &[first]).await.unwrap();

    // A letter is kept 14 days, and sent again while its event is at most 21 days old.
    assert_eq!(l.act(&all()).await, done(1, false));
    h.age(DAY * 7 + MINUTE).await;
    h.a.clean(l.t, BATCH).await.unwrap();
    assert_eq!(l.act(&all()).await, done(1, false), "it expired");
    h.age(DAY * 7 + MINUTE).await;
    h.a.clean(l.t, BATCH).await.unwrap();
    assert_eq!(l.act(&all()).await, done(1, false), "14 days old");
    h.age(DAY * 7 + MINUTE).await;
    h.a.clean(l.t, BATCH).await.unwrap();
    assert!(DAY * 21 == RESEND_AGE);
    let dead = l.dead().await;
    assert_eq!(dead.len(), 1, "it is still listed");
    assert_eq!(l.act(&all()).await, done(0, false), "too old");
    assert_eq!(l.act(&named(&dead)).await, done(0, false));
}

/// What was published before the present row of the binding is left out and not counted: the delivery would
/// drop it. Its dead letter stays, and can be deleted.
pub(super) async fn the_binding_bounds_what_is_sent_again(h: &Pair) {
    for (action, outcome) in [(all(), DEAD), (last(DAY, false), Outcome::Delivered)] {
        let l = Listener::new(h).await;
        l.ended(1, outcome).await;
        h.age(MINUTE).await;
        let new = l.ended(1, outcome).await[0];
        let rows = l.list(None).await;
        let at = rows.iter().find(|d| d.event == new).unwrap().published_at;
        let start = |name: &str, at| BindingStart {
            binding: HeldBinding {
                name: name.into(),
                source: wanted(name, TOPIC, l.shop, &[SCOPE]).source,
            },
            at,
        };
        let act = async |action: &Action, starts: &[BindingStart]| {
            let limits = limits();
            let acted = h.a.act(&l.ctx, l.app, l.id, action, starts, &limits);
            acted.await.unwrap()
        };
        let before = h.seen(l.t).await;
        let after = [start("shop", at + Duration::from_secs(1))];
        let old = rows.iter().find(|d| d.event != new).unwrap().id;
        for action in [&action, &named(&[old]), &last(DAY, true)] {
            assert_eq!(act(action, &after).await, done(0, false), "{action:?}");
        }
        assert_eq!(h.seen(l.t).await, before, "nothing changed");
        assert_eq!(l.entries().await, []);
        // Another binding says nothing of this one; an event of the same moment is not older.
        let starts = [start("more", at + MINUTE), start("shop", at)];
        assert_eq!(act(&action, &starts).await, done(1, false));
        assert_eq!(l.next().await.map(|n| n.0), Some(new));
        if outcome == DEAD {
            assert_eq!(l.dead().await, [old], "it is still listed");
            let gone = Action::Discard(Letters::All);
            assert_eq!(act(&gone, &after).await, done(1, false));
        }
    }
}

/// Redelivery counts in the same queue as new events, and in a rate of its own.
pub(super) async fn redelivery_has_a_budget_of_its_own(h: &Pair) {
    let l = Listener::new(h).await;
    l.ended(4, DEAD).await;
    let ids = l.dead().await;
    h.age(MINUTE).await;
    let small = EventLimits {
        waiting: 3,
        ..limits()
    };
    // Named ones go together or not at all; of all, as many as fit.
    assert_eq!(l.act_with(&named(&ids), &small).await, Acted::BacklogFull);
    assert_eq!(l.sub().await.waiting, 0);
    assert_eq!(l.act_with(&all(), &small).await, done(3, true));
    assert_eq!(l.act_with(&all(), &small).await, Acted::BacklogFull);
    assert_eq!(l.sub().await.waiting, 3);
    // Three calls and three events.
    let slow = EventLimits {
        app_rate: 1,
        tenant_rate: 1,
        resend_rate: 3 * RESEND_LOOK + 3,
        ..limits()
    };
    let Acted::RateLimited(wait) = l.act_with(&all(), &slow).await else {
        panic!("three came in this window");
    };
    assert!(wait > Duration::ZERO && wait <= RATE_WINDOW);
    let unfit = l.act_with(&named(&[Uuid::now_v7()]), &slow).await;
    assert!(matches!(unfit, Acted::RateLimited(_)), "{unfit:?}");
    // Nothing of it counts as a new event.
    h.age(RATE_WINDOW / 2).await;
    let p = h.a.publish(&event(l.t, l.app), &slow).await.unwrap();
    assert_eq!(subscribers(p), 0);
    h.age(RATE_WINDOW / 2).await;
    assert_eq!(l.act_with(&all(), &slow).await, done(1, false));
    let counts: Vec<_> = l
        .entries()
        .await
        .iter()
        .map(|e| e.1["count"].clone())
        .collect();
    assert_eq!(counts, [3, 1], "a refused one writes nothing");
}

/// A replay sends what was delivered again: the same event, marked, after what waits.
pub(super) async fn replays(h: &Pair) {
    let l = Listener::new(h).await;
    let sent = l.ended(3, Outcome::Delivered).await;
    l.ended(1, DEAD).await;
    l.ended(1, Outcome::NotVisible).await;
    let waits = l.publish(1).await[0];
    let before = h.seen(l.t).await;
    assert_eq!(l.act(&last(DAY, true)).await, done(3, false));
    assert_eq!(h.seen(l.t).await, before);
    assert_eq!(l.entries().await, [], "a count changes nothing");

    let action = last(DAY, false);
    assert_eq!(l.act(&action).await, done(3, false));
    assert_eq!(l.act(&action).await, done(0, false), "they wait already");
    let Action::Replay { from, to, .. } = action else {
        unreachable!()
    };
    let entries = l.entries().await;
    assert_eq!(entries.len(), 1);
    let (kind, data) = &entries[0];
    assert_eq!(*kind, EventType::AppEventsReplayed);
    assert_eq!(
        (&data["count"], &data["subscription_id"]),
        (&3.into(), &serde_json::json!(l.id))
    );
    for (key, at) in [("from", from), ("to", to)] {
        let format = &time::format_description::well_known::Rfc3339;
        let got = OffsetDateTime::parse(data[key].as_str().unwrap(), format).unwrap();
        assert_eq!(got, at);
    }
    let s = l.sub().await;
    assert_eq!(s.waiting, 4);
    assert_eq!(l.next().await, Some((waits, false, 0)), "what waits first");
    for event in &sent {
        assert_eq!(l.next().await, Some((*event, true, 0)));
    }
    assert_eq!(l.next().await, None);
    // Twice delivered is still one event.
    assert_eq!(l.act(&last(DAY, true)).await, done(4, false));

    // Only the range.
    h.age(DAY).await;
    let newer = l.ended(1, Outcome::Delivered).await;
    assert_eq!(l.act(&last(MINUTE * 5, false)).await, done(1, false));
    assert_eq!(l.next().await, Some((newer[0], true, 0)));
    // Never more than seven days back, whatever the range and also before the clean-up.
    h.age(DAY * 6 + MINUTE * 2).await;
    assert_eq!(l.act(&last(DAY * 400, true)).await, done(1, false));
}

/// A replay never goes before `active_since`, and gives nothing of a scope that the binding lost.
pub(super) async fn a_replay_starts_with_the_subscription(h: &Pair) {
    let l = Listener::new(h).await;
    l.ended(2, Outcome::Delivered).await;
    let first = [wanted("shop", TOPIC, l.shop, &[SCOPE])];
    h.a.set_subscriptions(l.t, l.app, &[]).await.unwrap();
    h.a.set_subscriptions(l.t, l.app, &first).await.unwrap();
    for dry_run in [true, false] {
        assert_eq!(l.act(&last(DAY, dry_run)).await, done(0, false));
    }
    let new = l.ended(1, Outcome::Delivered).await;
    let other = [wanted("shop", TOPIC, l.shop, &["orders.finance"])];
    h.a.set_subscriptions(l.t, l.app, &other).await.unwrap();
    assert_eq!(l.act(&last(DAY, false)).await, done(0, false));
    h.a.set_subscriptions(l.t, l.app, &first).await.unwrap();
    assert_eq!(l.act(&last(DAY, false)).await, done(1, false));
    assert_eq!(l.next().await, Some((new[0], true, 0)));
    assert_eq!(l.next().await, None);
}

/// A replay counts in the same room and queue as new events, and in a rate of its own; a refused one changes
/// nothing.
pub(super) async fn a_replay_has_a_budget_of_its_own(h: &Pair) {
    let l = Listener::new(h).await;
    // An older event gives room: 1052 bytes. The replay needs 1536.
    l.ended(1, Outcome::Delivered).await;
    h.age(DAY).await;
    let sent = l.ended(3, Outcome::Delivered).await;
    let before = h.seen(l.t).await;
    let cap = |bytes| EventLimits {
        tenant_bytes: bytes,
        ..limits()
    };
    let replay = last(MINUTE * 5, false);
    let small = EventLimits {
        waiting: 2,
        ..limits()
    };
    assert_eq!(l.act_with(&replay, &small).await, Acted::BacklogFull);
    assert_eq!(
        l.act_with(&replay, &cap(before.stored)).await,
        Acted::StorageFull
    );
    assert_eq!(h.seen(l.t).await, before);
    assert_eq!(l.entries().await, []);
    // The replayed events themselves are never removed for room.
    let enough = cap(before.stored + 1000);
    assert_eq!(l.act_with(&replay, &enough).await, done(3, false));
    let seen = h.seen(l.t).await;
    assert!(seen.stored <= before.stored + 1000);
    assert_eq!((seen.events, seen.count(DeliveryState::Waiting)), (3, 3));
    for event in sent {
        assert_eq!(l.next().await, Some((event, true, 0)));
    }
    // Three calls and three events.
    let slow = EventLimits {
        resend_rate: 3 * RESEND_LOOK + 3,
        ..limits()
    };
    let limited = l.act_with(&replay, &slow).await;
    assert!(matches!(limited, Acted::RateLimited(_)), "{limited:?}");
}

/// The people of one app use up its budget: new events of the space and another app go on.
pub(super) async fn one_app_does_not_use_up_the_space(h: &Pair) {
    let one = Listener::new(h).await;
    let [other] = h.apps(one.t, one.person()).await;
    h.subscribe(one.t, one.shop, &[other], TOPIC).await;
    let mut two = Listener {
        h,
        t: one.t,
        shop: one.shop,
        app: other,
        id: Uuid::nil(),
        ctx: one.ctx.clone(),
    };
    two.id = two.subs().await[0].id;
    h.a.publish(&event(one.t, one.shop), &limits())
        .await
        .unwrap();
    for c in h.claim(4).await {
        h.a.done(&c.lease, Outcome::Delivered).await.unwrap();
    }
    h.age(MINUTE).await;
    let tight = EventLimits {
        app_rate: 1,
        tenant_rate: 1,
        resend_rate: RESEND_LOOK + 1,
        ..limits()
    };
    let replay = last(MINUTE * 5, false);
    // The other app has a window of its own already, with room for one more call.
    let count = last(MINUTE * 5, true);
    assert_eq!(two.act_with(&count, &tight).await, done(1, false));
    assert_eq!(one.act_with(&replay, &tight).await, done(1, false));
    let again = one.act_with(&replay, &tight).await;
    assert!(matches!(again, Acted::RateLimited(_)), "{again:?}");
    assert_eq!(two.act_with(&replay, &tight).await, done(1, false));
    let p = h.a.publish(&event(one.t, one.shop), &tight).await.unwrap();
    assert_eq!(subscribers(p), 2, "the rate of new events is untouched");
    let p = h.a.publish(&event(one.t, one.shop), &tight).await.unwrap();
    assert!(matches!(p, Published::RateLimited(_)), "{p:?}");
}

/// A call that changes nothing counts too: a dry run, one that finds nothing, and one for a subscription that
/// ended. A discard is free, and the subscription of another app counts for nobody.
pub(super) async fn a_look_counts(h: &Pair) {
    let l = Listener::new(h).await;
    l.ended(1, Outcome::Delivered).await;
    let two = EventLimits {
        resend_rate: 2 * RESEND_LOOK,
        ..limits()
    };
    let limited =
        async |action: &Action| matches!(l.act_with(action, &two).await, Acted::RateLimited(_));
    for action in [last(DAY, true), all(), last(DAY, false)] {
        h.age(RATE_WINDOW).await;
        // The third finds nothing: its event waits already, or it finds no dead letter.
        assert!(!limited(&action).await, "{action:?}");
        assert!(!limited(&last(DAY, true)).await);
        assert!(limited(&action).await, "{action:?}");
        assert!(limited(&last(DAY, true)).await);
        assert_eq!(
            l.act_with(&Action::Discard(Letters::All), &two).await,
            done(0, false)
        );
    }
    h.age(RATE_WINDOW).await;
    let foreign = Listener {
        app: l.shop,
        ctx: l.ctx.clone(),
        ..l
    };
    for _ in 0..3 {
        let none = foreign.act_with(&all(), &two).await;
        assert_eq!(none, Acted::NoSubscription);
    }
    h.a.set_subscriptions(l.t, l.app, &[]).await.unwrap();
    for _ in 0..2 {
        assert_eq!(l.act_with(&all(), &two).await, Acted::Ended);
    }
    assert!(limited(&all()).await);
}

/// Dead letters go for good, also those of a subscription that ended; nothing else does.
pub(super) async fn discards(h: &Pair) {
    let l = Listener::new(h).await;
    l.ended(3, DEAD).await;
    l.ended(1, Outcome::Delivered).await;
    l.publish(1).await;
    let ids = l.dead().await;
    let some = Action::Discard(Letters::Ids(ids[..1].to_vec()));
    assert_eq!(l.act(&some).await, done(1, false));
    assert_eq!(l.act(&some).await, done(0, false));
    h.a.set_subscriptions(l.t, l.app, &[]).await.unwrap();
    let rest = Action::Discard(Letters::All);
    assert_eq!(l.act(&rest).await, done(2, false));
    let seen = h.seen(l.t).await;
    assert_eq!(seen.deliveries.len(), 2);
    assert_eq!(seen.count(DeliveryState::Dead), 0);
    let data = |n| serde_json::json!({ "subscription_id": l.id, "count": n });
    let discarded = EventType::AppEventsDiscarded;
    assert_eq!(
        l.entries().await,
        [(discarded, data(1)), (discarded, data(2))]
    );
}

/// One call takes at most 1,000 dead letters and 10,000 events.
pub(super) async fn one_call_has_a_bound(h: &Pair) {
    let l = Listener::new(h).await;
    let none = EventLimits {
        waiting: 0,
        ..limits()
    };
    let (t, shop) = (l.t, l.shop);
    let n = MAX_LETTERS + 2;
    let (accepted, _) = publish_many(h, 6, n / 6, &none, move |_| event(t, shop)).await;
    assert_eq!(accepted, n);
    let most = MAX_LETTERS as u32;
    assert_eq!(l.act(&all()).await, done(most, true));
    assert_eq!(l.act(&all()).await, done(2, false));
    assert_eq!(l.sub().await.waiting, most + 2);
    let (accepted, _) = publish_many(h, 6, n / 6, &none, move |_| event(t, shop)).await;
    assert_eq!(accepted, n);
    let gone = Action::Discard(Letters::All);
    assert_eq!(l.act(&gone).await, done(most, true));
    assert_eq!(l.act(&gone).await, done(2, false));
}

impl Listener<'_> {
    fn person(&self) -> UserId {
        UserId(self.ctx.actor.actor.id.0)
    }
}

// ------------------------------------------------------------------------------- only Postgres

/// The same rows `n` times: events that were delivered to the subscription.
async fn delivered(pool: &sqlx::PgPool, l: &Listener<'_>, n: i32) {
    let mut tx = system(pool).await;
    sqlx::query(
        "with e as (insert into app_events (tenant_id, id, source_app_id, topic, scope, content, bytes, \
                 content_hash, subscribers, open, published_at) \
             select $1, gen_random_uuid(), $2, $3, $4, decode(repeat('07', 28), 'hex'), 28, \
                 decode(repeat('01', 32), 'hex'), 1, 0, clock_timestamp() \
             from generate_series(1, $5) returning id), \
         d as (insert into app_event_deliveries (tenant_id, id, subscription_id, event_id, state, \
                 next_try, queued_at, finished_at) \
             select $1, gen_random_uuid(), $6, e.id, 'delivered', now(), now(), now() from e) \
         update app_event_usage set stored_bytes = stored_bytes + 1052 * $5 where tenant_id = $1",
    )
    .bind(l.t)
    .bind(l.shop)
    .bind(TOPIC)
    .bind(SCOPE)
    .bind(n)
    .bind(l.id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// The largest replay goes in one call, also when its rows need the room of thousands of old events; one
/// more event is too many.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_the_largest_replay(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let more = Listener::new(&h).await;
    more.ended(1, Outcome::Delivered).await;
    delivered(&pool, &more, MAX_REPLAY as i32).await;
    for dry_run in [true, false] {
        let acted = more.act(&last(DAY, dry_run)).await;
        assert_eq!(acted, Acted::TooMany);
    }
    assert_eq!(more.sub().await.waiting, 0);

    let l = Listener::new(&h).await;
    l.ended(1, Outcome::Delivered).await;
    h.age(DAY * 2).await;
    delivered(&pool, &l, 6000).await;
    h.age(DAY * 2).await;
    delivered(&pool, &l, MAX_REPLAY as i32).await;
    let stored = h.seen(l.t).await.stored;
    let cap = EventLimits {
        tenant_bytes: stored,
        ..limits()
    };
    let began = std::time::Instant::now();
    assert_eq!(
        l.act_with(&last(DAY, false), &cap).await,
        done(MAX_REPLAY as u32, false)
    );
    eprintln!(
        "a replay of 10,000 that makes room took {:?}",
        began.elapsed()
    );
    let seen = h.seen(l.t).await;
    assert!(seen.stored <= stored);
    assert_eq!(seen.count(DeliveryState::Waiting), MAX_REPLAY);
    // In the same minute, with the real rates: a new event is accepted, and no second replay.
    let real = EventLimits::of(Plan::Team);
    let p = h.a.publish(&event(l.t, l.shop), &real).await.unwrap();
    assert!(matches!(p, Published::Accepted { .. }), "{p:?}");
    let again = l.act_with(&last(DAY, true), &real).await;
    assert!(matches!(again, Acted::RateLimited(_)), "{again:?}");
}

/// Waits until an action wants the usage row that a test holds.
async fn waits_for_usage(pool: &sqlx::PgPool, action: &tokio::task::JoinHandle<Acted>) {
    let end = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let waits: bool = sqlx::query_scalar(
            "select exists (select 1 from pg_stat_activity where datname = current_database() \
                 and wait_event_type = 'Lock' and query like 'insert into app_event_usage%')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        assert!(!action.is_finished(), "it did not wait for the usage row");
        assert!(std::time::Instant::now() < end, "it never came to the row");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A call that sends and deletes nothing never waits for the usage row, so it never holds up a publish.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_only_a_call_that_changes_something_takes_the_usage_row(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let l = Listener::new(&h).await;
    l.ended(1, Outcome::Delivered).await;
    let large = Listener::new(&h).await;
    large.ended(1, Outcome::Delivered).await;
    delivered(&pool, &large, MAX_REPLAY as i32).await;
    let dead = Listener::new(&h).await;
    dead.ended(2, DEAD).await;
    let full = EventLimits {
        waiting: 0,
        ..limits()
    };
    let spent = EventLimits {
        resend_rate: 0,
        ..limits()
    };
    let mut held = system(&pool).await;
    sqlx::query("select 1 from app_event_usage for update")
        .execute(&mut *held)
        .await
        .unwrap();
    let act = async |l: &Listener<'_>, action: Action, limits: &EventLimits| {
        h.a.act(&l.ctx, l.app, l.id, &action, &[], limits).await
    };
    let none = || Action::Discard(Letters::All);
    let old = Action::Replay {
        from: crate::now() - DAY * 2,
        to: crate::now() - DAY,
        dry_run: false,
    };
    for (who, action, limits, want) in [
        (&large, last(DAY, false), &limits(), Acted::TooMany),
        (&l, old, &limits(), done(0, false)),
        (&l, all(), &limits(), done(0, false)),
        (&l, none(), &limits(), done(0, false)),
        (&l, last(DAY, false), &full, Acted::BacklogFull),
        (&dead, all(), &full, Acted::BacklogFull),
    ] {
        let acted = act(who, action.clone(), limits).await;
        assert_eq!(acted.unwrap(), want, "{action:?}");
    }
    for action in [last(DAY, false), all()] {
        let acted = act(&l, action, &spent).await.unwrap();
        assert!(matches!(acted, Acted::RateLimited(_)), "{acted:?}");
    }
    // One that has something to do waits, and its wait has an end.
    for (who, action) in [(&l, last(DAY, false)), (&dead, all()), (&dead, none())] {
        assert_lock_timeout(&act(who, action, &limits()).await.unwrap_err());
    }
    held.rollback().await.unwrap();
    assert_eq!(l.act(&last(DAY, false)).await, done(1, false));
    assert_eq!(dead.act(&all()).await, done(2, false));
}

/// What an action found before its locks can be gone, and its budget spent, when it has them.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_action_looks_again_under_its_locks(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let l = Listener::new(&h).await;
    let sent = l.ended(3, Outcome::Delivered).await;
    let store = Arc::new(PgEventStore::new(pool.clone()).with_timeouts(Duration::from_secs(60)));
    let start = |action: Action| {
        let (store, ctx, app, id) = (store.clone(), l.ctx.clone(), l.app, l.id);
        tokio::spawn(async move {
            let acted = store.act(&ctx, app, id, &action, &[], &limits()).await;
            acted.unwrap()
        })
    };
    let hold = async || {
        let mut held = system(&pool).await;
        sqlx::query("select 1 from app_event_usage for update")
            .execute(&mut *held)
            .await
            .unwrap();
        held
    };

    // A publish makes room with the first event meanwhile.
    let mut held = hold().await;
    let replay = start(last(DAY, false));
    waits_for_usage(&pool, &replay).await;
    for sql in [
        "delete from app_event_deliveries where tenant_id = $1 and event_id = $2",
        "delete from app_events where tenant_id = $1 and id = $2",
        "update app_event_usage set stored_bytes = stored_bytes - 1052 \
         where tenant_id = $1 and $2::uuid is not null",
    ] {
        let sql = sqlx::query(sql).bind(l.t).bind(sent[0]);
        assert_eq!(sql.execute(&mut *held).await.unwrap().rows_affected(), 1);
    }
    held.commit().await.unwrap();
    assert_eq!(replay.await.unwrap(), done(2, false));
    assert_eq!(h.seen(l.t).await.count(DeliveryState::Waiting), 2);
    for event in &sent[1..] {
        assert_eq!(l.next().await, Some((*event, true, 0)));
    }

    // Another call of the same people spends the budget meanwhile.
    let before = h.seen(l.t).await;
    let mut held = hold().await;
    let replay = start(last(DAY, false));
    waits_for_usage(&pool, &replay).await;
    sqlx::query("update app_event_rates set resend_count = 1000000 where tenant_id = $1")
        .bind(l.t)
        .execute(&mut *held)
        .await
        .unwrap();
    held.commit().await.unwrap();
    let acted = replay.await.unwrap();
    assert!(matches!(acted, Acted::RateLimited(_)), "{acted:?}");
    assert_eq!(h.seen(l.t).await, before);
}

/// The deliveries of Ruum's own events are in no list and no count, and nothing touches them: how often
/// something changed in a folder is for those who see it (card R-6g).
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_ruums_own_events_are_not_shown(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let l = Listener::new(&h).await;
    let node = WantedSubscription {
        binding: "files".into(),
        topic: "node.created".into(),
        source: EventSource::Node(l.shop),
    };
    h.a.set_subscriptions(l.t, l.app, &[node]).await.unwrap();
    let id = l.subs().await[0].id;
    let mut tx = system(&pool).await;
    sqlx::query(
        "with s as (update app_event_subscriptions set waiting = 1 where tenant_id = $1 and id = $2), \
              u as (insert into app_event_usage (tenant_id, stored_bytes) values ($1, 1536)) \
         insert into app_event_deliveries (tenant_id, id, subscription_id, seq, state, next_try, \
                 queued_at, finished_at) \
         select $1, gen_random_uuid(), $2, x.seq, x.state, now(), now(), \
                case when x.state <> 'waiting' then now() end \
         from (values (7, 'waiting'), (8, 'dead'), (9, 'delivered')) x (seq, state)",
    )
    .bind(l.t)
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let l = Listener { id, ..l };
    let s = l.sub().await;
    assert_eq!((s.waiting, s.oldest_waiting, s.dead.len()), (0, None, 0));
    assert!(l.list(None).await.is_empty());
    let before = h.seen(l.t).await;
    for action in [all(), last(DAY, false), Action::Discard(Letters::All)] {
        assert_eq!(l.act(&action).await, done(0, false), "{action:?}");
    }
    assert_eq!(h.seen(l.t).await, before);
}

/// An action that cannot write its journal entry changes nothing.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_no_action_without_its_entry(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let l = Listener::new(&h).await;
    l.ended(2, DEAD).await;
    l.ended(1, Outcome::Delivered).await;
    let before = h.seen(l.t).await;
    sqlx::raw_sql(
        "create function no_entry() returns trigger language plpgsql as $$ begin \
             raise exception 'no entry'; end; $$; \
         create trigger no_entry before insert on journal for each row execute function no_entry();",
    )
    .execute(&pool)
    .await
    .unwrap();
    for action in [all(), last(DAY, false), Action::Discard(Letters::All)] {
        let acted = h.a.act(&l.ctx, l.app, l.id, &action, &[], &limits()).await;
        assert!(acted.is_err(), "{action:?}");
    }
    assert_eq!(h.seen(l.t).await, before);
}

/// Part of the test with a twin: tenant B has the same IDs as tenant A and there is no row-level security.
/// The caller checks that no row of A changed.
pub(super) async fn of_a_twin(
    h: &Pair,
    pool: &sqlx::PgPool,
    a: TenantId,
    b: TenantId,
    app: NodeId,
) {
    let run = async |sql: &'static str| {
        sqlx::query(sql).bind(b).execute(pool).await.unwrap();
    };
    run("update app_events set topic = 'twin.topic', published_at = now() where tenant_id = $1")
        .await;
    run(
        "update app_event_deliveries set attempts = 7, reason = 'twin' \
         where tenant_id = $1 and state = 'dead'",
    )
    .await;
    let ctx = Context {
        tenant: b,
        actor: By::user(UserId::new()),
        scope: None,
        idempotency_key: None,
    };
    let subs = h.a.list_subscriptions(b, app, page(9)).await.unwrap().items;
    assert_eq!(subs.len(), 1, "one row of B");
    let id = subs[0].id;
    let list = async |state| {
        let found = h.a.list_deliveries(b, app, id, Some(state), page(99)).await;
        found.unwrap().unwrap().items
    };
    let dead = list(ListedState::Dead).await;
    assert!(!dead.is_empty());
    assert!(dead.iter().all(|d| d.topic == "twin.topic"));
    assert_eq!(
        subs[0].dead,
        [("twin".to_owned(), dead.len() as u32)].into()
    );
    let n = list(ListedState::Delivered).await.len();
    assert!(n > 0);
    let act = async |action| {
        h.a.act(&ctx, app, id, &action, &[], &limits())
            .await
            .unwrap()
    };
    assert_eq!(act(last(DAY, false)).await, done(n as u32, false));
    let one = Letters::Ids(vec![dead[0].id]);
    assert_eq!(act(Action::Redeliver(one.clone())).await, done(1, false));
    run(
        "update app_event_deliveries set state = 'dead', finished_at = now() \
         where tenant_id = $1 and state = 'waiting' and not replay",
    )
    .await;
    run("update app_event_subscriptions s set waiting = (select count(*) from app_event_deliveries d \
         where d.tenant_id = $1 and d.subscription_id = s.id and d.state in ('waiting', 'leased')) \
         where tenant_id = $1")
        .await;
    assert_eq!(act(Action::Discard(one)).await, done(1, false));
    assert!(
        h.journal(a)
            .await
            .iter()
            .all(|e| !e.0.as_str().starts_with("app.events_"))
    );
    // As it was for what follows: old enough for the clean-up.
    run(
        "update app_event_deliveries set queued_at = queued_at - interval '15 days' \
         where tenant_id = $1",
    )
    .await;
}
