//! Two changes of the tree at the same time (card TREE-1: AUTHZ-2, FILES-3, FILES-7, FILES-8,
//! backlog T-211), and the repair of what they left before.
//!
//! The memory store makes one change at a time, so only the races between a check and its change
//! exist there; the tests of two transactions run on Postgres alone.

use super::*;
use crate::authz::{ConsistencyToken, Relationship};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;

/// An engine that stops one call and waits until the test lets it go.
struct Gate {
    inner: Arc<MemoryAuthz>,
    /// The permission (or `read`) and the object of the call to stop; taken by that call.
    at: Mutex<Option<(&'static str, ObjectRef)>>,
    entered: Notify,
    release: Notify,
    /// The permission of the bulk check to stop; taken by that call.
    bulk: Mutex<Option<&'static str>>,
    /// The engine refuses a touch whose text has this word.
    refuse: Mutex<Option<&'static str>>,
}

impl Gate {
    fn new(w: &World) -> Arc<Self> {
        Arc::new(Self {
            inner: w.authz.clone(),
            at: Mutex::new(None),
            bulk: Mutex::new(None),
            entered: Notify::new(),
            release: Notify::new(),
            refuse: Mutex::new(None),
        })
    }

    fn stop_at(&self, call: &'static str, node: NodeId) {
        *self.at.lock().unwrap() = Some((call, ObjectRef::node(node)));
    }

    async fn pass(&self, call: &str, object: &ObjectRef) {
        let stop = {
            let mut at = self.at.lock().unwrap();
            let hit = at.as_ref().is_some_and(|(c, o)| *c == call && o == object);
            if hit {
                *at = None;
            }
            hit
        };
        if stop {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }
}

#[async_trait]
impl Authz for Gate {
    async fn find(
        &self,
        object_type: &str,
        object_id: Option<&str>,
        relation: &str,
        subject: &SubjectRef,
        limit: u32,
    ) -> Result<Vec<Relationship>> {
        self.inner
            .find(object_type, object_id, relation, subject, limit)
            .await
    }
    async fn check(
        &self,
        subject: &SubjectRef,
        permission: &str,
        object: &ObjectRef,
        at_least: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        self.pass(permission, object).await;
        self.inner
            .check(subject, permission, object, at_least)
            .await
    }
    async fn check_bulk(
        &self,
        subject: &SubjectRef,
        permission: &str,
        objects: &[ObjectRef],
    ) -> Result<Vec<bool>> {
        let stop = self
            .bulk
            .lock()
            .unwrap()
            .take_if(|p| *p == permission)
            .is_some();
        if stop {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.check_bulk(subject, permission, objects).await
    }
    async fn write(&self, updates: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
        let refuse = *self.refuse.lock().unwrap();
        let bad = |u: &RelationshipUpdate| {
            matches!(u, RelationshipUpdate::Touch(r)
                if refuse.is_some_and(|word| r.to_string().contains(word)))
        };
        if updates.iter().any(bad) {
            return Err(Error::EngineRefused("refused by the test".into()));
        }
        self.inner.write(updates).await
    }
    async fn read(&self, object: &ObjectRef) -> Result<Vec<Relationship>> {
        self.pass("read", object).await;
        self.inner.read(object).await
    }
}

/// An operation of these tests with more items than this is large (`large`).
const LARGE: usize = 20;

async fn memory_world() -> (World, Arc<Gate>, Arc<dyn NodeStore>) {
    let w = World::new();
    w.seed().await;
    let gate = Gate::new(&w);
    let nodes = memory::MemoryNodeStore::new(gate.clone(), Arc::new(MemoryJournal::default()));
    nodes.set_tenants(w.tenants.clone());
    nodes.root_created(&tenant(w.a, w.root), w.owner);
    nodes.root_created(&tenant(w.b, w.root_b), w.owner_b);
    nodes.large_turns().set_from(LARGE);
    (w, gate, Arc::new(nodes))
}

async fn postgres_world(pool: &PgPool) -> (World, Arc<Gate>, Arc<dyn NodeStore>) {
    let w = World::new();
    w.seed().await;
    seed_pg(pool, &w).await;
    let gate = Gate::new(&w);
    let nodes = postgres::PgNodeStore::new(pool.clone(), gate.clone());
    nodes.large_turns().set_from(LARGE);
    (w, gate, Arc::new(nodes))
}

async fn make(s: &Arc<dyn NodeStore>, ctx: &Context, req: NewNode) -> NodeId {
    s.create(ctx, req).await.unwrap().value.id
}

fn to(parent: NodeId, name: Option<&str>) -> MoveRequest {
    MoveRequest {
        parent_id: parent,
        name: name.map(str::to_string),
        on_conflict: OnConflict::Rename,
        if_revision: None,
    }
}

/// The tuples of `relation` on a node in the engine.
async fn tuples_of(w: &World, node: NodeId, relation: &str) -> Vec<Relationship> {
    let mut v = w.authz.read(&ObjectRef::node(node)).await.unwrap();
    v.retain(|r| r.relation == relation);
    v
}

/// A move whose node another move took elsewhere after the checks is refused, and the graph has
/// the one parent of the row.
async fn a_second_move_is_refused(w: World, gate: Arc<Gate>, s: Arc<dyn NodeStore>) {
    let m = w.user(w.member);
    for rename in [false, true] {
        let p1 = make(&s, &m, folder(w.root, &format!("P1 {rename}"))).await;
        let p2 = make(&s, &m, folder(w.root, &format!("P2 {rename}"))).await;
        let p3 = make(&s, &m, folder(w.root, &format!("P3 {rename}"))).await;
        let n = make(&s, &m, folder(p1, "N")).await;
        w.grant(p2, Role::View, w.guest).await;
        // The slow move goes to P3, or it is a rename inside the old parent P1.
        let slow = if rename {
            to(p1, Some("M"))
        } else {
            to(p3, None)
        };
        gate.stop_at("edit", slow.parent_id);
        let task = {
            let (s, m) = (s.clone(), m.clone());
            tokio::spawn(async move { s.move_node(&m, n, slow).await })
        };
        gate.entered.notified().await;
        s.move_node(&m, n, to(p2, None)).await.unwrap();
        gate.release.notify_one();
        assert_eq!(code(task.await.unwrap()), "409", "rename {rename}");
        assert_eq!(s.get(&m, n).await.unwrap().parent_id, Some(p2));
        assert_eq!(
            tuples_of(&w, n, "parent").await,
            [tuples::node_parent(n, p2)]
        );
        assert!(w.sees(w.guest, n).await);
        // The next move takes the old access away.
        s.move_node(&m, n, to(p3, None)).await.unwrap();
        assert!(!w.sees(w.guest, n).await);
    }
}

/// A restore that answered "restored" is never undone by the purge of the folder that held the
/// item.
async fn a_purge_spares_a_restored_item(
    w: World,
    gate: Arc<Gate>,
    s: Arc<dyn NodeStore>,
    restore_wins: bool,
) {
    let (m, o) = (w.user(w.member), w.user(w.owner));
    let f = make(&s, &m, folder(w.root, "F")).await;
    let n = make(&s, &m, folder(f, "N")).await;
    let inside = make(&s, &m, folder(n, "inside")).await;
    let other = make(&s, &m, folder(f, "other")).await;
    let safe = make(&s, &m, folder(w.root, "Safe")).await;
    s.trash(&m, n, None).await.unwrap();
    s.trash(&m, f, None).await.unwrap();
    gate.stop_at("read", f);
    let purge = {
        let s = s.clone();
        tokio::spawn(async move { s.purge(&o, f).await })
    };
    gate.entered.notified().await;
    let restore = {
        let (s, m) = (s.clone(), m.clone());
        let req = RestoreRequest {
            parent_id: Some(safe),
            ..RestoreRequest::default()
        };
        tokio::spawn(async move { s.restore(&m, n, req).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    gate.release.notify_one();
    purge.await.unwrap().unwrap();
    let restored = restore.await.unwrap();
    assert_eq!(code(s.get(&m, other).await), "404");
    if restore_wins {
        restored.as_ref().unwrap();
    }
    if restored.is_ok() {
        for (node, parent) in [(n, safe), (inside, n)] {
            assert_eq!(s.get(&m, node).await.unwrap().parent_id, Some(parent));
            assert_eq!(
                tuples_of(&w, node, "parent").await,
                [tuples::node_parent(node, parent)]
            );
        }
    } else {
        assert_eq!(code(restored), "404");
        assert_eq!(code(s.get(&m, n).await), "404");
    }
}

/// A large move, restore or copy holds its place from before the checks of its targets until it
/// ends, also when its request is dropped in the middle.
async fn a_large_operation_holds_its_place(w: World, gate: Arc<Gate>, s: Arc<dyn NodeStore>) {
    let m = w.user(w.member);
    let from = make(&s, &m, folder(w.root, "From")).await;
    let dest = make(&s, &m, folder(w.root, "To")).await;
    let target = make(&s, &m, folder(w.root, "Targets")).await;
    let mut large = Vec::new();
    for name in ["A", "B"] {
        let f = make(&s, &m, folder(from, name)).await;
        for i in 0..=LARGE {
            let t = make(&s, &m, file(target, &format!("{name}{i}"))).await;
            make(&s, &m, link(f, &format!("l{i}"), LinkKind::Member, t)).await;
        }
        large.push(f);
    }
    let (a, b) = (large[0], large[1]);
    let run = |what: &'static str, id: NodeId| {
        let (s, m) = (s.clone(), m.clone());
        async move {
            let on_conflict = OnConflict::Rename;
            let name = None;
            let parent_id = dest;
            code(match what {
                "move" => s.move_node(&m, id, to(dest, None)).await,
                "copy" => {
                    let req = CopyRequest {
                        parent_id,
                        name,
                        on_conflict,
                    };
                    s.copy(&m, id, req).await
                }
                _ => {
                    let req = RestoreRequest {
                        parent_id: Some(dest),
                        on_conflict,
                        if_revision: None,
                    };
                    s.restore(&m, id, req).await
                }
            })
        }
    };
    for what in ["copy", "move", "restore"] {
        if what == "restore" {
            s.move_node(&m, a, to(from, None)).await.unwrap();
            s.trash(&m, a, None).await.unwrap();
        }
        // Dropped in the middle: nothing is changed, and the place is free again.
        for dropped in [true, false] {
            *gate.bulk.lock().unwrap() = Some("share");
            let task = tokio::spawn(run(what, a));
            tokio::time::timeout(Duration::from_secs(30), gate.entered.notified())
                .await
                .expect("the operation checks its targets in bulk");
            assert_eq!(run("copy", b).await, "429", "{what}");
            if dropped {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                gate.release.notify_one();
                assert_eq!(task.await.unwrap(), "ok", "{what}");
            }
        }
        assert_eq!(run("copy", b).await, "ok", "after the {what}");
    }
}

#[tokio::test]
async fn memory_a_large_operation_holds_its_place() {
    let (w, gate, s) = memory_world().await;
    a_large_operation_holds_its_place(w, gate, s).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_large_operation_holds_its_place(pool: PgPool) {
    let (w, gate, s) = postgres_world(&pool).await;
    a_large_operation_holds_its_place(w, gate, s).await;
}

#[tokio::test]
async fn memory_a_second_move_is_refused() {
    let (w, gate, s) = memory_world().await;
    a_second_move_is_refused(w, gate, s).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_second_move_is_refused(pool: PgPool) {
    let (w, gate, s) = postgres_world(&pool).await;
    a_second_move_is_refused(w, gate, s).await;
}

/// The memory store holds its write lock during the purge, so the restore comes too late there.
#[tokio::test]
async fn memory_a_purge_spares_a_restored_item() {
    let (w, gate, s) = memory_world().await;
    a_purge_spares_a_restored_item(w, gate, s, false).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_purge_spares_a_restored_item(pool: PgPool) {
    let (w, gate, s) = postgres_world(&pool).await;
    a_purge_spares_a_restored_item(w, gate, s, true).await;
}

/// Another server on the same database and engine. The changes of one server take turns in memory
/// (`TreeTurns`); only two servers show what the lock in the database does.
fn other_server(pool: &PgPool, gate: &Arc<Gate>) -> Arc<dyn NodeStore> {
    Arc::new(postgres::PgNodeStore::new(pool.clone(), gate.clone()))
}

/// Runs two changes that both wait at their first lock (the publication lock), so their checks
/// are done, and lets them go together.
async fn together<A, B>(
    pool: &PgPool,
    tenant: TenantId,
    a: impl Future<Output = A> + Send + 'static,
    b: impl Future<Output = B> + Send + 'static,
) -> (A, B)
where
    A: Send + 'static,
    B: Send + 'static,
{
    let mut tx = crate::journal::postgres::begin_tenant(pool, tenant)
        .await
        .unwrap();
    crate::publication::postgres::lock_publications(&mut tx, tenant)
        .await
        .unwrap();
    let (a, b) = (tokio::spawn(a), tokio::spawn(b));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!a.is_finished() && !b.is_finished());
    tx.commit().await.unwrap();
    let done = async { (a.await.unwrap(), b.await.unwrap()) };
    tokio::time::timeout(Duration::from_secs(30), done)
        .await
        .expect("both changes end")
}

/// FILES-8: A moves into `B/b1` while B moves into `A/a1`. One of them is refused, and both
/// folders still hang below the root.
#[sqlx::test(migrations = "../../migrations")]
async fn crossed_moves_make_no_loop(pool: PgPool) {
    let (w, gate, s) = postgres_world(&pool).await;
    let s2 = other_server(&pool, &gate);
    let m = w.user(w.member);
    for round in 0..4 {
        let a = make(&s, &m, folder(w.root, &format!("A{round}"))).await;
        let a1 = make(&s, &m, folder(a, "a1")).await;
        let b = make(&s, &m, folder(w.root, &format!("B{round}"))).await;
        let b1 = make(&s, &m, folder(b, "b1")).await;
        let go = |s: &Arc<dyn NodeStore>, node: NodeId, parent: NodeId| {
            let (s, m) = (s.clone(), m.clone());
            async move { code(s.move_node(&m, node, to(parent, None)).await) }
        };
        let (x, y) = together(&pool, w.a, go(&s, a, b1), go(&s2, b, a1)).await;
        assert!(
            matches!((x, y), ("ok", "422") | ("422", "ok")),
            "round {round}: {x} and {y}"
        );
        for node in [a, a1, b, b1] {
            assert_eq!(s.ancestors(&m, node).await.unwrap().first(), Some(&w.root));
        }
    }
}

/// AUTHZ-2, the twin links: two member links to one target in one folder go to the trash at
/// once. The access of the folder's viewers to the target ends.
#[sqlx::test(migrations = "../../migrations")]
async fn twin_links_trashed_at_once_end_the_access(pool: PgPool) {
    let (w, gate, s) = postgres_world(&pool).await;
    let s2 = other_server(&pool, &gate);
    let m = w.user(w.member);
    for round in 0..10 {
        let album = make(&s, &m, folder(w.root, &format!("Album{round}"))).await;
        let target = make(&s, &m, file(w.root, &format!("pic{round}"))).await;
        w.grant(album, Role::View, w.guest).await;
        let one = make(&s, &m, link(album, "one", LinkKind::Member, target)).await;
        let two = make(&s, &m, link(album, "two", LinkKind::Member, target)).await;
        assert!(w.sees(w.guest, target).await);
        let go = |s: &Arc<dyn NodeStore>, node: NodeId| {
            let (s, m) = (s.clone(), m.clone());
            async move { code(s.trash(&m, node, None).await) }
        };
        let done = together(&pool, w.a, go(&s, one), go(&s2, two)).await;
        assert_eq!(done, ("ok", "ok"), "round {round}");
        assert!(tuples_of(&w, target, "collection").await.is_empty());
        assert!(!w.sees(w.guest, target).await);
    }
}

/// Backlog T-211: a rename inside a folder and the trash of that folder do not deadlock.
#[sqlx::test(migrations = "../../migrations")]
async fn a_rename_move_and_a_trash_of_the_parent_do_not_deadlock(pool: PgPool) {
    let (w, gate, s) = postgres_world(&pool).await;
    let s2 = other_server(&pool, &gate);
    let m = w.user(w.member);
    for round in 0..4 {
        let parent = make(&s, &m, folder(w.root, &format!("P{round}"))).await;
        let child = make(&s, &m, folder(parent, "child")).await;
        let mv = {
            let (s, m) = (s.clone(), m.clone());
            async move { s.move_node(&m, child, to(parent, Some("new"))).await }
        };
        let trash = {
            let (s, m) = (s2.clone(), m.clone());
            async move { s.trash(&m, parent, None).await }
        };
        let (moved, trashed) = together(&pool, w.a, mv, trash).await;
        trashed.unwrap();
        assert!(
            matches!(&moved, Ok(_) | Err(Error::Api(_))),
            "round {round}: {moved:?}"
        );
    }
}

/// The repair finds a second parent, a lost parent and a role without a row; a dry run changes
/// nothing; after the repair a second run finds nothing.
#[sqlx::test(migrations = "../../migrations")]
async fn the_repair_ends_old_damage(pool: PgPool) {
    let (w, _, s) = postgres_world(&pool).await;
    let m = w.user(w.member);
    let p1 = make(&s, &m, folder(w.root, "P1")).await;
    let p2 = make(&s, &m, folder(w.root, "P2")).await;
    let twice = make(&s, &m, folder(p1, "twice")).await;
    let lost = make(&s, &m, folder(p1, "lost")).await;
    w.grant(p2, Role::View, w.guest).await;
    let clean = repair::run(&pool, &*w.authz, true).await.unwrap();
    assert_eq!((clean.tenants, clean.nodes), (2, 4));
    assert!(clean.differences.is_empty(), "{clean:?}");

    let admin = tuples::tenant_role(w.a, "admin", w.viewer);
    w.authz
        .write(vec![
            RelationshipUpdate::Touch(tuples::node_parent(twice, p2)),
            RelationshipUpdate::Delete(tuples::node_parent(lost, p1)),
            RelationshipUpdate::Touch(admin.clone()),
        ])
        .await
        .unwrap();
    assert!(w.sees(w.guest, twice).await);
    let before = w.authz.all();
    let dry = repair::run(&pool, &*w.authz, false).await.unwrap();
    assert_eq!(w.authz.all(), before);
    let updates: Vec<_> = dry
        .differences
        .iter()
        .flat_map(|d| d.updates.clone())
        .collect();
    assert_eq!(updates.len(), 3, "{updates:?}");
    for want in [
        RelationshipUpdate::Delete(tuples::node_parent(twice, p2)),
        RelationshipUpdate::Touch(tuples::node_parent(lost, p1)),
        RelationshipUpdate::Delete(admin),
    ] {
        assert!(updates.contains(&want), "{want:?}");
    }
    let done = repair::run(&pool, &*w.authz, true).await.unwrap();
    assert_eq!(done, dry);
    assert!(!w.sees(w.guest, twice).await);
    assert_eq!(
        tuples_of(&w, lost, "parent").await,
        [tuples::node_parent(lost, p1)]
    );
    let again = repair::run(&pool, &*w.authz, true).await.unwrap();
    assert!(again.differences.is_empty(), "{again:?}");

    // The owner lost one of two relations, and an older row about the other one still waits. The
    // repair takes that row over and keeps both.
    let role = |r: &str| tuples::tenant_role(w.a, r, w.owner);
    let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    // The same for a person who is gone and for the place of a node: nothing of the older row
    // comes after the repair.
    let gone = UserId::new();
    let old = |r: &str| tuples::tenant_role(w.a, r, gone);
    let waits = [
        RelationshipUpdate::Touch(role("member")),
        RelationshipUpdate::Delete(old("guest")),
        RelationshipUpdate::Touch(old("member")),
        RelationshipUpdate::Touch(old("content_editor")),
        RelationshipUpdate::Touch(tuples::node_parent(twice, lost)),
    ];
    crate::authz::outbox::enqueue(&mut tx, w.a, &waits)
        .await
        .unwrap();
    sqlx::query(
        "update authz_outbox set attempts = 1, retry_at = now() + interval '10 min' \
         where tenant_id = $1 and applied_at is null",
    )
    .bind(w.a.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    w.authz
        .write(vec![
            RelationshipUpdate::Delete(role("owner")),
            RelationshipUpdate::Touch(old("guest")),
            RelationshipUpdate::Touch(tuples::node_parent(twice, p2)),
        ])
        .await
        .unwrap();
    let done = repair::run(&pool, &*w.authz, true).await.unwrap();
    let updates: Vec<_> = done.differences.iter().flat_map(|d| &d.updates).collect();
    assert!(updates.contains(&&RelationshipUpdate::Touch(role("owner"))));
    let same = RelationshipUpdate::Touch(role("member"));
    assert!(
        !updates.contains(&&same),
        "the differences only: {updates:?}"
    );
    // The older row about the place is a refused move for the outbox, so grants wait for it.
    for _ in 0..2 {
        let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
            .await
            .unwrap();
        sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1")
            .bind(w.a.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        crate::authz::outbox::apply_pending(&pool, &*w.authz, 100)
            .await
            .unwrap();
    }
    let all = w.authz.all();
    assert!(!all.iter().any(|r| r.subject == old("guest").subject));
    assert_eq!(
        tuples_of(&w, twice, "parent").await,
        [tuples::node_parent(twice, p1)]
    );
    assert!(all.contains(&role("owner")) && all.contains(&role("member")));
}

/// Kimi's TREE1-PURGE-1: a grant that still waits in the outbox when its app is purged never
/// reaches the tombstone, and the tombstone is `404` also for a person whom the graph lets in.
#[sqlx::test(migrations = "../../migrations")]
async fn a_waiting_grant_never_reaches_a_purged_app(pool: PgPool) {
    use crate::authz::outbox;
    let (w, _, s) = postgres_world(&pool).await;
    let m = w.user(w.member);
    let app = NewTyped {
        parent_id: w.root,
        name: "Plants".into(),
        node_type: "database".into(),
        provider: "ruum.database".into(),
        manifest: serde_json::json!({}),
        on_conflict: OnConflict::Fail,
    };
    let app = s.create_typed(&m, app).await.unwrap().value.id;
    let grant = |r: &str| Relationship {
        object: ObjectRef::node(app),
        relation: r.into(),
        subject: SubjectRef::object(ObjectRef::new("user", w.guest.to_string())),
    };
    let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    let updates = [RelationshipUpdate::Touch(grant("manager"))];
    let row = outbox::enqueue(&mut tx, w.a, &updates).await.unwrap();
    sqlx::query(
        "update authz_outbox set attempts = 1, retry_at = now() + interval '10 min' \
         where tenant_id = $1 and id = $2",
    )
    .bind(w.a.0)
    .bind(row)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    s.trash(&m, app, None).await.unwrap();
    s.purge(&w.user(w.owner), app).await.unwrap();
    let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1")
        .bind(w.a.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    outbox::apply_pending(&pool, &*w.authz, 100).await.unwrap();
    assert_eq!(outbox::pending_count(&pool).await.unwrap(), 0);
    assert!(tuples_of(&w, app, "manager").await.is_empty());
    // The tombstone is still there, and closed whatever the graph says.
    let guest = w.user(w.guest);
    assert!(s.is_trashed(&guest, app).await.unwrap());
    w.authz
        .write(vec![RelationshipUpdate::Touch(grant("manager"))])
        .await
        .unwrap();
    assert_eq!(code(s.get(&guest, app).await), "404");
}

/// Kimi's TREE1-TREE-1: many changes of one tenant's tree that wait for each other leave the
/// connections of a small pool to the others.
#[sqlx::test(migrations = "../../migrations")]
async fn waiting_tree_changes_leave_the_pool_free(
    options: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    let pool = options
        .max_connections(4)
        .connect_with(connect)
        .await
        .unwrap();
    let (w, _, s) = postgres_world(&pool).await;
    let m = w.user(w.member);
    let to_folder = make(&s, &m, folder(w.root, "to")).await;
    let mut nodes = Vec::new();
    for i in 0..8 {
        nodes.push(make(&s, &m, folder(w.root, &format!("n{i}"))).await);
    }
    // A slow change holds the lock on a connection of its own.
    let mut slow = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    postgres::lock_tree(&mut slow, w.a).await.unwrap();
    let moves: Vec<_> = nodes
        .into_iter()
        .map(|n| {
            let (s, m) = (s.clone(), m.clone());
            tokio::spawn(async move { code(s.move_node(&m, n, to(to_folder, None)).await) })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let owner = w.user(w.owner);
    let other = s.get(&owner, to_folder);
    tokio::time::timeout(Duration::from_secs(3), other)
        .await
        .expect("a connection is free")
        .unwrap();
    slow.rollback().await.unwrap();
    for done in moves {
        assert_eq!(done.await.unwrap(), "ok");
    }
}

/// Kimi's TREE1-RC-2: the engine refuses every `editors_share_off`, so also the guard of a move.
/// A move out of a shared folder takes the access away all the same: whole when the missing
/// setting has nothing to do with the node, else at least from the old place. Only when the old
/// place is what keeps the editors from sharing, the move waits.
#[sqlx::test(migrations = "../../migrations")]
async fn a_move_out_goes_when_every_share_setting_is_refused(pool: PgPool) {
    use crate::authz::outbox;
    let (w, gate, s) = postgres_world(&pool).await;
    let m = w.user(w.member);
    let shared = make(&s, &m, folder(w.root, "shared")).await;
    let limited = make(&s, &m, folder(w.root, "limited")).await;
    let private = make(&s, &m, folder(w.root, "private")).await;
    let missing = make(&s, &m, folder(w.root, "missing")).await;
    let off = |node: NodeId| {
        RelationshipUpdate::Touch(
            format!("node:{node}#editors_share_off@user:*")
                .parse()
                .unwrap(),
        )
    };
    w.grant(shared, Role::View, w.guest).await;
    w.grant(limited, Role::View, w.guest).await;
    w.authz.write(vec![off(limited)]).await.unwrap();
    let plain = make(&s, &m, folder(shared, "plain")).await;
    let related = make(&s, &m, folder(shared, "related")).await;
    let kept = make(&s, &m, folder(limited, "kept")).await;
    w.grant(kept, Role::Edit, w.viewer).await;
    *gate.refuse.lock().unwrap() = Some("editors_share_off");
    let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    outbox::enqueue(&mut tx, w.a, &[off(missing)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    outbox::apply_pending(&pool, &*gate, 100).await.unwrap();

    s.move_node(&m, plain, to(private, None)).await.unwrap();
    assert!(!w.sees(w.guest, plain).await);
    let place = tuples_of(&w, plain, "parent").await;
    assert_eq!(place, [tuples::node_parent(plain, private)]);

    s.move_node(&m, related, to(missing, None)).await.unwrap();
    assert!(!w.sees(w.guest, related).await);
    assert!(tuples_of(&w, related, "parent").await.is_empty());

    let shares = || async {
        w.authz
            .check(
                &SubjectRef::object(ObjectRef::new("user", w.viewer.to_string())),
                "share",
                &ObjectRef::node(kept),
                None,
            )
            .await
            .unwrap()
    };
    assert!(!shares().await);
    s.move_node(&m, kept, to(missing, None)).await.unwrap();
    assert!(!shares().await, "the setting of the old place stays");

    // After the repair everything is where Postgres says.
    *gate.refuse.lock().unwrap() = None;
    let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1")
        .bind(w.a.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for _ in 0..3 {
        outbox::apply_pending(&pool, &*gate, 100).await.unwrap();
    }
    assert_eq!(outbox::pending_count(&pool).await.unwrap(), 0);
    for (node, parent) in [(related, missing), (kept, missing)] {
        let place = tuples_of(&w, node, "parent").await;
        assert_eq!(place, [tuples::node_parent(node, parent)]);
    }
    assert!(!w.sees(w.guest, kept).await);
    assert!(!shares().await);
}

/// Kimi's re-check 9 of TREE1-SETTLE-1: a typed node moved twice and was purged while the engine
/// took nothing. The first move was refused, the rest was never tried. The repair of the
/// tombstone brings no place back.
#[sqlx::test(migrations = "../../migrations")]
async fn the_repair_of_a_tombstone_brings_no_place_back(pool: PgPool) {
    use crate::authz::outbox;
    let (w, _, s) = postgres_world(&pool).await;
    let (m, o) = (w.user(w.member), w.user(w.owner));
    let mut places = Vec::new();
    for name in ["P0", "P1", "P2"] {
        places.push(make(&s, &m, folder(w.root, name)).await);
    }
    w.grant(places[1], Role::View, w.guest).await;
    let app = NewTyped {
        parent_id: places[0],
        name: "Plants".into(),
        node_type: "database".into(),
        provider: "ruum.database".into(),
        manifest: serde_json::json!({}),
        on_conflict: OnConflict::Fail,
    };
    let app = s.create_typed(&m, app).await.unwrap().value.id;
    s.trash(&m, app, None).await.unwrap();
    s.purge(&o, app).await.unwrap();
    // The state of the engine and the outbox as if nothing after the first place had arrived.
    let at = |i: usize| tuples::node_parent(app, places[i]);
    w.authz
        .write(vec![RelationshipUpdate::Touch(at(0))])
        .await
        .unwrap();
    let step = |from: usize, to: usize| {
        [
            RelationshipUpdate::Delete(at(from)),
            RelationshipUpdate::Touch(at(to)),
        ]
    };
    let purge = [0, 1, 2].map(|i| RelationshipUpdate::Delete(at(i)));
    let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
        .await
        .unwrap();
    let first = outbox::enqueue(&mut tx, w.a, &step(0, 1)).await.unwrap();
    outbox::enqueue(&mut tx, w.a, &step(1, 2)).await.unwrap();
    outbox::enqueue(&mut tx, w.a, &purge).await.unwrap();
    sqlx::query(
        "update authz_outbox set attempts = 1, last_error = 'refused: test' where tenant_id = $1 and id = $2",
    )
    .bind(w.a.0)
    .bind(first)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    repair::run(&pool, &*w.authz, true).await.unwrap();
    outbox::apply_pending(&pool, &*w.authz, 100).await.unwrap();
    assert_eq!(outbox::pending_count(&pool).await.unwrap(), 0);
    assert!(tuples_of(&w, app, "parent").await.is_empty());
}

/// Kimi's re-check 12 of TREE1-MOVE-SHARE-1: `n` moved from `o` to `new`, but the engine refuses
/// that. `o` is purged, and the folder above it moves to an open place. Postgres does not know any
/// more that this has to do with `n`; nobody can share `n` by it.
#[sqlx::test(migrations = "../../migrations")]
async fn a_move_above_a_purged_old_place_gives_no_share(pool: PgPool) {
    use crate::authz::outbox;
    let (w, gate, s) = postgres_world(&pool).await;
    let (m, admin) = (w.user(w.member), w.user(w.owner));
    let top = make(&s, &m, folder(w.root, "top")).await;
    let new = make(&s, &m, folder(w.root, "new")).await;
    let open = make(&s, &m, folder(w.root, "open")).await;
    let r = make(&s, &m, folder(top, "r")).await;
    let o = make(&s, &m, folder(r, "o")).await;
    let n = make(&s, &m, folder(o, "n")).await;
    let off = |node: NodeId| {
        RelationshipUpdate::Touch(
            format!("node:{node}#editors_share_off@user:*")
                .parse()
                .unwrap(),
        )
    };
    w.authz.write(vec![off(top), off(new)]).await.unwrap();
    w.grant(n, Role::Edit, w.viewer).await;
    let shares = || async {
        w.authz
            .check(
                &SubjectRef::object(ObjectRef::new("user", w.viewer.to_string())),
                "share",
                &ObjectRef::node(n),
                None,
            )
            .await
            .unwrap()
    };
    assert!(!shares().await);
    // The gate refuses every new place under `new`: only `n` gets one.
    let word: &'static str = Box::leak(format!("parent@node:{new}").into_boxed_str());
    *gate.refuse.lock().unwrap() = Some(word);
    s.move_node(&m, n, to(new, None)).await.unwrap();
    s.trash(&m, o, None).await.unwrap();
    s.purge(&admin, o).await.unwrap();
    assert!(!shares().await);
    s.move_node(&m, r, to(open, None)).await.unwrap();
    assert!(!shares().await);
    for round in 0..6 {
        if round == 2 {
            *gate.refuse.lock().unwrap() = None;
        }
        let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
            .await
            .unwrap();
        sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1")
            .bind(w.a.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        outbox::apply_pending(&pool, &*gate, 100).await.unwrap();
        assert!(!shares().await, "round {round}");
    }
    assert_eq!(outbox::pending_count(&pool).await.unwrap(), 0);
    for (node, parent) in [(n, new), (r, open)] {
        let place = tuples_of(&w, node, "parent").await;
        assert_eq!(place, [tuples::node_parent(node, parent)]);
    }
}
