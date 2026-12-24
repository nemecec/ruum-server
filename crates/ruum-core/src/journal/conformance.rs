//! The conformance suite of the journal: the same cases against [`MemoryJournal`] and the
//! Postgres journal ([`postgres::append`] + [`PgJournal`]).

use super::memory::MemoryJournal;
use super::postgres::{self, PgJournal};
use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::ids::{PrincipalId, UserId};
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

#[async_trait]
trait Harness: Send + Sync {
    async fn tenant(&self) -> TenantId;
    async fn append(&self, ctx: &Context, entry: NewEntry) -> JournalEntry;
    async fn prune_before(&self, tenant: TenantId, seq: i64);
    fn journal(&self) -> Arc<dyn Journal>;
    /// Writes an entry of a type that this release does not know, as a newer release would
    /// (backlog P-57). Returns its `seq`.
    async fn append_as_newer_release(
        &self,
        ctx: &Context,
        node: Option<NodeId>,
        type_name: &str,
        data: serde_json::Value,
    ) -> i64;
}

struct Memory(Arc<MemoryJournal>);

#[async_trait]
impl Harness for Memory {
    async fn tenant(&self) -> TenantId {
        TenantId::new()
    }
    async fn append(&self, ctx: &Context, entry: NewEntry) -> JournalEntry {
        self.0.append(ctx, entry).unwrap()
    }
    async fn prune_before(&self, tenant: TenantId, seq: i64) {
        self.0.prune_before(tenant, seq);
    }
    fn journal(&self) -> Arc<dyn Journal> {
        self.0.clone()
    }
    async fn append_as_newer_release(
        &self,
        ctx: &Context,
        node: Option<NodeId>,
        type_name: &str,
        data: serde_json::Value,
    ) -> i64 {
        self.0.append_as_newer_release(ctx, node, type_name, data)
    }
}

struct Pg(PgPool);

#[async_trait]
impl Harness for Pg {
    async fn tenant(&self) -> TenantId {
        let id = TenantId::new();
        let mut tx = postgres::begin_tenant(&self.0, id).await.unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'Test', 'team', 'user', $2)",
        )
        .bind(id.0)
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }
    async fn append(&self, ctx: &Context, entry: NewEntry) -> JournalEntry {
        let mut tx = postgres::begin_tenant(&self.0, ctx.tenant).await.unwrap();
        let e = postgres::append(&mut tx, ctx, entry).await.unwrap();
        tx.commit().await.unwrap();
        e
    }
    async fn prune_before(&self, tenant: TenantId, seq: i64) {
        let mut tx = postgres::begin_tenant(&self.0, tenant).await.unwrap();
        // The retention itself, with entries that are old enough.
        let old = OffsetDateTime::UNIX_EPOCH;
        sqlx::query("update journal set at = $3 where tenant_id = $1 and seq < $2")
            .bind(tenant.0)
            .bind(seq)
            .bind(old)
            .execute(&mut *tx)
            .await
            .unwrap();
        let cutoff = old + time::Duration::days(1);
        while postgres::expire_batch(&mut tx, tenant, cutoff, 2)
            .await
            .unwrap()
            > 0
        {}
        // The nodes below purged folders, in small steps.
        while postgres::drop_purged_batch(&mut tx, tenant, 1)
            .await
            .unwrap()
            .1
        {}
        tx.commit().await.unwrap();
    }
    fn journal(&self) -> Arc<dyn Journal> {
        Arc::new(PgJournal::new(self.0.clone()))
    }
    async fn append_as_newer_release(
        &self,
        ctx: &Context,
        node: Option<NodeId>,
        type_name: &str,
        data: serde_json::Value,
    ) -> i64 {
        let mut tx = postgres::begin_tenant(&self.0, ctx.tenant).await.unwrap();
        let seq = postgres::append_as_newer_release(&mut tx, ctx, node, type_name, data)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        seq
    }
}

fn user_ctx(tenant: TenantId) -> Context {
    Context {
        tenant,
        actor: Actor::user(UserId::new()),
        scope: None,
        idempotency_key: None,
    }
}

fn agent_ctx(tenant: TenantId, owner: UserId) -> Context {
    Context {
        tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: PrincipalId::new(),
            },
            on_behalf_of: Some(owner),
        },
        scope: None,
        idempotency_key: None,
    }
}

fn created(node: NodeId, parent: NodeId) -> NewEntry {
    NewEntry {
        node_id: Some(node),
        revision: Some(1),
        event: EventType::NodeCreated,
        data: json!({ "parent_id": parent, "name": "a.txt", "kind": "file" }),
    }
}

fn moved(node: NodeId, from: NodeId, to: NodeId) -> NewEntry {
    NewEntry {
        node_id: Some(node),
        revision: Some(2),
        event: EventType::NodeMoved,
        data: json!({
            "old_parent_id": from, "new_parent_id": to, "old_name": "a.txt", "new_name": "a.txt"
        }),
    }
}

fn code(e: Error) -> ErrorCode {
    e.to_api().code
}

async fn an_empty_journal(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let j = h.journal();
    assert_eq!(j.latest_seq(&ctx).await.unwrap(), 0);
    let page = j.read(&ctx, None, 10).await.unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.next_cursor, Some(encode_cursor(0)));
    assert!(j.read(&ctx, Some(0), 10).await.unwrap().items.is_empty());
    assert_eq!(
        code(j.read(&ctx, Some(1), 10).await.unwrap_err()),
        ErrorCode::CursorExpired
    );
}

async fn appends_get_gapless_seqs_and_keep_both_principals(h: &dyn Harness) {
    let t = h.tenant().await;
    let owner = UserId::new();
    let user = user_ctx(t);
    let agent = agent_ctx(t, owner);
    let (root, node) = (NodeId::new(), NodeId::new());
    let a = h.append(&user, created(node, root)).await;
    let b = h.append(&agent, moved(node, root, root)).await;
    let c = h
        .append(
            &agent,
            NewEntry {
                node_id: None,
                revision: None,
                event: EventType::NodeSharingUpdated,
                data: json!({ "old_editors_can_share": null, "new_editors_can_share": false }),
            },
        )
        .await;
    assert_eq!((a.seq, b.seq, c.seq), (1, 2, 3));
    assert_eq!(b.actor, agent.actor);
    assert_eq!(b.actor.on_behalf_of, Some(owner));

    let j = h.journal();
    assert_eq!(j.latest_seq(&user).await.unwrap(), 3);
    let all = j.read(&user, None, 100).await.unwrap();
    assert_eq!(
        all.items.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(all.next_cursor, Some(encode_cursor(3)));
    let read_b = &all.items[1];
    assert_eq!(read_b.tenant_id, t);
    assert_eq!(read_b.node_id, Some(node));
    assert_eq!(read_b.revision, Some(2));
    assert_eq!(read_b.event, EventType::NodeMoved);
    assert_eq!(read_b.actor, agent.actor);
    assert_eq!(read_b.data, b.data);
    assert!((read_b.at - b.at).abs() < time::Duration::milliseconds(1));
    assert_eq!(all.items[2].node_id, None);

    let page = j.read(&user, Some(1), 1).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].seq, 2);
    assert_eq!(page.next_cursor, Some(encode_cursor(2)));
    let last = j.read(&user, Some(3), 10).await.unwrap();
    assert!(last.items.is_empty());
    assert_eq!(last.next_cursor, Some(encode_cursor(3)));
}

async fn tenants_are_apart(h: &dyn Harness) {
    let (ta, tb) = (h.tenant().await, h.tenant().await);
    let (a, b) = (user_ctx(ta), user_ctx(tb));
    h.append(&a, created(NodeId::new(), NodeId::new())).await;
    h.append(&a, created(NodeId::new(), NodeId::new())).await;
    let first_b = h.append(&b, created(NodeId::new(), NodeId::new())).await;
    assert_eq!(first_b.seq, 1, "seq grows per tenant");
    let j = h.journal();
    assert_eq!(j.latest_seq(&b).await.unwrap(), 1);
    let page = j.read(&b, None, 100).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.items.iter().all(|e| e.tenant_id == tb));
    // B cannot read A's positions beyond its own journal.
    assert_eq!(
        code(j.read(&b, Some(2), 10).await.unwrap_err()),
        ErrorCode::CursorExpired
    );
}

async fn old_cursors_expire(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    for _ in 0..5 {
        h.append(&ctx, created(NodeId::new(), NodeId::new())).await;
    }
    h.prune_before(t, 3).await;
    let j = h.journal();
    assert_eq!(
        code(j.read(&ctx, Some(1), 10).await.unwrap_err()),
        ErrorCode::CursorExpired
    );
    let from_start = j.read(&ctx, None, 10).await.unwrap();
    assert_eq!(from_start.items.first().map(|e| e.seq), Some(3));
    assert_eq!(j.read(&ctx, Some(2), 10).await.unwrap().items.len(), 3);
    // All entries pruned: only the newest position is still valid.
    h.prune_before(t, 100).await;
    assert!(j.read(&ctx, Some(5), 10).await.unwrap().items.is_empty());
    let empty = j.read(&ctx, None, 10).await.unwrap();
    assert!(empty.items.is_empty());
    assert_eq!(empty.next_cursor, Some(encode_cursor(5)));
    assert_eq!(
        code(j.read(&ctx, Some(4), 10).await.unwrap_err()),
        ErrorCode::CursorExpired
    );
}

/// Card ERASE-1: the retention keeps, per node, the facts that the feed looks up.
async fn the_retention_keeps_what_the_feed_looks_up(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let guest = UserId::new();
    let entry = |node: NodeId, event, data| NewEntry {
        node_id: Some(node),
        revision: Some(1),
        event,
        data,
    };
    let grant = |event, id: Uuid, role: &str| {
        let data =
            json!({ "grant_id": id, "role": role, "grantee": { "type": "user", "id": guest } });
        (event, data)
    };
    let (root, folder, file) = (NodeId::new(), NodeId::new(), NodeId::new());
    let (held, ended) = (Uuid::now_v7(), Uuid::now_v7());
    h.append(&ctx, created(folder, NodeId::new())).await;
    let place = h.append(&ctx, moved(folder, NodeId::new(), root)).await;
    h.append(&ctx, created(file, folder)).await;
    for (event, data) in [
        grant(EventType::GrantAdded, held, "manage"),
        grant(EventType::GrantAdded, ended, "edit"),
        grant(EventType::GrantRemoved, ended, "edit"),
    ] {
        h.append(&ctx, entry(folder, event, data)).await;
    }
    let last = h
        .append(&ctx, entry(file, EventType::VersionCreated, json!({})))
        .await;
    h.prune_before(t, last.seq).await;

    let j = h.journal();
    assert_eq!(j.read(&ctx, None, 10).await.unwrap().items.len(), 1);
    assert_eq!(
        j.last_parent(&ctx, file, last.seq).await.unwrap(),
        Some(folder)
    );
    assert_eq!(
        j.last_parent(&ctx, folder, i64::MAX).await.unwrap(),
        Some(root)
    );
    // The place counts from its own position, and only for its own tenant.
    assert_eq!(j.last_parent(&ctx, folder, place.seq).await.unwrap(), None);
    let other = user_ctx(h.tenant().await);
    assert_eq!(j.last_parent(&other, folder, i64::MAX).await.unwrap(), None);
    let grants = j
        .node_entries(&ctx, folder, i64::MAX, GRANT_EVENTS, 10)
        .await
        .unwrap();
    assert_eq!(grants.len(), 1, "{grants:?}");
    assert_eq!(
        grants[0].data,
        json!({ "grant_id": held, "role": "manage", "grantee": { "type": "user", "id": guest } })
    );
    // No person and no name is in what stays.
    let place = j
        .node_entries(&ctx, folder, i64::MAX, PARENT_EVENTS, 10)
        .await
        .unwrap();
    assert_eq!(place.len(), 1);
    assert_eq!(place[0].actor.actor.id.0, Uuid::nil());
    assert!(place[0].data.get("new_name").is_none());

    // The purge of the folder ends all of it, for the file inside too.
    let purge = h
        .append(&ctx, entry(folder, EventType::NodePurged, json!({})))
        .await;
    h.prune_before(t, purge.seq).await;
    assert_eq!(
        j.last_parent(&ctx, file, i64::MAX).await.unwrap(),
        Some(folder)
    );
    h.prune_before(t, purge.seq + 1).await;
    for node in [folder, file] {
        let left = j
            .node_entries(&ctx, node, i64::MAX, EventType::ALL, 10)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// Card ERASE-1: what the feed asks about the time before and in the trash stays while the node is
/// in the trash, also when a grant changes meanwhile, and goes with the restore.
async fn the_retention_keeps_the_access_before_a_trash(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (node, folder, id, guest) = (NodeId::new(), NodeId::new(), Uuid::now_v7(), UserId::new());
    let entry = |event, data| NewEntry {
        node_id: Some(node),
        revision: Some(1),
        event,
        data,
    };
    let grant = |role: &str| json!({ "grant_id": id, "role": role, "grantee": { "type": "user", "id": guest } });
    let updated = |role: &str| json!({ "grant_id": id, "old_role": "view", "new_role": role, "grantee": { "type": "user", "id": guest } });
    // A member link: its place before the trash and its target have the same position.
    let mut link = created(node, folder);
    link.data["link_kind"] = json!("member");
    link.data["link_target"] = json!(folder);
    h.append(&ctx, link).await;
    let added = h
        .append(&ctx, entry(EventType::GrantAdded, grant("view")))
        .await;
    let place = json!({ "parent_id": folder });
    let trash = h
        .append(&ctx, entry(EventType::NodeTrashed, place.clone()))
        .await;
    let up = h
        .append(&ctx, entry(EventType::GrantUpdated, updated("manage")))
        .await;
    h.append(&ctx, entry(EventType::GrantRemoved, grant("manage")))
        .await;
    let j = h.journal();
    // In one deletion or in several, the answers are those of the whole journal.
    for cut in [trash.seq, trash.seq + 1, up.seq + 1, i64::MAX] {
        h.prune_before(t, cut).await;
        let was = j.last_parent(&ctx, node, trash.seq).await.unwrap();
        assert_eq!(was, Some(folder), "{cut}");
        let grants = j
            .node_entries(&ctx, node, i64::MAX, GRANT_EVENTS, 10)
            .await
            .unwrap();
        let states: Vec<_> = grants
            .iter()
            .filter(|e| e.event != EventType::GrantRemoved)
            .map(|e| {
                let role = e.data.get("new_role").unwrap_or(&e.data["role"]);
                (e.seq, role.as_str().unwrap())
            })
            .collect();
        assert_eq!(states, [(up.seq, "manage"), (added.seq, "view")], "{cut}");
    }
    h.append(&ctx, entry(EventType::NodeRestored, place)).await;
    h.prune_before(t, i64::MAX).await;
    let left = j
        .node_entries(&ctx, node, i64::MAX, PARENT_EVENTS, 10)
        .await
        .unwrap();
    // The restore, and the target of the link.
    assert_eq!(left.len(), 2, "{left:?}");
    let grants = j
        .node_entries(&ctx, node, i64::MAX, GRANT_EVENTS, 10)
        .await
        .unwrap();
    assert!(grants.is_empty(), "{grants:?}");
}

/// A caller who sees nothing now: a guest whose access ended.
struct SeesNothing;

#[async_trait]
impl feed::FeedAccess for SeesNothing {
    async fn can_view(&self, _: NodeId) -> Result<bool> {
        Ok(false)
    }
    async fn ancestors(&self, _: NodeId) -> Result<Option<Vec<NodeId>>> {
        Ok(None)
    }
    async fn is_member(&self) -> Result<bool> {
        Ok(false)
    }
    async fn member_since(&self) -> Result<Option<time::OffsetDateTime>> {
        Ok(None)
    }
    async fn manager_since(&self) -> Result<Option<time::OffsetDateTime>> {
        Ok(None)
    }
}

/// Second review of ERASE-1: a grant that was removed while its node was in the trash has ended for
/// every later question, also when the retention deleted the removal and not yet the restore. The
/// feed of the guest names the first trash and no later one, of the node or of a node in it.
async fn a_grant_removed_in_the_trash_stays_removed(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (root, node, inside) = (NodeId::new(), NodeId::new(), NodeId::new());
    let (id, guest) = (Uuid::now_v7(), UserId::new());
    let as_guest = Context {
        actor: crate::actor::Actor::user(guest),
        ..user_ctx(t)
    };
    let add = async |node, event, data| {
        let revision = Some(1);
        let entry = NewEntry {
            node_id: Some(node),
            revision,
            event,
            data,
        };
        h.append(&ctx, entry).await.seq
    };
    let grant =
        json!({ "grant_id": id, "role": "view", "grantee": { "type": "user", "id": guest } });
    let (place, below) = (json!({ "parent_id": root }), json!({ "parent_id": node }));
    h.append(&ctx, created(node, root)).await;
    h.append(&ctx, created(inside, node)).await;
    add(node, EventType::GrantAdded, grant.clone()).await;
    let first = add(node, EventType::NodeTrashed, place.clone()).await;
    let removed = add(node, EventType::GrantRemoved, grant).await;
    let restored = add(node, EventType::NodeRestored, place.clone()).await;
    add(inside, EventType::NodeTrashed, below.clone()).await;
    add(inside, EventType::NodeRestored, below).await;
    add(node, EventType::NodeTrashed, place).await;

    let j = h.journal();
    let trashes = async |after: i64| -> Vec<i64> {
        let query = feed::ChangesQuery {
            after: Some(after),
            ..Default::default()
        };
        let page = feed::list_changes(j.as_ref(), &SeesNothing, &as_guest, query)
            .await
            .unwrap();
        let trashed = page
            .items
            .iter()
            .filter(|e| e.event == EventType::NodeTrashed);
        trashed.map(|e| e.seq).collect()
    };
    assert_eq!(trashes(0).await, [first]);
    // In several deletions: the trash, the removal, the restore.
    for cut in [first, removed, restored] {
        h.prune_before(t, cut + 1).await;
        assert!(trashes(cut).await.is_empty(), "{cut}");
    }
    // Nothing of the grant is left after the restore went.
    let grants = j.node_entries(&ctx, node, i64::MAX, GRANT_EVENTS, 10).await;
    assert!(grants.unwrap().is_empty());
}

/// Card ERASE-1: one entry, the creation of a member link, holds two facts (its place and its
/// target). A lookup of one entry finds both, before and after the link moves; and the purge of a
/// folder ends the facts of every level below it.
async fn a_member_link_keeps_its_place_and_its_target(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (folder, target) = (NodeId::new(), NodeId::new());
    // Several, so that no order of a map or a plan hides a lookup that finds the wrong one.
    let links: Vec<NodeId> = (0..8).map(|_| NodeId::new()).collect();
    for link in &links {
        let mut entry = created(*link, folder);
        entry.data["link_kind"] = json!("member");
        entry.data["link_target"] = json!(target);
        h.append(&ctx, entry).await;
    }
    let j = h.journal();
    let check = async |place: NodeId| {
        for link in &links {
            assert_eq!(
                j.last_parent(&ctx, *link, i64::MAX).await.unwrap(),
                Some(place)
            );
            let made = j
                .node_entries(&ctx, *link, i64::MAX, &[EventType::NodeCreated], 1)
                .await
                .unwrap();
            assert_eq!(made[0].data["link_target"], json!(target), "{made:?}");
        }
    };
    h.prune_before(t, i64::MAX).await;
    check(folder).await;
    let (top, middle) = (NodeId::new(), NodeId::new());
    h.append(&ctx, created(middle, top)).await;
    for link in &links {
        h.append(&ctx, moved(*link, folder, middle)).await;
    }
    h.prune_before(t, i64::MAX).await;
    check(middle).await;
    let purge = NewEntry {
        node_id: Some(top),
        revision: None,
        event: EventType::NodePurged,
        data: json!({}),
    };
    h.append(&ctx, purge).await;
    h.prune_before(t, i64::MAX).await;
    for node in links.iter().chain([&middle, &top]) {
        let left = j
            .node_entries(&ctx, *node, i64::MAX, EventType::ALL, 10)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// Card ERASE-1: an entry names the grant, and the address is kept once, next to the journal.
async fn an_entry_names_the_grant_and_not_the_address(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let node = NodeId::new();
    let (by_grant, by_role) = (Uuid::now_v7(), Uuid::now_v7());
    for (event, key, id, email) in [
        (
            EventType::GrantAdded,
            "grant_id",
            by_grant,
            "a@example.test",
        ),
        (
            EventType::AppRoleGranted,
            "role_grant_id",
            by_role,
            "b@example.test",
        ),
    ] {
        let written = h
            .append(
                &ctx,
                NewEntry {
                    node_id: Some(node),
                    revision: None,
                    event,
                    data: json!({ key: id, "grantee": { "type": "email", "email": email } }),
                },
            )
            .await;
        assert_eq!(written.data["grantee"], json!({ "type": "email" }));
    }
    let j = h.journal();
    let page = j.read(&ctx, None, 10).await.unwrap();
    let text = serde_json::to_string(&page.items).unwrap();
    assert!(!text.contains("example.test"), "{text}");
    let ids = [by_grant, by_role, Uuid::now_v7()];
    let known = j.grant_addresses(&ctx, &ids).await.unwrap();
    assert_eq!(known.len(), 2);
    assert_eq!(known[&by_grant], "a@example.test");
    assert_eq!(known[&by_role], "b@example.test");
    let other = user_ctx(h.tenant().await);
    assert!(j.grant_addresses(&other, &ids).await.unwrap().is_empty());
}

async fn the_last_parent_comes_from_the_entries(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (p, q, node) = (NodeId::new(), NodeId::new(), NodeId::new());
    let c = h.append(&ctx, created(node, p)).await;
    let m = h.append(&ctx, moved(node, p, q)).await;
    let purge = h
        .append(
            &ctx,
            NewEntry {
                node_id: Some(node),
                revision: None,
                event: EventType::NodePurged,
                data: json!({ "name": "a.txt", "subtree_count": 1 }),
            },
        )
        .await;
    let j = h.journal();
    assert_eq!(j.last_parent(&ctx, node, purge.seq).await.unwrap(), Some(q));
    assert_eq!(j.last_parent(&ctx, node, m.seq).await.unwrap(), Some(p));
    assert_eq!(j.last_parent(&ctx, node, c.seq).await.unwrap(), None);
    assert_eq!(
        j.last_parent(&user_ctx(h.tenant().await), node, 100)
            .await
            .unwrap(),
        None
    );
}

/// Many entries without a parent after the last move still leave the parent findable.
async fn the_last_parent_skips_entries_without_a_parent(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (p, q, node) = (NodeId::new(), NodeId::new(), NodeId::new());
    h.append(&ctx, created(node, p)).await;
    h.append(&ctx, moved(node, p, q)).await;
    for i in 0..30 {
        h.append(
            &ctx,
            NewEntry {
                node_id: Some(node),
                revision: Some(3 + i),
                event: EventType::TagAttached,
                data: json!({ "tag_id": Uuid::now_v7(), "tag_name": format!("t{i}") }),
            },
        )
        .await;
    }
    let last = h.append(&ctx, created(NodeId::new(), p)).await;
    assert_eq!(
        h.journal()
            .last_parent(&ctx, node, last.seq + 1)
            .await
            .unwrap(),
        Some(q)
    );
}

async fn node_entries_filter_by_node_type_and_seq(h: &dyn Harness) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (p, q, node) = (NodeId::new(), NodeId::new(), NodeId::new());
    let c = h.append(&ctx, created(node, p)).await;
    h.append(&ctx, created(NodeId::new(), p)).await;
    let m1 = h.append(&ctx, moved(node, p, q)).await;
    let m2 = h.append(&ctx, moved(node, q, p)).await;
    let j = h.journal();
    let seqs = |v: Vec<JournalEntry>| v.iter().map(|e| e.seq).collect::<Vec<_>>();
    let all = j
        .node_entries(&ctx, node, m2.seq + 1, PARENT_EVENTS, 10)
        .await
        .unwrap();
    assert_eq!(seqs(all), vec![m2.seq, m1.seq, c.seq]);
    let moves = j
        .node_entries(&ctx, node, m2.seq, &[EventType::NodeMoved], 10)
        .await
        .unwrap();
    assert_eq!(seqs(moves), vec![m1.seq]);
    let newest = j
        .node_entries(&ctx, node, m2.seq + 1, PARENT_EVENTS, 1)
        .await
        .unwrap();
    assert_eq!(seqs(newest), vec![m2.seq]);
    let other_tenant = user_ctx(h.tenant().await);
    assert!(
        j.node_entries(&other_tenant, node, 1000, PARENT_EVENTS, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn wait_for_wakes_on_append(h: Arc<dyn Harness>) {
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let j = h.journal();
    let start = std::time::Instant::now();
    assert!(
        !j.wait_for(&ctx, 0, Duration::from_millis(100))
            .await
            .unwrap()
    );
    assert!(start.elapsed() >= Duration::from_millis(90));

    let h2 = h.clone();
    let ctx2 = ctx.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        h2.append(&ctx2, created(NodeId::new(), NodeId::new()))
            .await;
    });
    let start = std::time::Instant::now();
    assert!(j.wait_for(&ctx, 0, Duration::from_secs(10)).await.unwrap());
    assert!(start.elapsed() < Duration::from_secs(5));
    writer.await.unwrap();
    // Already newer: returns at once.
    assert!(j.wait_for(&ctx, 0, Duration::from_secs(10)).await.unwrap());
}

/// The feed on this journal: a purge reaches an agent only when it saw the node. `/b` is
/// trashed, then the agent's user gets `manage` on the root, then `/b` is purged. An agent scoped
/// to `/b` with `edit` never saw it (in the trash only `manage` sees a node); with `manage` it
/// could restore it. Found by the property test of the feed; the feed reads the trash and grant
/// entries through `node_entries`, so both journals run it.
async fn the_feed_sends_a_purge_only_to_who_saw_the_node(h: &dyn Harness) {
    use super::feed::{ChangesQuery, FeedAccess, list_changes};
    use crate::authz::{Role, Scope};

    /// The agent sees nothing of the tree now (`/b` is gone, the root is outside its scope).
    struct Nothing;
    #[async_trait]
    impl FeedAccess for Nothing {
        async fn can_view(&self, _: NodeId) -> Result<bool> {
            Ok(false)
        }
        async fn ancestors(&self, _: NodeId) -> Result<Option<Vec<NodeId>>> {
            Ok(None)
        }
        async fn is_member(&self) -> Result<bool> {
            Ok(false)
        }
        async fn member_since(&self) -> Result<Option<time::OffsetDateTime>> {
            Ok(None)
        }
        async fn manager_since(&self) -> Result<Option<time::OffsetDateTime>> {
            self.member_since().await
        }
    }

    let t = h.tenant().await;
    let owner = user_ctx(t);
    let user = UserId::new();
    let (root, b) = (NodeId::new(), NodeId::new());
    h.append(&owner, created(b, root)).await;
    let trash = h
        .append(
            &owner,
            NewEntry {
                node_id: Some(b),
                revision: Some(2),
                event: EventType::NodeTrashed,
                data: json!({
                    "parent_id": root, "name": "b", "subtree_count": 1,
                    "purge_after": "2026-12-06T00:00:00Z"
                }),
            },
        )
        .await;
    h.append(
        &owner,
        NewEntry {
            node_id: Some(root),
            revision: Some(1),
            event: EventType::GrantAdded,
            data: json!({
                "grant_id": Uuid::now_v7(), "grantee": { "type": "user", "id": user },
                "role": "manage"
            }),
        },
    )
    .await;
    let purge = h
        .append(
            &owner,
            NewEntry {
                node_id: Some(b),
                revision: None,
                event: EventType::NodePurged,
                data: json!({ "name": "b", "subtree_count": 1, "reason": "by_request" }),
            },
        )
        .await;
    let j = h.journal();
    for (max_role, want) in [(Role::Edit, vec![]), (Role::Manage, vec![purge.seq])] {
        let mut agent = agent_ctx(t, user);
        agent.scope = Some(Scope {
            subtree: Some(b),
            max_role,
            expires_at: None,
        });
        let query = ChangesQuery {
            after: Some(trash.seq),
            ..Default::default()
        };
        let page = list_changes(j.as_ref(), &Nothing, &agent, query)
            .await
            .unwrap();
        let got: Vec<i64> = page.items.iter().map(|e| e.seq).collect();
        assert_eq!(got, want, "{max_role:?}");
    }
}

/// The feed on this journal, decision 0002-6: access that began after the trash never reveals
/// the node. `/a/c` is renamed and trashed, then the guest gets `view` on `/a`, then `c` is
/// purged. The guest sees the old place `/a` now, but gets nothing about `c`.
async fn the_feed_keeps_a_trash_from_access_that_began_after_it(h: &dyn Harness) {
    use super::feed::{ChangesQuery, FeedAccess, list_changes};

    /// A guest who sees only `/a`, now.
    struct SeesOnly(NodeId);
    #[async_trait]
    impl FeedAccess for SeesOnly {
        async fn can_view(&self, n: NodeId) -> Result<bool> {
            Ok(n == self.0)
        }
        async fn ancestors(&self, _: NodeId) -> Result<Option<Vec<NodeId>>> {
            Ok(None)
        }
        async fn is_member(&self) -> Result<bool> {
            Ok(false)
        }
        async fn member_since(&self) -> Result<Option<time::OffsetDateTime>> {
            Ok(None)
        }
        async fn manager_since(&self) -> Result<Option<time::OffsetDateTime>> {
            self.member_since().await
        }
    }

    let t = h.tenant().await;
    let owner = user_ctx(t);
    let guest = user_ctx(t);
    let user = guest.actor.effective_user().unwrap();
    let (root, a, c) = (NodeId::new(), NodeId::new(), NodeId::new());
    let start = h.append(&owner, created(a, root)).await;
    h.append(&owner, created(c, a)).await;
    let entry = |node, revision, event, data| NewEntry {
        node_id: Some(node),
        revision,
        event,
        data,
    };
    h.append(
        &owner,
        entry(
            c,
            Some(2),
            EventType::NodeRenamed,
            json!({ "parent_id": a, "old_name": "a.txt", "new_name": "c.txt" }),
        ),
    )
    .await;
    h.append(
        &owner,
        entry(
            c,
            Some(3),
            EventType::NodeTrashed,
            json!({
                "parent_id": a, "name": "c.txt", "subtree_count": 1,
                "purge_after": "2026-12-06T00:00:00Z"
            }),
        ),
    )
    .await;
    let g = h
        .append(
            &owner,
            entry(
                a,
                Some(2),
                EventType::GrantAdded,
                json!({
                    "grant_id": Uuid::now_v7(), "grantee": { "type": "user", "id": user },
                    "role": "view"
                }),
            ),
        )
        .await;
    h.append(
        &owner,
        entry(
            c,
            None,
            EventType::NodePurged,
            json!({ "name": "c.txt", "subtree_count": 1, "reason": "by_request" }),
        ),
    )
    .await;
    let j = h.journal();
    let query = ChangesQuery {
        after: Some(start.seq + 1),
        ..Default::default()
    };
    let page = list_changes(j.as_ref(), &SeesOnly(a), &guest, query)
        .await
        .unwrap();
    let got: Vec<i64> = page.items.iter().map(|e| e.seq).collect();
    assert_eq!(got, vec![g.seq], "only the grant on /a");
}

/// Backlog P-57, design 12.7: during a rolling deploy a newer release writes a type that this
/// (older) release does not know. Reading the journal, the node entries and the changes feed
/// never fail on it: the entry comes in the generic shape (the type as written, `data` empty)
/// and follows the visibility rules of any entry on its node.
async fn an_old_reader_passes_a_new_type_on(h: &dyn Harness) {
    use super::feed::{ChangesQuery, FeedAccess, list_changes};

    /// A caller who sees the given nodes now, and is a member or not.
    struct Sees(Vec<NodeId>, bool);
    #[async_trait]
    impl FeedAccess for Sees {
        async fn can_view(&self, n: NodeId) -> Result<bool> {
            Ok(self.0.contains(&n))
        }
        async fn ancestors(&self, _: NodeId) -> Result<Option<Vec<NodeId>>> {
            Ok(Some(Vec::new()))
        }
        async fn is_member(&self) -> Result<bool> {
            Ok(self.1)
        }
        async fn member_since(&self) -> Result<Option<time::OffsetDateTime>> {
            Ok(self.1.then_some(time::OffsetDateTime::UNIX_EPOCH))
        }
        async fn manager_since(&self) -> Result<Option<time::OffsetDateTime>> {
            self.member_since().await
        }
    }

    const NEW_TYPE: &str = "app.from_a_newer_release";
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    let (root, a, hidden) = (NodeId::new(), NodeId::new(), NodeId::new());
    let first = h.append(&ctx, created(a, root)).await;
    let new_on_a = h
        .append_as_newer_release(
            &ctx,
            Some(a),
            NEW_TYPE,
            json!({ "secret_name": "DB_PASSWORD", "parent_id": hidden }),
        )
        .await;
    let new_on_hidden = h
        .append_as_newer_release(&ctx, Some(hidden), NEW_TYPE, json!({ "x": 1 }))
        .await;
    let new_tenant_level = h
        .append_as_newer_release(&ctx, None, "tenant.from_a_newer_release", json!({}))
        .await;
    let last = h.append(&ctx, moved(a, root, root)).await;
    let j = h.journal();

    // The journal reads every entry, in order; the unknown ones in the generic shape.
    let page = j.read(&ctx, None, 100).await.unwrap();
    let seqs: Vec<i64> = page.items.iter().map(|e| e.seq).collect();
    assert_eq!(
        seqs,
        vec![
            first.seq,
            new_on_a,
            new_on_hidden,
            new_tenant_level,
            last.seq
        ]
    );
    let unknown = &page.items[1];
    assert_eq!(unknown.event, EventType::Unknown(NEW_TYPE));
    assert_eq!(unknown.node_id, Some(a));
    assert_eq!(unknown.actor, ctx.actor);
    assert_eq!(unknown.data, json!({}));
    assert_eq!(page.items[3].event.as_str(), "tenant.from_a_newer_release");
    assert_eq!(page.items[4].event, EventType::NodeMoved);
    // A page of only unknown entries moves the cursor past them.
    let one = j.read(&ctx, Some(first.seq), 1).await.unwrap();
    assert_eq!(one.items.len(), 1);
    assert_eq!(one.next_cursor, Some(encode_cursor(new_on_a)));
    // The node entries and the last parent skip a type they do not ask for.
    let parents = j
        .node_entries(&ctx, a, i64::MAX, PARENT_EVENTS, 10)
        .await
        .unwrap();
    assert_eq!(
        parents.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![last.seq, first.seq]
    );
    assert_eq!(j.last_parent(&ctx, a, last.seq).await.unwrap(), Some(root));

    // The changes feed: the entry on a node the caller sees, in the generic shape, and the
    // tenant-level entry for a member; never the entry on a node the caller does not see.
    let page = list_changes(
        j.as_ref(),
        &Sees(vec![root, a], true),
        &ctx,
        ChangesQuery::default(),
    )
    .await
    .unwrap();
    let got: Vec<i64> = page.items.iter().map(|e| e.seq).collect();
    assert_eq!(got, vec![first.seq, new_on_a, new_tenant_level, last.seq]);
    assert!(page.resync.is_empty());
    let wire = serde_json::to_value(&page).unwrap();
    assert_eq!(wire["items"][1]["type"], NEW_TYPE);
    assert_eq!(wire["items"][1]["data"], json!({}));
    assert_eq!(wire["items"][2]["type"], "tenant.from_a_newer_release");
    assert_eq!(wire["items"][2]["node_id"], serde_json::Value::Null);
    // A guest who sees nothing gets an empty page, and the cursor moves on.
    let page = list_changes(
        j.as_ref(),
        &Sees(Vec::new(), false),
        &ctx,
        ChangesQuery {
            after: Some(first.seq),
            limit: Some(3),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.next_cursor, encode_cursor(new_tenant_level).0);
}

async fn run_all(h: Arc<dyn Harness>) {
    an_empty_journal(h.as_ref()).await;
    appends_get_gapless_seqs_and_keep_both_principals(h.as_ref()).await;
    tenants_are_apart(h.as_ref()).await;
    old_cursors_expire(h.as_ref()).await;
    the_retention_keeps_what_the_feed_looks_up(h.as_ref()).await;
    the_retention_keeps_the_access_before_a_trash(h.as_ref()).await;
    a_grant_removed_in_the_trash_stays_removed(h.as_ref()).await;
    a_member_link_keeps_its_place_and_its_target(h.as_ref()).await;
    an_entry_names_the_grant_and_not_the_address(h.as_ref()).await;
    the_last_parent_comes_from_the_entries(h.as_ref()).await;
    the_last_parent_skips_entries_without_a_parent(h.as_ref()).await;
    node_entries_filter_by_node_type_and_seq(h.as_ref()).await;
    the_feed_sends_a_purge_only_to_who_saw_the_node(h.as_ref()).await;
    the_feed_keeps_a_trash_from_access_that_began_after_it(h.as_ref()).await;
    an_old_reader_passes_a_new_type_on(h.as_ref()).await;
    wait_for_wakes_on_append(h).await;
}

#[tokio::test]
async fn memory_journal_conforms() {
    run_all(Arc::new(Memory(Arc::default()))).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_journal_conforms(pool: PgPool) {
    run_all(Arc::new(Pg(pool))).await;
}

/// A change that rolls back leaves no entry and no gap in `seq`.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_append_rolls_back_with_the_change(pool: PgPool) {
    let h = Pg(pool.clone());
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    h.append(&ctx, created(NodeId::new(), NodeId::new())).await;

    let mut tx = postgres::begin_tenant(&pool, t).await.unwrap();
    let lost = postgres::append(&mut tx, &ctx, created(NodeId::new(), NodeId::new()))
        .await
        .unwrap();
    assert_eq!(lost.seq, 2);
    tx.rollback().await.unwrap();

    let next = h.append(&ctx, created(NodeId::new(), NodeId::new())).await;
    assert_eq!(next.seq, 2);
    let j = PgJournal::new(pool);
    let page = j.read(&ctx, None, 10).await.unwrap();
    assert_eq!(
        page.items.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2]
    );
}

/// Two transactions of one tenant that append at the same time get different `seq`s: the
/// counter row lock orders them.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_concurrent_appends_do_not_collide(pool: PgPool) {
    let h = Arc::new(Pg(pool.clone()));
    let t = h.tenant().await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let h = h.clone();
        tasks.push(tokio::spawn(async move {
            h.append(&user_ctx(t), created(NodeId::new(), NodeId::new()))
                .await
                .seq
        }));
    }
    let mut seqs = Vec::new();
    for task in tasks {
        seqs.push(task.await.unwrap());
    }
    seqs.sort();
    assert_eq!(seqs, (1..=8).collect::<Vec<_>>());
}

/// Card ERASE-1: entries that the retention deletes between the two reads of a page give
/// `cursor_expired`, never a page that leaves them out without a word.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_read_during_the_retention_never_skips(pool: PgPool) {
    let h = Pg(pool.clone());
    let t = h.tenant().await;
    let ctx = user_ctx(t);
    for _ in 0..6 {
        h.append(&ctx, created(NodeId::new(), NodeId::new())).await;
    }
    let pause = Arc::new(tokio::sync::Barrier::new(2));
    let read = tokio::spawn(postgres::tests::PAUSE.scope(pause.clone(), {
        let (j, ctx) = (PgJournal::new(pool), ctx.clone());
        async move { j.read(&ctx, Some(1), 10).await }
    }));
    pause.wait().await;
    h.prune_before(t, 5).await;
    pause.wait().await;
    let e = read.await.unwrap().unwrap_err();
    assert_eq!(code(e), ErrorCode::CursorExpired);
}

/// The tenant filters of the two tables next to the journal, without forced row-level security (it
/// would hide a missing filter): card ERASE-1.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_kept_facts_and_addresses_filter_by_tenant(pool: PgPool) {
    for table in ["journal_addresses", "journal_anchors", "journal"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table {table} no force row level security"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let h = Pg(pool);
    an_entry_names_the_grant_and_not_the_address(&h).await;
    the_retention_keeps_what_the_feed_looks_up(&h).await;
}
