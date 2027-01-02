//! Card R-6e on both stores: the place of a subscription in the journal, what one step adds, and what a
//! person sends again. What becomes a step, and the checks of the delivery, are tested with real bindings in
//! `apps/bindings/tests/nodes.rs`.

use super::super::nodes::{NODE_REFILL, NODE_SHARE, NODE_WAITING, NodeReader, NodeStep};
use super::super::resend::{Acted, Action, Letters, RESEND_AGE};
use super::*;
use crate::journal::NewEntry;

const CREATED: &str = "node.created";

fn files(folder: NodeId) -> WantedSubscription {
    WantedSubscription {
        binding: "files".into(),
        topic: CREATED.into(),
        source: EventSource::Node(folder),
    }
}

struct Files<'a> {
    h: &'a Pair,
    ctx: Context,
    folder: NodeId,
    app: NodeId,
}

impl<'a> Files<'a> {
    async fn new(h: &'a Pair) -> Self {
        let (t, u) = h.tenant().await;
        let [folder, app] = h.apps(t, u).await;
        let ctx = Context {
            tenant: t,
            actor: By::user(u),
            scope: None,
            idempotency_key: None,
        };
        let me = Self {
            h,
            ctx,
            folder,
            app,
        };
        me.changes(3).await;
        me.listen(app).await;
        me
    }

    fn t(&self) -> TenantId {
        self.ctx.tenant
    }

    async fn listen(&self, app: NodeId) {
        let wanted = [files(self.folder)];
        let set = self.h.a.set_subscriptions(self.t(), app, &wanted).await;
        assert_eq!(set.unwrap(), 1);
    }

    /// `n` changes in the journal.
    async fn changes(&self, n: usize) {
        for _ in 0..n {
            let entry = NewEntry {
                node_id: Some(self.folder),
                revision: Some(1),
                event: EventType::NodeCreated,
                data: serde_json::json!({ "parent_id": self.folder, "name": "x", "kind": "file" }),
            };
            match &self.h.memory {
                Some((_, journal)) => {
                    journal.append(&self.ctx, entry).unwrap();
                }
                None => {
                    let mut tx = system(self.h.pool.as_ref().unwrap()).await;
                    crate::journal::postgres::append(&mut tx, &self.ctx, entry)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                }
            }
        }
    }

    async fn readers(&self) -> Vec<NodeReader> {
        self.h.b.node_readers(self.t()).await.unwrap()
    }

    async fn reader(&self) -> NodeReader {
        let mut all = self.readers().await;
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    async fn step(&self, step: &NodeStep) -> bool {
        self.step_in(step, &limits()).await
    }

    async fn step_in(&self, step: &NodeStep, limits: &EventLimits) -> bool {
        self.h.a.advance(self.t(), step, limits).await.unwrap()
    }

    /// Takes the next `n` places as deliveries, also those that the journal does not have yet.
    async fn take(&self, r: &NodeReader, n: i64) -> bool {
        self.step(&through(r, n)).await
    }

    /// Ends the deliveries that are due, each with `outcome`. Their places.
    async fn end_all(&self, outcome: Outcome) -> Vec<i64> {
        let mut places = Vec::new();
        loop {
            let claimed = self.h.claim(4).await;
            if claimed.is_empty() {
                return places;
            }
            for c in claimed {
                let held = self.h.b.held(&c.lease).await.unwrap().unwrap();
                let started = self.h.a.start(&c.lease, LONG).await.unwrap();
                let Some(Item::Journal(seq)) = started else {
                    panic!("no place");
                };
                assert_eq!((held.seq, held.event), (Some(seq), None));
                self.h.a.done(&c.lease, outcome).await.unwrap().unwrap();
                places.push(seq);
            }
        }
    }

    async fn act(&self, sub: Uuid, action: &Action) -> Acted {
        let l = limits();
        let act = self.h.a.act(&self.ctx, self.app, sub, action, &[], &l);
        act.await.unwrap()
    }
}

fn through(r: &NodeReader, n: i64) -> NodeStep {
    NodeStep {
        subscription: r.subscription,
        from: r.last_seq,
        to: r.last_seq + n,
        places: (1..=n).map(|i| r.last_seq + i).collect(),
    }
}

fn replay(dry_run: bool) -> Action {
    Action::Replay {
        from: crate::now() - DAY,
        to: crate::now() + DAY,
        dry_run,
    }
}

fn done(count: u32) -> Acted {
    Acted::Done { count, more: false }
}

/// A subscription starts after the changes that were there, moves only from where it stands, and each place
/// becomes one delivery.
pub(super) async fn a_place_is_taken_once(h: &Pair) {
    let f = Files::new(h).await;
    assert_eq!(f.readers().await, [], "nothing of before");
    assert!(!h.a.node_tenants(None, 1000).await.unwrap().contains(&f.t()));
    f.changes(3).await;
    let r = f.reader().await;
    assert_eq!(
        (r.app, r.target, r.topic.as_str()),
        (f.app, f.folder, CREATED)
    );
    let tenants = h.b.node_tenants(None, 1000).await.unwrap();
    assert!(tenants.contains(&f.t()));
    let after = h.b.node_tenants(Some(f.t()), 1000).await.unwrap();
    assert!(!after.contains(&f.t()));

    // Two servers read the same page.
    let step = through(&r, 3);
    let l = limits();
    let (a, b) = tokio::join!(h.a.advance(f.t(), &step, &l), h.b.advance(f.t(), &step, &l));
    assert_eq!(usize::from(a.unwrap()) + usize::from(b.unwrap()), 1);
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Waiting), 3);
    assert_eq!(seen.stored, 3 * ROW_BYTES);
    assert_eq!(f.readers().await, []);

    // Not from another place, not for another tenant, and not for one that ended.
    f.changes(1).await;
    assert!(!f.step(&step).await);
    let r = f.reader().await;
    let (other, _) = h.tenant().await;
    let foreign = h.a.advance(other, &through(&r, 1), &limits()).await;
    assert!(!foreign.unwrap());
    h.a.set_subscriptions(f.t(), f.app, &[]).await.unwrap();
    assert!(!f.take(&r, 1).await);
    assert_eq!(f.readers().await, []);
    assert_eq!(h.seen(f.t()).await.deliveries.len(), 3);
    // Ended and back: from now on.
    f.listen(f.app).await;
    assert_eq!(f.readers().await, []);
    f.changes(1).await;
    assert_eq!(f.reader().await.last_seq, r.last_seq + 1);
}

/// A page without anything for the subscription only moves it.
pub(super) async fn an_empty_step_stores_nothing(h: &Pair) {
    let f = Files::new(h).await;
    f.changes(2).await;
    let r = f.reader().await;
    let step = NodeStep {
        places: Vec::new(),
        ..through(&r, 2)
    };
    assert!(f.step(&step).await);
    let seen = h.seen(f.t()).await;
    assert_eq!((seen.deliveries.len(), seen.stored), (0, 0));
    assert_eq!(f.readers().await, []);
}

/// At most [`NODE_WAITING`] wait, nothing is lost at the cut, and another subscription goes on.
pub(super) async fn a_full_subscription_waits_in_the_journal(h: &Pair) {
    let f = Files::new(h).await;
    f.changes(2).await;
    let r = f.reader().await;
    assert!(f.take(&r, 900).await);
    let more = NodeStep {
        from: r.last_seq + 900,
        to: r.last_seq + 1500,
        places: (901..=1500).map(|i| r.last_seq + i).collect(),
        ..through(&r, 0)
    };
    assert!(f.step(&more).await);
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Waiting), NODE_WAITING as usize);
    assert_eq!(f.readers().await, [], "it is full");

    let (_, u) = (f.t(), f.ctx.actor.actor.id);
    let [second] = h.apps(f.t(), UserId(u.0)).await;
    f.listen(second).await;
    f.changes(1).await;
    let other = f.reader().await;
    assert_eq!(other.app, second);
    assert!(f.take(&other, 1).await);

    // It goes on after the last place that became a delivery, when enough of them ended.
    let ended = |n: u32| async move {
        for _ in 0..n {
            let claimed = h.claim(4).await;
            for c in claimed {
                h.a.start(&c.lease, LONG).await.unwrap().unwrap();
                let done = h.a.done(&c.lease, Outcome::NotVisible).await;
                done.unwrap().unwrap();
            }
        }
    };
    ended(NODE_WAITING - NODE_REFILL - 1).await;
    assert!(f.readers().await.iter().all(|r| r.app != f.app));
    ended(1).await;
    let readers = f.readers().await;
    let back = readers.iter().find(|r| r.app == f.app).unwrap();
    assert_eq!(back.last_seq, r.last_seq + i64::from(NODE_WAITING));
}

/// Ruum's own events take a part of the storage: the oldest delivered ones go, and then the place waits.
pub(super) async fn the_rest_of_the_storage_stays_for_apps(h: &Pair) {
    let f = Files::new(h).await;
    f.changes(1).await;
    let l = EventLimits {
        tenant_bytes: 4 * NODE_SHARE * ROW_BYTES,
        ..limits()
    };
    let r = f.reader().await;
    assert!(f.step_in(&through(&r, 3), &l).await);
    assert_eq!(f.end_all(Outcome::Delivered).await.len(), 3);
    let next = |r: &NodeReader, by: i64| NodeReader {
        last_seq: r.last_seq + by,
        ..r.clone()
    };
    let r = next(&r, 3);
    assert!(f.step_in(&through(&r, 3), &l).await);
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Waiting), 3);
    assert_eq!(seen.count(DeliveryState::Delivered), 1);
    assert_eq!(seen.stored, 4 * ROW_BYTES);
    // Waiting ones never go: one more fits, and the place stops before the second.
    let r = next(&r, 3);
    assert!(f.step_in(&through(&r, 2), &l).await);
    let r = next(&r, 1);
    assert!(!f.step_in(&through(&r, 1), &l).await, "no room");
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Waiting), 4);
    assert_eq!(f.end_all(Outcome::Delivered).await.len(), 4);
    assert!(f.step_in(&through(&r, 1), &l).await);
}

/// What was delivered can be sent again, and what ended for good after the app was called. Nothing else
/// counts.
pub(super) async fn places_are_sent_again(h: &Pair) {
    let f = Files::new(h).await;
    f.changes(3).await;
    let r = f.reader().await;
    let sub = r.subscription;
    assert!(f.take(&r, 3).await);
    assert_eq!(f.act(sub, &replay(true)).await, done(0), "they wait");
    let first = f.end_all(Outcome::Delivered).await;
    assert_eq!(f.act(sub, &replay(true)).await, done(3));
    assert_eq!(f.act(sub, &replay(false)).await, done(3));
    assert_eq!(f.act(sub, &replay(false)).await, done(0), "once");
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Waiting), 3);
    let claimed = h.claim(4).await;
    assert!(claimed[0].replay);
    h.a.done(&claimed[0].lease, Outcome::GivenBack)
        .await
        .unwrap();
    let mut again = f.end_all(Outcome::NotVisible).await;
    again.sort_unstable();
    assert_eq!(again, first);

    // Dead letters: one for which the app was called, and one that ended before any check.
    f.changes(2).await;
    let r = f.reader().await;
    assert!(f.take(&r, 1).await);
    for _ in 0..MAX_ATTEMPTS {
        assert_eq!(f.end_all(failed("status")).await.len(), 1);
        h.age(DAY * 2).await;
    }
    let r = f.reader().await;
    assert!(f.take(&r, 1).await);
    assert_eq!(f.end_all(Outcome::SubscriptionEnded).await.len(), 1);
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Dead), 2);
    let all = || Letters::All;
    assert_eq!(f.act(sub, &Action::Redeliver(all())).await, done(1));
    assert_eq!(f.act(sub, &Action::Redeliver(all())).await, done(0));
    for _ in 0..MAX_ATTEMPTS {
        assert_eq!(f.end_all(failed("status")).await.len(), 1);
        h.age(DAY * 2).await;
    }
    assert_eq!(f.act(sub, &Action::Discard(all())).await, done(1));
    let seen = h.seen(f.t()).await;
    assert_eq!(seen.count(DeliveryState::Dead), 1);
    const { assert!(RESEND_AGE.as_secs() > DAY.as_secs() * 20) };
}

/// Which file or folder a subscription is about, and how many there are.
pub(super) async fn targets(h: &Pair) {
    let f = Files::new(h).await;
    f.changes(1).await;
    let sub = f.reader().await.subscription;
    let (t, other) = (f.t(), h.tenant().await.0);
    let target = |t, app| h.a.node_target(t, app, sub);
    assert_eq!(target(t, f.app).await.unwrap(), Some(f.folder));
    assert_eq!(target(t, f.folder).await.unwrap(), None);
    assert_eq!(target(other, f.app).await.unwrap(), None);
    let count = |t, except| h.a.node_subscriptions(t, except);
    assert_eq!(count(t, f.folder).await.unwrap(), 1);
    assert_eq!(count(t, f.app).await.unwrap(), 0);
    assert_eq!(count(other, f.folder).await.unwrap(), 0);
}
