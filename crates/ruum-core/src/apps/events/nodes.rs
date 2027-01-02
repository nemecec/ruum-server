//! Ruum's own events of a bound file or folder (card R-6e;
//! `docs/design-proposals/2026-12-22-app-events.md`, section 3.4): the reader of the journal.
//!
//! The journal is the queue. A change of a file writes its journal entry, as it always did, and nothing
//! more: no trigger, no row of the events. The reader comes after it, in a loop of its own ([`run`]), and
//! makes the deliveries. So no upload waits for the events, also when their tables are locked or slow.
//!
//! # The place of a subscription
//!
//! Each subscription has its own place (`last_seq`). The `seq` of a tenant is given under a lock that is
//! held until the commit, so the entries become visible in their order and without gaps: what is after the
//! place was never read, and what is before it was. [`EventStore::advance`] moves the place and makes the
//! deliveries in one transaction, and only from the place that the reader started at. So several servers
//! can read at the same time, and a change gives one delivery.
//!
//! A subscription stops at [`NODE_WAITING`] waiting deliveries and goes on at [`NODE_REFILL`]; the rest waits
//! in the journal, which is kept longer than any delivery. Each subscription moves in a transaction of its
//! own, and those at different places read their own pages, so a slow one holds up no other.
//!
//! # What becomes a delivery
//!
//! A delivery stores the place of the entry and nothing of it. The choice here is wide: the topic, and that
//! the change touched the bound folder ([`touches`]). It is no check of a right. That is made at the
//! delivery, before each request ([`super::delivery`]), so nobody may show or count what waits here.
//!
//! # No circle
//!
//! A change that the receiving app made itself gives it no event ([`own_change`]). An app has no call to write
//! files; today only the issues that Ruum opens in the name of an app are such changes. An app that holds
//! the key of an agent acts as that agent, and Ruum cannot know that it is the app. Such a circle stays
//! bounded: one delivery of a subscription at a time, at most [`NODE_WAITING`] waiting, and the limits of the
//! agent's calls.
//!
//! All numbers are PROVISIONAL, not measured.

use super::*;
use crate::Services;
use crate::journal::{EventType, JournalEntry, decode_cursor, parent_after, parent_before};
use rand::seq::SliceRandom as _;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The waiting deliveries of a subscription of Ruum's own events, at most, as the reader makes them.
pub const NODE_WAITING: u32 = 1000;
/// The reader goes on with a subscription that has no more than this waiting.
pub const NODE_REFILL: u32 = NODE_WAITING / 2;
/// The active subscriptions of Ruum's own events in one tenant; a deploy that goes over it is refused.
pub const NODE_SUBSCRIPTIONS: usize = 200;
/// The part of the storage of a tenant that deliveries of Ruum's own events may take: one of so many. The
/// rest stays for the events that apps publish.
pub(super) const NODE_SHARE: i64 = 4;
/// The entries of one read.
const PAGE: u32 = 1000;
/// How often the reader looks for new changes.
const READ_EVERY: Duration = Duration::from_secs(1);
/// How long one round stays with one tenant; the next round goes on.
const TENANT_TIME: Duration = Duration::from_secs(3);
/// The tenants of one round, and how many of them at a time.
const TENANTS: u32 = 500;
const AT_ONCE: usize = 4;

/// An active subscription of Ruum's own events that has room for more deliveries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeReader {
    pub subscription: Uuid,
    /// The receiving app.
    pub app: NodeId,
    pub topic: String,
    /// The bound file or folder.
    pub target: NodeId,
    /// Everything up to this place was read.
    pub last_seq: i64,
}

/// One step of a subscription through the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeStep {
    pub subscription: Uuid,
    /// The place that the reader started at.
    pub from: i64,
    /// Where it goes on.
    pub to: i64,
    /// The entries between them that become deliveries, in their order.
    pub places: Vec<i64>,
}

impl NodeStep {
    /// What fits into `room` more deliveries, and the place up to which it is complete.
    pub(super) fn fitted(&self, room: usize) -> (&[i64], i64) {
        match self.places.get(room) {
            None => (&self.places, self.to),
            Some(next) => (&self.places[..room], next - 1),
        }
    }
}

/// The topic of an entry that is one of Ruum's own events.
pub(super) fn topic_of(event: EventType) -> Option<&'static str> {
    let topic = event.as_str();
    subscriptions::NODE_TOPICS.contains(&topic).then_some(topic)
}

/// The nodes of which one must be in the bound folder: for a change of a file's content the file, else its
/// parents before and after the change. What was made or renamed outside and came in later gives only its
/// move.
fn candidates(e: &JournalEntry) -> impl Iterator<Item = NodeId> {
    let itself = e.node_id.filter(|_| e.event == EventType::VersionCreated);
    itself
        .into_iter()
        .chain(parent_after(e))
        .chain(parent_before(e))
}

/// Whether the change touched `target`. `inside`: which of the [`candidates`] are in it now.
fn touches(e: &JournalEntry, target: NodeId, inside: &HashSet<NodeId>) -> bool {
    e.node_id == Some(target) || candidates(e).any(|n| inside.contains(&n))
}

/// Whether `app` itself made the change.
fn own_change(e: &JournalEntry, app: NodeId) -> bool {
    let by = e.actor.actor;
    by.kind == PrincipalKind::App && by.id.0 == app.0
}

/// The context that reads the journal and the tree of a tenant. Nothing of what it reads leaves the reader.
fn reading(tenant: TenantId, app: NodeId) -> Context {
    Context {
        tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: PrincipalId(app.0),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    }
}

fn said(e: &Error) -> String {
    crate::providers::store::error_text(e)
}

/// The entries after `from`, and where the next read goes on. `None`: there are none.
async fn page_after(
    s: &Services,
    ctx: &Context,
    from: i64,
) -> Result<Option<(Vec<JournalEntry>, i64)>> {
    match s.journal.read(ctx, Some(from), PAGE).await {
        Ok(page) => {
            let to = page.items.last().map(|e| e.seq);
            Ok(to.map(|to| (page.items, to)))
        }
        // The retention deleted entries that were not read yet. It must not go unnoticed.
        Err(Error::Api(e)) if e.code == ErrorCode::CursorExpired => {
            let oldest = s.journal.read(ctx, None, 1).await?;
            let to = match oldest.items.first() {
                Some(e) => e.seq - 1,
                None => match &oldest.next_cursor {
                    Some(c) => decode_cursor(&c.0)?,
                    None => s.journal.latest_seq(ctx).await?,
                },
            };
            tracing::error!(
                target: "ruum::app_events", tenant = %ctx.tenant, from, to,
                "changes of files were deleted from the journal before their events were made"
            );
            Ok((to != from).then_some((Vec::new(), to)))
        }
        Err(e) => Err(e),
    }
}

/// The steps of the subscriptions that stand at one place, through one page.
async fn steps(
    s: &Services,
    ctx: &Context,
    readers: &[NodeReader],
    entries: &[JournalEntry],
    (from, to): (i64, i64),
) -> Result<Vec<NodeStep>> {
    let mut inside: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();
    for target in readers.iter().map(|r| r.target) {
        if inside.contains_key(&target) {
            continue;
        }
        let wanted: HashSet<&str> = readers
            .iter()
            .filter(|r| r.target == target)
            .map(|r| r.topic.as_str())
            .collect();
        let asked: HashSet<NodeId> = entries
            .iter()
            .filter(|e| wanted.contains(e.event.as_str()))
            .flat_map(candidates)
            .collect();
        let found = if asked.is_empty() {
            HashSet::new()
        } else {
            let asked: Vec<NodeId> = asked.into_iter().collect();
            s.nodes.inside(ctx, target, &asked).await?
        };
        inside.insert(target, found);
    }
    let step = |r: &NodeReader| NodeStep {
        subscription: r.subscription,
        from,
        to,
        places: entries
            .iter()
            .filter(|e| topic_of(e.event) == Some(r.topic.as_str()))
            .filter(|e| !own_change(e, r.app) && touches(e, r.target, &inside[&r.target]))
            .map(|e| e.seq)
            .collect(),
    };
    Ok(readers.iter().map(step).collect())
}

/// One turn of a tenant: each subscription goes through one page at most. Whether one of them moved.
async fn turn(s: &Services, tenant: TenantId, began: Instant) -> Result<bool> {
    let store = &s.apps.deps().events;
    let mut places: BTreeMap<i64, Vec<NodeReader>> = BTreeMap::new();
    for r in store.node_readers(tenant).await? {
        places.entry(r.last_seq).or_default().push(r);
    }
    let mut places: Vec<_> = places.into_iter().collect();
    // When the time is over the same ones are not always the last.
    places.shuffle(&mut rand::rng());
    let limits = EventLimits::of(s.tenants.find(tenant).await?.plan);
    let mut moved = false;
    for (from, readers) in places {
        if began.elapsed() >= TENANT_TIME {
            break;
        }
        let ctx = reading(tenant, readers[0].app);
        let Some((entries, to)) = page_after(s, &ctx, from).await? else {
            continue;
        };
        for step in steps(s, &ctx, &readers, &entries, (from, to)).await? {
            match store.advance(tenant, &step, &limits).await {
                Ok(yes) => moved |= yes,
                // The others go on; this one tries again in the next round.
                Err(e) => tracing::warn!(
                    target: "ruum::app_events", %tenant, subscription = %step.subscription,
                    error = %said(&e), "the events of a folder wait for the next round"
                ),
            }
        }
    }
    Ok(moved)
}

/// Goes through the new entries of a tenant until there are none, or the time of the turn is over.
pub async fn read_tenant(s: &Services, tenant: TenantId) -> Result<()> {
    let began = Instant::now();
    while turn(s, tenant, began).await? && began.elapsed() < TENANT_TIME {}
    Ok(())
}

/// One round over the tenants with new entries after `after`. Where the next one goes on.
pub async fn round(s: &Services, after: Option<TenantId>) -> Result<Option<TenantId>> {
    use futures::StreamExt as _;
    if !s.apps.events_enabled() {
        return Ok(None);
    }
    let store = &s.apps.deps().events;
    let tenants = store.node_tenants(after, TENANTS).await?;
    let next = tenants
        .last()
        .copied()
        .filter(|_| tenants.len() >= TENANTS as usize);
    futures::stream::iter(tenants)
        .for_each_concurrent(AT_ONCE, |tenant| async move {
            if let Err(e) = read_tenant(s, tenant).await {
                tracing::warn!(
                    target: "ruum::app_events", %tenant, error = %said(&e),
                    "the changes of files were not read; the next round tries again"
                );
            }
        })
        .await;
    Ok(next)
}

/// Runs the reader for ever. Without the switch of events it reads nothing.
pub async fn run(s: Services) {
    let mut tick = tokio::time::interval(READ_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut after = None;
    loop {
        tick.tick().await;
        match round(&s, after).await {
            Ok(next) => after = next,
            Err(e) => tracing::warn!(
                target: "ruum::app_events", error = %said(&e),
                "the changes of files were not read; the next round tries again"
            ),
        }
    }
}
