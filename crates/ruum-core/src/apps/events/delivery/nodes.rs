//! One of Ruum's own events for one app, at the time of its delivery (card R-6e;
//! `docs/design-proposals/2026-12-22-app-events.md`, section 3.4).
//!
//! The delivery has only a place in the journal. What the app gets is made here, before each request, from
//! what the app may see **now**, with the rules of the changes feed ([`feed`]):
//!
//! - The binding is there, the relationship store gives the app `view` on its target, and the change is not
//!   older than the binding.
//! - **State.** For a new, copied, renamed, moved or restored node and for a new version: the app sees the
//!   node now, it is not in the trash, and it is the target or below it. Then the body has its present name
//!   and kind, and its parent only when that is the target or below it too.
//! - **Gone.** For a trash, and for a move after which the above does not hold: the old parent was in the
//!   target when it happened, is there now, and the app sees it. Then the body has the ID of the node and
//!   `gone`, and nothing of its new place or name.
//! - In every other case the event is dropped without a word (`not_visible`).
//!
//! Who made the change is in the body as the receiving app knows the person or the agent, and in no other
//! way.

use super::*;
use crate::actor::Context;
use crate::apps::runtime_api::principal_ctx;
use crate::journal::feed::{self, FeedAccess as _, ServicesAccess};
use crate::journal::{EventType, JournalEntry};
use crate::nodes::Node;
use crate::privacy::keys::AppEventKeys;
use sha2::{Digest as _, Sha256};

/// What an app gets of one of Ruum's own events.
pub(super) struct News {
    id: Uuid,
    topic: &'static str,
    at: time::OffsetDateTime,
    revision: i64,
    actor: String,
    person: Option<String>,
    /// JSON.
    data: String,
}

impl News {
    pub(super) fn told(&self) -> Told<'_> {
        Told {
            id: self.id,
            topic: self.topic,
            from: "platform:ruum".into(),
            source: "ruum".into(),
            actor: self.actor.clone(),
            at: self.at,
            revision: Some(self.revision),
            person: self.person.clone(),
            data: &self.data,
        }
    }

    /// Names the state that the body has: another state has another one.
    pub(super) fn seen(&self) -> Uuid {
        short(&Sha256::digest(self.data.as_bytes()))
    }
}

/// An ID from the first bytes of a hash.
fn short(hash: &[u8]) -> Uuid {
    let mut b = [0; 16];
    b.copy_from_slice(&hash[..16]);
    uuid::Builder::from_custom_bytes(b).into_uuid()
}

/// The ID of an event: the same for each try, each replay and each server, and another one when a restored
/// database gives the same place to another change. It has a key of the tenant, so nobody can tell from it
/// how many changes there were.
fn event_id(keys: &AppEventKeys, e: &JournalEntry) -> Uuid {
    let at = (e.at.unix_timestamp_nanos() / 1000).to_be_bytes();
    let parts: [&[u8]; 3] = [e.tenant_id.0.as_bytes(), &e.seq.to_be_bytes(), &at];
    short(&keys.hash("node-event", &parts))
}

impl EventDelivery {
    /// [`EventDelivery::may_get`] for the change at `seq` of the journal.
    pub(super) async fn may_get_news(
        &self,
        tenant: TenantId,
        h: &Held,
        target: NodeId,
        seq: i64,
        deployment: Option<Uuid>,
    ) -> Result<std::result::Result<Receiver, NotCalled>> {
        let no = |reason| Ok(Err(reason));
        let (caller, to) = match self.receiving(tenant, h, deployment).await? {
            Ok(found) => found,
            Err(reason) => return no(reason),
        };
        let binding = &h.subscription.binding;
        let bound = self.runtime.node_events_binding(&caller, binding, target);
        let Some((row, allowed)) = bound.await? else {
            return no(NotCalled::SubscriptionEnded);
        };
        let ctx = principal_ctx(&caller);
        let Some(entry) = self.entry_at(&ctx, seq).await? else {
            return no(NotCalled::NotVisible);
        };
        if entry.at < row.created_at {
            return no(NotCalled::BeforeBinding);
        }
        if !allowed {
            return no(NotCalled::NotAllowed);
        }
        let topic = super::super::nodes::topic_of(entry.event);
        let (Some(topic), Some(revision)) = (topic, entry.revision) else {
            return no(NotCalled::NotVisible);
        };
        if topic != h.subscription.topic {
            return no(NotCalled::NotVisible);
        }
        let Some(data) = self.data_of(&ctx, &entry, target).await? else {
            return no(NotCalled::NotVisible);
        };
        let keys = self.s.tenant_keys.app_event_keys(tenant).await?;
        let key = self.s.tenant_keys.tenant_key(tenant).await?;
        let known = |id: Uuid| pairwise(key.as_bytes(), h.app, id);
        let news = News {
            id: event_id(&keys, &entry),
            topic,
            at: entry.at,
            revision,
            actor: known(entry.actor.actor.id.0),
            person: entry.actor.on_behalf_of.map(|u| known(u.0)),
            data: data.to_string(),
        };
        Ok(Ok(Receiver {
            news: Some(news),
            ..to
        }))
    }

    /// The entry at a place of the journal; `None` when it is not kept any more.
    async fn entry_at(&self, ctx: &Context, seq: i64) -> Result<Option<JournalEntry>> {
        match self.s.journal.read(ctx, Some(seq - 1), 1).await {
            Ok(page) => Ok(page.items.into_iter().next().filter(|e| e.seq == seq)),
            Err(Error::Api(e)) if e.code == crate::error::ErrorCode::CursorExpired => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `data` of the event, or `None` when the app may not know of the change (see the module docs).
    async fn data_of(
        &self,
        ctx: &Context,
        entry: &JournalEntry,
        target: NodeId,
    ) -> Result<Option<Value>> {
        let Some(id) = entry.node_id else {
            return Ok(None);
        };
        let access = ServicesAccess {
            services: &self.s,
            ctx,
        };
        if entry.event != EventType::NodeTrashed
            && let Some((node, parent)) = self.seen_inside(&access, id, target).await?
        {
            let mut data = json!({ "node_id": id, "kind": node.kind, "name": node.name });
            if let Some(parent) = parent {
                data["parent_id"] = json!(parent);
            }
            if entry.event == EventType::VersionCreated {
                data["version_id"] = entry.data["version_id"].clone();
            }
            return Ok(Some(data));
        }
        let left = matches!(entry.event, EventType::NodeTrashed | EventType::NodeMoved)
            && feed::left_folder(&access, &*self.s.journal, ctx, entry, target).await?;
        Ok(left.then(|| json!({ "node_id": id, "gone": true })))
    }

    /// The node, when the app sees it now in the target and not in the trash, and its parent when that is in
    /// the target too.
    async fn seen_inside(
        &self,
        access: &ServicesAccess<'_>,
        id: NodeId,
        target: NodeId,
    ) -> Result<Option<(Node, Option<NodeId>)>> {
        // The place first and the node after it: a node that leaves between the two reads is not seen.
        let above = access.ancestors(id).await?;
        let Some(above) = above.filter(|a| id == target || a.contains(&target)) else {
            return Ok(None);
        };
        if !access.can_view(id).await? {
            return Ok(None);
        }
        let node = match self.s.nodes.get(access.ctx, id).await {
            Ok(n) if n.trashed_at.is_none() => n,
            Ok(_) | Err(Error::Api(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        // It moved between the two reads: what was read of its place is old.
        if node.parent_id != above.last().copied() {
            return Ok(None);
        }
        let parent = node.parent_id.filter(|_| id != target);
        Ok(Some((node, parent)))
    }

    /// The ID and the topic of a change for which the app was called; `None` when it was not: the app got
    /// nothing, so its logs say nothing.
    pub(super) async fn called_news(
        &self,
        tenant: TenantId,
        h: &Held,
        end: DeliveryEnd,
    ) -> Option<(Uuid, String)> {
        let seq = h.seq?;
        if matches!(end, DeliveryEnd::NotCalled { .. }) {
            return None;
        }
        let ctx = principal_ctx(&live_caller(tenant, h.app, Uuid::nil()));
        let named = async {
            let keys = self.s.tenant_keys.app_event_keys(tenant).await?;
            Ok::<_, Error>(self.entry_at(&ctx, seq).await?.map(|e| event_id(&keys, &e)))
        };
        match named.await {
            Ok(id) => Some((id?, h.subscription.topic.clone())),
            Err(e) => {
                tracing::warn!(
                    target: "ruum::app_events", %tenant, app = %h.app, error = %e,
                    "the record of an event was not written"
                );
                None
            }
        }
    }
}
