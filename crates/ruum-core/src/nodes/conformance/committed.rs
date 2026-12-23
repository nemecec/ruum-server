//! What a store says about its commit (card IDEMP-1, Kimi review): a change whose answer fails
//! after the commit keeps its idempotency key, so a retry never makes a second item.

use super::*;
use crate::authz::{ConsistencyToken, Relationship};
use crate::identity::idempotency::{CommitMark, single_write};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// An engine that takes the write of a change and then, when armed, answers no check. With
/// `refuse` it takes no write either.
struct GoneAfterWrite {
    inner: Arc<MemoryAuthz>,
    armed: AtomicBool,
    gone: AtomicBool,
    refuse: AtomicBool,
}

impl GoneAfterWrite {
    fn up(&self) -> Result<()> {
        if self.gone.load(SeqCst) {
            return Err(Error::Internal("the engine is gone".into()));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Authz for GoneAfterWrite {
    async fn check(
        &self,
        s: &SubjectRef,
        p: &str,
        o: &ObjectRef,
        t: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        self.up()?;
        self.inner.check(s, p, o, t).await
    }
    async fn check_bulk(&self, s: &SubjectRef, p: &str, o: &[ObjectRef]) -> Result<Vec<bool>> {
        self.up()?;
        self.inner.check_bulk(s, p, o).await
    }
    async fn write(&self, u: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
        if self.refuse.load(SeqCst) {
            return Err(Error::Internal("the engine takes no write".into()));
        }
        let done = self.inner.write(u).await;
        if self.armed.load(SeqCst) {
            self.gone.store(true, SeqCst);
        }
        done
    }
    async fn read(&self, o: &ObjectRef) -> Result<Vec<Relationship>> {
        self.up()?;
        self.inner.read(o).await
    }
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
}

fn engine(w: &World) -> Arc<GoneAfterWrite> {
    Arc::new(GoneAfterWrite {
        inner: w.authz.clone(),
        armed: AtomicBool::new(false),
        gone: AtomicBool::new(false),
        refuse: AtomicBool::new(false),
    })
}

async fn every_change_says_that_it_is_committed(
    w: World,
    engine: Arc<GoneAfterWrite>,
    s: Arc<dyn NodeStore>,
) {
    let m = w.user(w.owner);
    let mark = CommitMark::default();
    let made = mark
        .watch(single_write(s.create(&m, folder(w.root, "A"))))
        .await
        .unwrap();
    assert!(mark.is_set(), "create");
    let id = made.value.id;
    let other = s.create(&m, folder(w.root, "B")).await.unwrap().value.id;

    // A refused change, and a step of a longer operation, say nothing.
    let mark = CommitMark::default();
    let twin = mark.watch(single_write(s.create(&m, folder(w.root, "A"))));
    assert!(twin.await.is_err());
    mark.watch(s.create(&m, folder(w.root, "C"))).await.unwrap();
    assert!(!mark.is_set());

    let to = MoveRequest {
        parent_id: other,
        name: None,
        on_conflict: OnConflict::Fail,
        if_revision: None,
    };
    let copy = |name: &str| CopyRequest {
        parent_id: w.root,
        name: Some(name.into()),
        on_conflict: OnConflict::Rename,
    };
    let mark = CommitMark::default();
    let rename = s.rename(&m, id, "A2".into(), OnConflict::Fail, None);
    mark.watch(single_write(rename)).await.unwrap();
    assert!(mark.is_set(), "rename");
    let mark = CommitMark::default();
    mark.watch(single_write(s.move_node(&m, id, to)))
        .await
        .unwrap();
    assert!(mark.is_set(), "move");
    let mark = CommitMark::default();
    mark.watch(single_write(s.copy(&m, id, copy("D"))))
        .await
        .unwrap();
    assert!(mark.is_set(), "copy");
    let mark = CommitMark::default();
    mark.watch(single_write(s.trash(&m, id, None)))
        .await
        .unwrap();
    assert!(mark.is_set(), "trash");
    let mark = CommitMark::default();
    mark.watch(single_write(s.restore(&m, id, RestoreRequest::default())))
        .await
        .unwrap();
    assert!(mark.is_set(), "restore");

    // The answer fails after the commit.
    engine.armed.store(true, SeqCst);
    for copies in [false, true] {
        let mark = CommitMark::default();
        let failed = if copies {
            mark.watch(single_write(s.copy(&m, id, copy("E")))).await
        } else {
            mark.watch(single_write(s.create(&m, folder(w.root, "F"))))
                .await
        };
        assert!(
            matches!(failed, Err(Error::Internal(_))),
            "copy {copies}: {failed:?}"
        );
        assert!(mark.is_set(), "copy {copies}: the change is there");
        engine.gone.store(false, SeqCst);
    }
    engine.armed.store(false, SeqCst);
    for name in ["E", "F"] {
        s.get_by_path(&m, name).await.unwrap();
    }
}

#[tokio::test]
async fn memory_every_change_says_that_it_is_committed() {
    let w = World::new();
    w.seed().await;
    let e = engine(&w);
    let nodes = memory::MemoryNodeStore::new(e.clone(), Arc::new(MemoryJournal::default()));
    nodes.set_tenants(w.tenants.clone());
    nodes.root_created(&tenant(w.a, w.root), w.owner);
    every_change_says_that_it_is_committed(w, e, Arc::new(nodes)).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_every_change_says_that_it_is_committed(pool: PgPool) {
    let w = World::new();
    w.seed().await;
    seed_pg(&pool, &w).await;
    let e = engine(&w);
    let nodes = postgres::PgNodeStore::new(pool.clone(), e.clone());
    every_change_says_that_it_is_committed(w, e, Arc::new(nodes)).await;
}

/// The memory stores change their rows before the engine write, so a refused engine write comes
/// after their commit: a new team is there (its key stays taken), and an upload is not done (its
/// key is given up, and a retry goes on).
#[tokio::test]
async fn memory_a_failure_inside_a_store_call_knows_what_is_committed() {
    use crate::identity::memory::{MemoryArea, MemoryDeps, MemoryIdentityStore};
    use crate::identity::{IdentityStore, tests::login};
    use crate::tenants::{TenantStore as _, memory::MemoryTenantStore};

    let w = World::new();
    w.seed().await;
    let e = engine(&w);
    let area = Arc::new(MemoryArea::new(MemoryDeps {
        authz: Some(e.clone()),
        ..MemoryDeps::default()
    }));
    let identity = MemoryIdentityStore::new(area.clone());
    let user = identity
        .upsert_from_login(&login("team@example.test"))
        .await
        .unwrap();
    let teams = MemoryTenantStore::new(area);
    e.refuse.store(true, SeqCst);
    let mark = CommitMark::default();
    let actor = Actor::user(user.id);
    let made = mark
        .watch(single_write(teams.create_team(&actor, "Garden".into())))
        .await;
    assert!(made.is_err());
    assert!(mark.is_set(), "the team is there");
    let teams = teams.list_for_user(user.id).await.unwrap();
    assert_eq!(teams.iter().filter(|(t, _)| t.name == "Garden").count(), 1);

    // An upload into a new file: the file is only its first step.
    use crate::blobs::memory::{ContentDeps, MemoryBlobStore, MemoryContentStore};
    use crate::blobs::{Hash, NewUpload, Transfers, UploadTarget, chunking_for};
    e.refuse.store(false, SeqCst);
    let journal = Arc::new(MemoryJournal::default());
    let nodes = Arc::new(memory::MemoryNodeStore::new(e.clone(), journal.clone()));
    nodes.set_tenants(w.tenants.clone());
    nodes.root_created(&tenant(w.a, w.root), w.owner);
    let content = MemoryContentStore::new(
        ContentDeps {
            nodes: nodes.clone(),
            authz: e.clone(),
            journal,
            blobs: Arc::new(MemoryBlobStore::default()),
            tenants: None,
            heads: Some(nodes),
        },
        crate::blobs::ContentSigner::random(),
    );
    let m = w.user(w.owner);
    let upload = NewUpload {
        target: UploadTarget::NewFile {
            parent_id: w.root,
            name: "empty.txt".into(),
            on_conflict: OnConflict::Rename,
        },
        content_type: None,
        chunking: chunking_for(0, None).id.to_string(),
        size: 0,
        content_hash: Hash::of(b""),
        chunks: vec![],
    };
    let up = content.create_upload(&m, upload).await.unwrap().id;
    e.refuse.store(true, SeqCst);
    let mark = CommitMark::default();
    let first = mark.watch(single_write(content.complete_upload(&m, up)));
    assert!(first.await.is_err());
    assert!(!mark.is_set(), "the upload is not done");
    e.refuse.store(false, SeqCst);
    mark.watch(single_write(content.complete_upload(&m, up)))
        .await
        .expect("the retry goes on");
    assert!(mark.is_set());
}
