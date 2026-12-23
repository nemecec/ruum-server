//! What stays of the journal entries that the retention deletes (card ERASE-1, decision 0011-1).
//!
//! The changes feed answers "who may learn about this node" from older entries: the place of a
//! node before a trash, the grants on it, the target of a member link, the items of a publication
//! ([`super::feed`]). Without them a guest with a share from last year would never learn that a
//! file in it went to the trash. So the retention keeps the newest of these facts per node, the
//! state just before the oldest kept entry, in one row per slot. The feed then gives the same
//! answers for every entry that is kept.
//!
//! For a node in the trash the feed also asks for the past: who had access just before the trash,
//! and who could restore the node since. So while a node is in the trash, a fact that a later one
//! replaces or ends stays, in a slot of its own, and a grant that ended leaves its end
//! ([`apply`]): the feed never finds an earlier state without all later ones, or it would take a
//! removed grant for one that holds. A restore ends that. What changes
//! meanwhile on a folder above the node (its place, its grants) is not kept this way: then the
//! feed may leave out an entry about the node, and it never adds one.
//!
//! An anchor holds IDs, roles and kinds only: no name, no address, no actor. No answer shows one:
//! [`super::Journal::node_entries`] is the only reader, and only the feed calls that.
//!
//! A purge writes one entry, on the node that was trashed. The facts of the nodes below it go too,
//! found by their kept parents: the Postgres journal does that in steps of its own
//! ([`super::postgres::drop_purged_batch`]), because a purged folder can hold very many nodes.
//!
//! This module is the rule. The two journals store the result
//! ([`super::memory::MemoryJournal`], [`super::postgres::expire_batch`]).

use super::{EventType, JournalEntry, PARENT_EVENTS, parent_after};
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::ids::{NodeId, PrincipalId, TenantId};
use serde_json::{Map, Value};
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

/// The place of a node. When it is still the entry of the node's creation, the anchor
/// [`MEMBER_LINK`] has the same position: the stores give this one first, and it names the target
/// of the link too, so a lookup of one entry finds both facts.
pub(super) const PARENT: &str = "parent";
const MEMBER_LINK: &str = "member_link";
const PUBLICATION: &str = "publication";
/// The slot of a grant, before its ID.
const GRANT: &str = "grant:";
/// Between a slot and the position of an earlier fact of it ([`apply`]).
const EARLIER: char = '@';

/// One kept fact of a node.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub node: NodeId,
    pub slot: String,
    pub seq: i64,
    pub event: EventType,
    pub at: OffsetDateTime,
    /// The folder of the node (slot `parent` only; an earlier place has it in `data`).
    pub parent: Option<NodeId>,
    pub data: Value,
}

impl Anchor {
    /// The anchor as an entry for the feed's lookups, without an actor (the nil ID).
    pub fn into_entry(self, tenant: TenantId) -> JournalEntry {
        JournalEntry {
            tenant_id: tenant,
            seq: self.seq,
            node_id: Some(self.node),
            revision: None,
            event: self.event,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::User,
                    id: PrincipalId(Uuid::nil()),
                },
                on_behalf_of: None,
            },
            at: self.at,
            data: self.data,
        }
    }
}

/// What a deleted entry does to the anchors. Apply the changes of the entries in `seq` order.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The new fact of its node and slot; it replaces an older one.
    Set(Anchor),
    /// The fact ended (a removed grant). The anchor is the end itself; it stays only as long as
    /// the states before it do ([`apply`]).
    End(Anchor),
    /// The node is purged: its facts go, and those of every node below it.
    DropTree(NodeId),
}

/// The kept facts, by node and slot.
pub type Facts = HashMap<(NodeId, String), Anchor>;

/// Applies one change to the facts. The facts of the change's node must all be there. A
/// [`Change::DropTree`] ends the facts of its own node only; the nodes below are the store's work.
pub(super) fn apply(facts: &mut Facts, change: Change) {
    let (new, ends) = match change {
        Change::Set(a) => (a, false),
        Change::End(a) => (a, true),
        Change::DropTree(node) => return facts.retain(|(n, _), _| *n != node),
    };
    let (node, slot) = (new.node, new.slot.clone());
    let in_trash = facts
        .get(&(node, PARENT.to_owned()))
        .is_some_and(|p| p.event == EventType::NodeTrashed);
    let place = (slot == PARENT).then_some(new.event);
    if place == Some(EventType::NodeRestored) {
        facts.retain(|(n, s), a| {
            *n != node || !(s.contains(EARLIER) || a.event == EventType::GrantRemoved)
        });
    }
    // The place before the trash, and each state of a grant before and in the trash.
    let keep = place == Some(EventType::NodeTrashed) || (in_trash && slot.starts_with(GRANT));
    let key = (node, slot);
    let mut earlier = false;
    if let Some(mut old) = facts.remove(&key)
        && keep
    {
        old.slot = format!("{}{EARLIER}{}", old.slot, old.seq);
        old.parent = None;
        facts.insert((node, old.slot.clone()), old);
        earlier = true;
    }
    if !ends || earlier {
        facts.insert(key, new);
    }
}

/// Only the named keys of `data`.
fn only(data: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = data.get(*k) {
            out.insert((*k).to_owned(), v.clone());
        }
    }
    Value::Object(out)
}

/// What the deletion of `entry` changes in the anchors.
pub fn changes(entry: &JournalEntry) -> Vec<Change> {
    let Some(node) = entry.node_id else {
        return Vec::new();
    };
    let set = |slot: String, parent, data| {
        Change::Set(Anchor {
            node,
            slot,
            seq: entry.seq,
            event: entry.event,
            at: entry.at,
            parent,
            data,
        })
    };
    let d = &entry.data;
    let mut out = Vec::new();
    match entry.event {
        EventType::NodePurged => out.push(Change::DropTree(node)),
        e if PARENT_EVENTS.contains(&e) => {
            let keys = [
                "parent_id",
                "new_parent_id",
                "old_parent_id",
                "link_kind",
                "link_target",
            ];
            out.push(set(PARENT.into(), parent_after(entry), only(d, &keys)));
            if d["link_kind"].as_str() == Some("member") {
                let data = only(d, &["link_kind", "link_target"]);
                out.push(set(MEMBER_LINK.into(), None, data));
            }
        }
        EventType::GrantAdded | EventType::GrantUpdated | EventType::GrantRemoved => {
            if let Some(id) = d["grant_id"].as_str() {
                let slot = format!("{GRANT}{id}");
                // Only a grant to a user counts for the past (`feed::Memo::grant_states`); an
                // address never gets an anchor.
                if entry.event != EventType::GrantRemoved
                    && d["grantee"]["type"].as_str() == Some("user")
                {
                    let mut data = only(d, &["grant_id", "role", "new_role"]);
                    data["grantee"] = only(&d["grantee"], &["type", "id"]);
                    out.push(set(slot, None, data));
                } else {
                    // The feed reads the end of a grant from the type, whatever ended it.
                    out.push(Change::End(Anchor {
                        node,
                        slot,
                        seq: entry.seq,
                        event: EventType::GrantRemoved,
                        at: entry.at,
                        parent: None,
                        data: only(d, &["grant_id"]),
                    }));
                }
            }
        }
        EventType::ProjectPublicationChanged => {
            let mut data = only(d, &["audience"]);
            data["items"] = d["items"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|i| only(i, &["node_id", "kind"]))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
                .into();
            out.push(set(PUBLICATION.into(), None, data));
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::UserId;
    use serde_json::json;

    fn entry(event: EventType, data: Value) -> JournalEntry {
        JournalEntry {
            tenant_id: TenantId::new(),
            seq: 7,
            node_id: Some(NodeId::new()),
            revision: Some(1),
            event,
            actor: Actor::user(UserId::new()),
            at: crate::now(),
            data,
        }
    }

    /// Names, addresses, labels and the actor never reach an anchor.
    #[test]
    fn an_anchor_holds_ids_and_roles_only() {
        let secret = "maria.tamm";
        let id = Uuid::now_v7();
        let user = Uuid::now_v7();
        let cases = [
            entry(
                EventType::NodeCreated,
                json!({ "parent_id": id, "name": secret, "kind": "link", "link_kind": "member",
                        "link_target": id, "note": secret }),
            ),
            entry(
                EventType::NodeMoved,
                json!({ "old_parent_id": id, "new_parent_id": id, "old_name": secret,
                        "new_name": secret }),
            ),
            entry(
                EventType::NodeRenamed,
                json!({ "parent_id": id, "old_name": secret, "new_name": secret }),
            ),
            entry(
                EventType::GrantAdded,
                json!({ "grant_id": id, "role": "view", "message": secret,
                        "grantee": { "type": "user", "id": user, "name": secret } }),
            ),
            entry(
                EventType::GrantAdded,
                json!({ "grant_id": id, "role": "view",
                        "grantee": { "type": "email", "email": secret } }),
            ),
            entry(
                EventType::ProjectPublicationChanged,
                json!({ "audience": "signed_in", "title": secret,
                        "items": [{ "node_id": id, "kind": "app", "name": secret }] }),
            ),
        ];
        for e in cases {
            for c in changes(&e) {
                assert!(!format!("{c:?}").contains(secret), "{c:?}");
                if let Change::Set(a) | Change::End(a) = c {
                    let back = a.into_entry(e.tenant_id);
                    assert_eq!(back.actor.actor.id.0, Uuid::nil());
                    assert_eq!(back.actor.on_behalf_of, None);
                }
            }
        }
    }

    #[test]
    fn a_removed_grant_and_an_email_grant_leave_no_anchor() {
        let id = Uuid::now_v7();
        for (event, kind) in [
            (EventType::GrantRemoved, "user"),
            (EventType::GrantAdded, "email"),
            (EventType::GrantAdded, "tenant_members"),
        ] {
            let e = entry(
                event,
                json!({ "grant_id": id, "grantee": { "type": kind } }),
            );
            let end = Anchor {
                node: e.node_id.unwrap(),
                slot: format!("grant:{id}"),
                seq: e.seq,
                event: EventType::GrantRemoved,
                at: e.at,
                parent: None,
                data: json!({ "grant_id": id }),
            };
            assert_eq!(changes(&e), vec![Change::End(end.clone())]);
            // Without an earlier state, in the trash or not, nothing stays.
            for place in [EventType::NodeCreated, EventType::NodeTrashed] {
                let mut facts = Facts::new();
                let mut placed = entry(place, json!({ "parent_id": id }));
                placed.node_id = e.node_id;
                for c in changes(&placed) {
                    apply(&mut facts, c);
                }
                apply(&mut facts, Change::End(end.clone()));
                assert!(facts.values().all(|a| a.slot == PARENT), "{facts:?}");
            }
        }
    }

    /// While a node is in the trash, its place before the trash, every state of its grants and
    /// their end stay; before the trash and after a restore only the newest does.
    #[test]
    fn the_facts_before_a_trash_stay_until_the_restore() {
        let (node, folder, user) = (NodeId::new(), NodeId::new(), Uuid::now_v7());
        let id = Uuid::now_v7();
        let mut facts = Facts::new();
        let mut seq = 0;
        let mut add = |facts: &mut Facts, event, data| {
            seq += 1;
            let mut e = entry(event, data);
            (e.node_id, e.seq) = (Some(node), seq);
            for c in changes(&e) {
                apply(facts, c);
            }
            let mut slots: Vec<_> = facts.keys().map(|(_, s)| s.clone()).collect();
            slots.sort();
            slots
        };
        let grant = |role: &str| json!({ "grant_id": id, "role": role, "grantee": { "type": "user", "id": user } });
        let updated = |role: &str| json!({ "grant_id": id, "old_role": "view", "new_role": role, "grantee": { "type": "user", "id": user } });
        let place = json!({ "parent_id": folder });
        let g = format!("grant:{id}");
        add(&mut facts, EventType::NodeCreated, place.clone());
        add(&mut facts, EventType::GrantAdded, grant("view"));
        assert_eq!(
            add(&mut facts, EventType::GrantUpdated, updated("edit")),
            [g.clone(), "parent".into()]
        );
        add(&mut facts, EventType::NodeTrashed, place.clone());
        add(&mut facts, EventType::GrantUpdated, updated("manage"));
        assert_eq!(
            add(&mut facts, EventType::GrantRemoved, grant("manage")),
            [
                g.clone(),
                format!("{g}@3"),
                format!("{g}@5"),
                "parent".into(),
                "parent@1".into()
            ]
        );
        // The end says so, and names no person.
        let end = &facts[&(node, g.clone())];
        assert_eq!(
            (end.event, &end.data),
            (EventType::GrantRemoved, &json!({ "grant_id": id }))
        );
        // Only the slot `parent` names the folder in the column (a check of the table).
        assert!(
            facts
                .values()
                .all(|a| a.parent.is_none() || a.slot == PARENT)
        );
        assert_eq!(add(&mut facts, EventType::NodeRestored, place), ["parent"]);
        // The longest slot fits the column (64).
        assert!(format!("{g}@{}", i64::MAX).len() <= 64);
    }

    /// Every event that the feed looks up in the past leaves an anchor.
    #[test]
    fn the_events_of_the_feed_lookups_are_covered() {
        for e in PARENT_EVENTS {
            let c = changes(&entry(*e, json!({ "parent_id": Uuid::now_v7() })));
            assert!(
                matches!(&c[..], [Change::Set(a)] if a.slot == PARENT),
                "{e:?}"
            );
        }
        assert!(changes(&entry(EventType::VersionCreated, json!({}))).is_empty());
    }
}
