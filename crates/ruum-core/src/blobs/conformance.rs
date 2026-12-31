//! The conformance suite of [`BlobStore`]: the in-memory store, the `object_store` store over
//! `object_store::memory::InMemory`, and Garage when the S3 settings are set (`scripts/dev.sh
//! env`; the test skips without them).

use super::memory::MemoryBlobStore;
use super::object::{ObjectBlobStore, S3Settings, chunk_path};
use super::{BlobStore, Hash};
use crate::error::{Error, ErrorCode};
use crate::ids::TenantId;
use bytes::Bytes;

async fn suite(store: &dyn BlobStore) {
    let (a, b) = (TenantId::new(), TenantId::new());
    let data = Bytes::from(format!("chunk of {a}"));
    let h = Hash::of(&data);
    assert_eq!(store.has_chunks(a, &[h]).await.unwrap(), vec![false]);
    store.put_chunk(a, h, data.clone()).await.unwrap();
    // Storing again is a no-op.
    store.put_chunk(a, h, data.clone()).await.unwrap();
    assert_eq!(store.get_chunk(a, h).await.unwrap(), data);
    let other = Hash::of(b"other");
    assert_eq!(
        store.has_chunks(a, &[h, other]).await.unwrap(),
        vec![true, false]
    );
    // No dedup across tenants: tenant B does not see A's chunk.
    assert_eq!(store.has_chunks(b, &[h]).await.unwrap(), vec![false]);
    match store.get_chunk(b, h).await {
        Err(Error::Api(e)) => assert_eq!(e.code, ErrorCode::NotFound),
        other => panic!("tenant B read A's chunk: {other:?}"),
    }
    store.delete_chunk(a, h).await.unwrap();
    store.delete_chunk(a, h).await.unwrap();
    assert_eq!(store.has_chunks(a, &[h]).await.unwrap(), vec![false]);
    assert!(store.get_chunk(a, h).await.is_err());
}

#[test]
fn chunks_live_at_tenant_prefix_hash() {
    let t = TenantId::new();
    let h = Hash::of(b"x");
    let hex = h.to_hex();
    assert_eq!(
        chunk_path(t, &h).to_string(),
        format!("{t}/{}/{hex}", &hex[..2])
    );
}

#[tokio::test]
async fn memory_blob_store() {
    suite(&MemoryBlobStore::default()).await;
}

#[tokio::test]
async fn object_blob_store_in_memory() {
    suite(&ObjectBlobStore::in_memory()).await;
}

#[tokio::test]
async fn object_blob_store_on_garage() {
    let Some(settings) = S3Settings::from_env() else {
        eprintln!("skipped: no S3 settings (eval \"$(scripts/dev.sh env)\")");
        return;
    };
    let store = ObjectBlobStore::s3(&settings).unwrap();
    suite(&store).await;
}

// ---------------------------------------------------------------------------- content stores

use super::gc::GcReport;
use super::testing::World;
use super::{ByteRange, Transfers, UploadTarget, chunk, chunking_for};
use crate::actor::{Actor, Context};
use crate::authz::memory::MemoryAuthz;
use crate::authz::{Authz, RelationshipUpdate, Role, tuples};
use crate::blobs::postgres::PgContentStore;
use crate::blobs::{ContentSigner, NewUpload};
use crate::ids::{NodeId, UploadId, UserId, VersionId};
use crate::journal::{EventType, Written};
use crate::nodes::{Node, NodeKind, NodeStore, OnConflict};
use crate::paging::PageRequest;
use crate::versions::{Version, VersionFilter, VersionStore};
use async_trait::async_trait;
use futures::StreamExt;
use sqlx::{PgPool, Row};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What the content suite needs from a store under test.
#[async_trait]
trait Harness: Send + Sync {
    fn transfers(&self) -> Arc<dyn Transfers>;
    fn versions(&self) -> Arc<dyn VersionStore>;
    fn owner(&self) -> Context;
    fn docs(&self) -> NodeId;
    /// A new user of the tenant with a grant of `role` on `node`.
    async fn user_with(&self, role: Role, node: NodeId) -> Context;
    /// The journal event types of the tenant, oldest first.
    async fn events(&self) -> Vec<EventType>;
    async fn head_of(&self, node: NodeId) -> (Option<VersionId>, i64);
    async fn gc(&self, grace: time::Duration) -> GcReport;
    /// The revision of a node.
    async fn revision_of(&self, node: NodeId) -> i64;
    /// Makes every chunk record older by `by`.
    async fn age_chunks(&self, by: time::Duration);
    /// Makes a new empty file in `Docs` and runs `copy_head` from `from` to it (what `copyNode`
    /// of the nodes area does). Returns the new file and the version it got.
    async fn copy_head(&self, from: NodeId) -> (NodeId, Option<crate::versions::Version>);
    /// Moves the file to the trash, as `trashNode` of the nodes area does to the `nodes` row.
    async fn trash(&self, node: NodeId);
    /// The node store under the content store.
    fn nodes(&self) -> Arc<dyn NodeStore>;
    /// Makes [`Harness::nodes`] know a node of another harness of the same kind.
    fn know(&self, node: &Node);
}

fn code<T: std::fmt::Debug>(r: crate::Result<T>) -> ErrorCode {
    match r {
        Err(Error::Api(e)) => e.code,
        other => panic!("expected an API error, got {other:?}"),
    }
}

async fn read_all(
    t: &dyn Transfers,
    ctx: &Context,
    node: NodeId,
    range: Option<ByteRange>,
) -> Vec<u8> {
    let c = t.open_content(ctx, node, None, range).await.unwrap();
    let mut out = Vec::new();
    let mut body = c.body;
    while let Some(p) = body.next().await {
        out.extend_from_slice(&p.unwrap());
    }
    out
}

fn request(target: UploadTarget, data: &[u8]) -> NewUpload {
    let params = chunking_for(data.len() as u64, Some("text/plain"));
    NewUpload {
        target,
        content_type: Some("text/plain".into()),
        chunking: params.id.to_string(),
        size: data.len() as u64,
        content_hash: Hash::of(data),
        chunks: chunk(data, params),
    }
}

async fn upload(
    t: &dyn Transfers,
    ctx: &Context,
    target: UploadTarget,
    data: &[u8],
) -> crate::Result<(Node, crate::versions::Version)> {
    let req = request(target, data);
    let up = t.create_upload(ctx, req.clone()).await?;
    let mut off = 0usize;
    for c in &req.chunks {
        let part = Bytes::copy_from_slice(&data[off..off + c.size as usize]);
        off += c.size as usize;
        if up.missing.contains(&c.hash) {
            t.put_chunk(ctx, up.id, c.hash, part).await?;
        }
    }
    Ok(t.complete_upload(ctx, up.id).await?.value)
}

fn new_file(parent: NodeId, name: &str, on_conflict: OnConflict) -> UploadTarget {
    UploadTarget::NewFile {
        parent_id: parent,
        name: name.into(),
        on_conflict,
    }
}

/// The conformance suite of the content stores (`Transfers` and `VersionStore`).
async fn content_suite(h: &dyn Harness) {
    let t = h.transfers();
    let vs = h.versions();
    let owner = h.owner();
    let data: Vec<u8> = (0..150_000u32).map(|i| (i * 7 % 251) as u8).collect();

    // A new file: node, version, head, entries.
    let (node, v1) = upload(
        &*t,
        &owner,
        new_file(h.docs(), "a.bin", OnConflict::Fail),
        &data,
    )
    .await
    .unwrap();
    assert_eq!(node.kind, NodeKind::File);
    assert_eq!(h.head_of(node.id).await, (Some(v1.id), data.len() as i64));
    assert_eq!(
        h.events().await,
        vec![EventType::NodeCreated, EventType::VersionCreated]
    );
    assert_eq!(read_all(&*t, &owner, node.id, None).await, data);
    assert_eq!(
        read_all(
            &*t,
            &owner,
            node.id,
            Some(ByteRange {
                start: 100,
                end: 199
            })
        )
        .await,
        data[100..200]
    );

    // The same content again: nothing is missing. The same name: name_taken, or renamed.
    let up = t
        .create_upload(
            &owner,
            request(new_file(h.docs(), "b.bin", OnConflict::Fail), &data),
        )
        .await
        .unwrap();
    assert!(up.missing.is_empty());
    assert_eq!(
        code(
            upload(
                &*t,
                &owner,
                new_file(h.docs(), "A.BIN", OnConflict::Fail),
                b"x"
            )
            .await
        ),
        ErrorCode::NameTaken
    );
    let (renamed, renamed_v) = upload(
        &*t,
        &owner,
        new_file(h.docs(), "a.bin", OnConflict::Rename),
        b"x",
    )
    .await
    .unwrap();
    assert_eq!(renamed.name, "a (2).bin");

    // Uploads belong to their actor.
    let editor = h.user_with(Role::Edit, h.docs()).await;
    assert_eq!(
        code(t.get_upload(&editor, up.id).await),
        ErrorCode::NotFound
    );
    t.abort_upload(&owner, up.id).await.unwrap();
    assert_eq!(
        code(t.complete_upload(&owner, up.id).await),
        ErrorCode::Conflict
    );

    // putContent: the same actor coalesces; If-Match guards; another actor makes a version.
    // (A save with If-Match never coalesces: `preconditions_stop_lost_updates`.)
    let w = t
        .put_content(&owner, node.id, Bytes::from_static(b"two"), None, None)
        .await
        .unwrap();
    assert_eq!(w.value.1.id, v1.id);
    assert_eq!(read_all(&*t, &owner, node.id, None).await, b"two");
    assert_eq!(
        code(
            t.put_content(
                &editor,
                node.id,
                Bytes::from_static(b"x"),
                None,
                Some(VersionId::new())
            )
            .await
        ),
        ErrorCode::PreconditionFailed
    );
    let v2 = t
        .put_content(&editor, node.id, Bytes::from_static(b"three"), None, None)
        .await
        .unwrap()
        .value
        .1;
    assert_ne!(v2.id, v1.id);
    assert_eq!(h.head_of(node.id).await, (Some(v2.id), 5));

    // Restore and label; list with paging and filters.
    let v3 = vs.restore(&owner, node.id, v1.id).await.unwrap().value;
    assert_eq!(v3.restored_from, Some(v1.id));
    assert_eq!(read_all(&*t, &owner, node.id, None).await, b"two");
    vs.set_label(&owner, node.id, v1.id, Some("First".into()))
        .await
        .unwrap();
    let p1 = vs
        .list(
            &owner,
            node.id,
            PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        p1.items.iter().map(|v| v.id).collect::<Vec<_>>(),
        vec![v3.id, v2.id]
    );
    let p2 = vs
        .list(
            &owner,
            node.id,
            PageRequest {
                cursor: p1.next_cursor,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        p2.items.iter().map(|v| v.id).collect::<Vec<_>>(),
        vec![v1.id]
    );
    assert!(p2.next_cursor.is_none());
    let named = vs
        .list_filtered(
            &owner,
            node.id,
            VersionFilter {
                labeled: Some(true),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(named.items.len(), 1);
    assert_eq!(
        vs.get(&owner, node.id, v1.id)
            .await
            .unwrap()
            .label
            .as_deref(),
        Some("First")
    );
    let ev = h.events().await;
    assert_eq!(ev.last(), Some(&EventType::VersionLabeled));
    assert!(ev.contains(&EventType::VersionRestored));

    // Permissions and tenants.
    let viewer = h.user_with(Role::View, h.docs()).await;
    assert_eq!(read_all(&*t, &viewer, node.id, None).await, b"two");
    assert_eq!(
        code(
            t.put_content(&viewer, node.id, Bytes::from_static(b"x"), None, None)
                .await
        ),
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        code(vs.set_label(&viewer, node.id, v1.id, None).await),
        ErrorCode::PermissionDenied
    );
    let stranger = Context {
        actor: Actor::user(UserId::new()),
        ..owner.clone()
    };
    assert_eq!(
        code(t.open_content(&stranger, node.id, None, None).await),
        ErrorCode::NotFound
    );
    let elsewhere = Context {
        tenant: TenantId::new(),
        ..owner.clone()
    };
    assert_eq!(
        code(vs.get(&elsewhere, node.id, v1.id).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(t.open_content(&elsewhere, node.id, None, None).await),
        ErrorCode::NotFound
    );

    // Signed grants.
    let (token, claims) = t
        .content_grant(
            &viewer,
            node.id,
            Some(v2.id),
            super::Disposition::Attachment,
        )
        .await
        .unwrap();
    assert_eq!(claims.version, v2.id);
    let (c, _) = t.open_granted(&token, None).await.unwrap();
    assert_eq!(c.total_size, 5);

    // copy_head: the copy gets one version with the content of the head (shared chunks), and
    // `version.created`; a node without content gives no version.
    let (copy, cv) = h.copy_head(node.id).await;
    let cv = cv.expect("the copy has a version");
    assert_eq!(h.head_of(copy).await, (Some(cv.id), 3));
    assert_eq!(read_all(&*t, &owner, copy, None).await, b"two");
    assert_eq!(h.events().await.last(), Some(&EventType::VersionCreated));
    let (empty, none) = h.copy_head(h.docs()).await;
    assert!(none.is_none());
    assert_eq!(h.head_of(empty).await, (None, 0));

    // Garbage collection: chunks that no version and no open upload uses go (the aborted
    // upload's chunk, and the first content of a.bin, which the coalesced save replaced);
    // nothing in the grace period goes, and the live files stay readable.
    let req = request(
        new_file(h.docs(), "drop.txt", OnConflict::Fail),
        b"only in this upload",
    );
    let up = t.create_upload(&owner, req.clone()).await.unwrap();
    t.put_chunk(
        &owner,
        up.id,
        req.chunks[0].hash,
        Bytes::from_static(b"only in this upload"),
    )
    .await
    .unwrap();
    t.abort_upload(&owner, up.id).await.unwrap();
    assert_eq!(h.gc(time::Duration::hours(1)).await.deleted, 0);
    let r = h.gc(time::Duration::seconds(-1)).await;
    assert!(r.deleted >= 2, "{r:?}");
    assert_eq!(h.gc(time::Duration::seconds(-1)).await.deleted, 0);
    assert_eq!(read_all(&*t, &owner, node.id, None).await, b"two");
    assert_eq!(read_all(&*t, &owner, renamed.id, None).await, b"x");
    assert_eq!(read_all(&*t, &owner, copy, None).await, b"two");

    // The trash rule of the nodes area (security review of 2026-11-06): a trashed file has left
    // the tree. Viewers and editors (no manage) get 404 on every read of content and versions;
    // the owner (manage) still reads it, as `NodeStore::get` lets them; nobody writes.
    h.trash(renamed.id).await;
    for who in [&viewer, &editor] {
        assert_eq!(
            code(t.open_content(who, renamed.id, None, None).await),
            ErrorCode::NotFound
        );
        assert_eq!(
            code(
                t.open_content(who, renamed.id, Some(renamed_v.id), None)
                    .await
            ),
            ErrorCode::NotFound
        );
        assert_eq!(
            code(
                t.content_grant(who, renamed.id, None, super::Disposition::Attachment)
                    .await
            ),
            ErrorCode::NotFound
        );
        assert_eq!(
            code(vs.list(who, renamed.id, PageRequest::default()).await),
            ErrorCode::NotFound
        );
        assert_eq!(
            code(vs.get(who, renamed.id, renamed_v.id).await),
            ErrorCode::NotFound
        );
    }
    assert_eq!(read_all(&*t, &owner, renamed.id, None).await, b"x");
    assert_eq!(
        vs.list(&owner, renamed.id, PageRequest::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        code(
            t.put_content(&owner, renamed.id, Bytes::from_static(b"y"), None, None)
                .await
        ),
        ErrorCode::NotFound
    );

    // C-8 (decision 0003-6): `coalesce: false` always makes a new version, for an upload and
    // for putContent; the default still joins the same actor's save inside the window.
    let (c8, c1) = upload(
        &*t,
        &owner,
        new_file(h.docs(), "c8.txt", OnConflict::Fail),
        b"one",
    )
    .await
    .unwrap();
    let versions = |n: NodeId| {
        let vs = vs.clone();
        let owner = owner.clone();
        async move {
            vs.list(&owner, n, PageRequest::default())
                .await
                .unwrap()
                .items
                .len()
        }
    };
    let joined = t
        .put_content(&owner, c8.id, Bytes::from_static(b"two"), None, None)
        .await
        .unwrap()
        .value
        .1;
    assert_eq!(joined.id, c1.id, "the default joins the head");
    let kept = |c| UploadTarget::NewVersion {
        node_id: c8.id,
        base_version: None,
        coalesce: c,
    };
    let (_, c2) = upload(&*t, &owner, kept(false), b"three").await.unwrap();
    assert_ne!(
        c2.id, c1.id,
        "an upload with coalesce false makes a version"
    );
    let c3 = t
        .put_content_with(
            &owner,
            c8.id,
            Bytes::from_static(b"four"),
            None,
            None,
            false,
        )
        .await
        .unwrap()
        .value
        .1;
    assert_ne!(
        c3.id, c2.id,
        "putContent with coalesce false makes a version"
    );
    assert_eq!(versions(c8.id).await, 3);
    assert_eq!(h.head_of(c8.id).await, (Some(c3.id), 4));
    let (_, c4) = upload(&*t, &owner, kept(true), b"five").await.unwrap();
    assert_eq!(c4.id, c3.id, "an upload with the default joins the head");
    assert_eq!(read_all(&*t, &owner, c8.id, None).await, b"five");
    assert_eq!(versions(c8.id).await, 3);
}

/// Card FILES-SAFE, FILES-5: two sessions of one actor start from the same version. The save of
/// the first gets a version of its own, so the second one, with the same precondition, is refused
/// and nothing is lost. For `putContent` and for uploads.
async fn preconditions_stop_lost_updates(h: &dyn Harness) {
    let t = h.transfers();
    let owner = h.owner();
    let (node, v) = upload(
        &*t,
        &owner,
        new_file(h.docs(), "plan.md", OnConflict::Fail),
        b"A",
    )
    .await
    .unwrap();
    let put = |data: &'static [u8], expected: Option<VersionId>| {
        let (t, owner) = (t.clone(), owner.clone());
        async move {
            t.put_content(&owner, node.id, Bytes::from_static(data), None, expected)
                .await
                .map(|w| w.value.1)
        }
    };
    let b = put(b"B", Some(v.id)).await.unwrap();
    assert_ne!(b.id, v.id, "a save with If-Match makes its own version");
    assert_eq!(
        code(put(b"C", Some(v.id)).await),
        ErrorCode::PreconditionFailed
    );
    assert_eq!(h.head_of(node.id).await.0, Some(b.id));
    assert_eq!(read_all(&*t, &owner, node.id, None).await, b"B");

    let onto = |base: VersionId| UploadTarget::NewVersion {
        node_id: node.id,
        base_version: Some(base),
        coalesce: true,
    };
    let (_, d) = upload(&*t, &owner, onto(b.id), b"D").await.unwrap();
    assert_ne!(
        d.id, b.id,
        "an upload with base_version makes its own version"
    );
    assert_eq!(
        code(upload(&*t, &owner, onto(b.id), b"E").await),
        ErrorCode::VersionMismatch
    );
    assert_eq!(read_all(&*t, &owner, node.id, None).await, b"D");
    // A save without a precondition still joins the head.
    assert_eq!(put(b"F", None).await.unwrap().id, d.id);

    // A caller that saw the file before its upload (WebDAV): the save joins the head only when the
    // file is as it was, also when another save came after `createUpload` and kept the version ID.
    let any = || UploadTarget::NewVersion {
        node_id: node.id,
        base_version: None,
        coalesce: true,
    };
    for (between, joins) in [(None, true), (Some(&b"H"[..]), false)] {
        let seen = h.revision_of(node.id).await;
        let up = t.create_upload(&owner, request(any(), b"G")).await.unwrap();
        for hash in &up.missing {
            let data = Bytes::from_static(b"G");
            t.put_chunk(&owner, up.id, *hash, data).await.unwrap();
        }
        if let Some(data) = between {
            assert_eq!(put(data, None).await.unwrap().id, d.id);
        }
        let w = t.complete_upload_since(&owner, up.id, Some(seen)).await;
        assert_eq!(w.unwrap().value.1.id == d.id, joins);
    }
    let kept = h.versions().get(&owner, node.id, d.id).await.unwrap();
    assert_eq!(kept.content_hash, Hash::of(b"H"), "it stays in the history");
    assert_eq!(read_all(&*t, &owner, node.id, None).await, b"G");

    // A save that holds only for one node revision (WebDAV with `If-Match`): another save that came
    // between refuses it, also one that joined the head and kept the version ID.
    for (between, holds) in [(None, true), (Some(&b"J"[..]), false)] {
        let seen = h.revision_of(node.id).await;
        let up = t.create_upload(&owner, request(any(), b"I")).await.unwrap();
        for hash in &up.missing {
            let data = Bytes::from_static(b"I");
            t.put_chunk(&owner, up.id, *hash, data).await.unwrap();
        }
        if let Some(data) = between {
            put(data, None).await.unwrap();
        }
        let before = h.revision_of(node.id).await;
        let list = || async {
            let vs = h.versions();
            let page = vs.list(&owner, node.id, PageRequest::default()).await;
            let ids = page.unwrap().items.into_iter().map(|v| v.id);
            ids.collect::<Vec<_>>()
        };
        let versions = list().await;
        let w = t
            .complete_upload_checked(&owner, up.id, Some(seen), Some(seen))
            .await;
        if holds {
            let made = w.unwrap().value.1.id;
            assert!(!versions.contains(&made), "it is a version of its own");
            assert_eq!(read_all(&*t, &owner, node.id, None).await, b"I");
        } else {
            assert_eq!(code(w), ErrorCode::PreconditionFailed);
            assert_eq!(h.revision_of(node.id).await, before);
            assert_eq!(list().await, versions, "no version stays behind");
            assert_eq!(read_all(&*t, &owner, node.id, None).await, b"J");
        }
    }
}

/// Card FILES-SAFE, FILES-11: a new file gets its name in NFC, whatever form the client sent, and
/// a name that no path can reach is refused before the bytes are sent.
async fn upload_names_are_normalized(h: &dyn Harness) {
    let t = h.transfers();
    let owner = h.owner();
    let named = |name: &str, c| new_file(h.docs(), name, c);
    let (n, _) = upload(
        &*t,
        &owner,
        named("o\u{303}un.txt", OnConflict::Fail),
        b"apple",
    )
    .await
    .unwrap();
    assert_eq!(n.name, "\u{f5}un.txt");
    // The composed form is the same name.
    assert_eq!(
        code(
            upload(
                &*t,
                &owner,
                named("\u{f5}un.txt", OnConflict::Fail),
                b"apple"
            )
            .await
        ),
        ErrorCode::NameTaken
    );
    let (n, _) = upload(
        &*t,
        &owner,
        named("o\u{303}un.txt", OnConflict::Rename),
        b"apple",
    )
    .await
    .unwrap();
    assert_eq!(n.name, "\u{f5}un (2).txt");
    for bad in ["a\nb.txt", "", "..", "a/b", " a", "a "] {
        assert_eq!(
            code(
                t.create_upload(&owner, request(named(bad, OnConflict::Fail), b"x"))
                    .await
            ),
            ErrorCode::ValidationFailed,
            "{bad:?}"
        );
    }
}

/// A blob store whose first `delete_chunk` waits inside the call until the test lets it go on.
struct GatedBlobs {
    inner: Arc<MemoryBlobStore>,
    /// The chunk of the first delete.
    held: std::sync::Mutex<Option<Hash>>,
    entered: tokio::sync::Notify,
    go: tokio::sync::Notify,
}

impl GatedBlobs {
    fn new(inner: Arc<MemoryBlobStore>) -> Self {
        Self {
            inner,
            held: Default::default(),
            entered: Default::default(),
            go: Default::default(),
        }
    }
}

#[async_trait]
impl BlobStore for GatedBlobs {
    async fn put_chunk(&self, t: TenantId, h: Hash, data: Bytes) -> crate::Result<()> {
        self.inner.put_chunk(t, h, data).await
    }
    async fn get_chunk(&self, t: TenantId, h: Hash) -> crate::Result<Bytes> {
        self.inner.get_chunk(t, h).await
    }
    async fn has_chunks(&self, t: TenantId, hashes: &[Hash]) -> crate::Result<Vec<bool>> {
        self.inner.has_chunks(t, hashes).await
    }
    async fn delete_chunk(&self, t: TenantId, h: Hash) -> crate::Result<()> {
        let first = {
            let mut held = self.held.lock().unwrap();
            let first = held.is_none();
            held.get_or_insert(h);
            first
        };
        if first {
            self.entered.notify_one();
            self.go.notified().await;
        }
        self.inner.delete_chunk(t, h).await
    }
}

/// Card FILES-SAFE, FILES-4: a garbage collection that has read its candidates and is in the
/// middle of its sweep takes no chunk that a write uses again meanwhile: a `putContent`, an
/// upload, and a `putContent` of the very chunk that the sweep deletes at this moment.
async fn a_sweep_spares_reused_chunks(h: &dyn Harness, gate: &GatedBlobs) {
    let t = h.transfers();
    let owner = h.owner();
    // Three files whose first content nothing names any more (a joined save replaced it).
    let old: [&'static [u8]; 3] = [b"old one", b"old two", b"old three"];
    let mut files = Vec::new();
    for (i, data) in old.iter().enumerate() {
        let (n, _) = upload(
            &*t,
            &owner,
            new_file(h.docs(), &format!("reuse {i}.txt"), OnConflict::Fail),
            data,
        )
        .await
        .unwrap();
        let now = Bytes::from(format!("now {i}"));
        t.put_content(&owner, n.id, now, None, None).await.unwrap();
        files.push(n.id);
    }
    h.age_chunks(time::Duration::hours(100)).await;
    let work = async {
        gate.entered.notified().await;
        let held = gate.held.lock().unwrap().unwrap();
        let first = old.iter().position(|d| Hash::of(d) == held).unwrap();
        let (second, third) = ((first + 1) % 3, (first + 2) % 3);
        t.put_content(
            &owner,
            files[second],
            Bytes::from_static(old[second]),
            None,
            None,
        )
        .await
        .unwrap();
        let onto = UploadTarget::NewVersion {
            node_id: files[third],
            base_version: None,
            coalesce: true,
        };
        upload(&*t, &owner, onto, old[third]).await.unwrap();
        // The chunk that goes now: the write waits for the sweep, then stores it again.
        let again = t.put_content(
            &owner,
            files[first],
            Bytes::from_static(old[first]),
            None,
            None,
        );
        let release = async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            gate.go.notify_one();
        };
        tokio::join!(again, release).0.unwrap();
    };
    let both = async { tokio::join!(h.gc(time::Duration::hours(1)), work) };
    let (report, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), both)
        .await
        .expect("the sweep and the writes end");
    assert_eq!(report.deleted, 1, "{report:?}");
    for (file, data) in files.iter().zip(old) {
        assert_eq!(read_all(&*t, &owner, *file, None).await, data);
    }

    // An object without a record (a write that stopped after it stored the chunk, on an older
    // release) gets a record when a save uses it, so a later collection finds it.
    let tenant = owner.tenant;
    let stray: &'static [u8] = b"an object without a record";
    let hash = Hash::of(stray);
    gate.put_chunk(tenant, hash, Bytes::from_static(stray))
        .await
        .unwrap();
    for data in [stray, b"other"] {
        t.put_content(&owner, files[0], Bytes::from_static(data), None, None)
            .await
            .unwrap();
    }
    h.age_chunks(time::Duration::hours(100)).await;
    h.gc(time::Duration::hours(1)).await;
    assert_eq!(gate.has_chunks(tenant, &[hash]).await.unwrap(), [false]);
}

/// The stores of two tenants behind one diff service, with saves at chosen moments.
struct Between {
    sides: [Side; 2],
    /// One entry for each coming `open_content`: the save that runs just before it.
    saves: Saves,
    /// The same for each coming `get` of a version.
    saves_at_get: Saves,
    opens: AtomicUsize,
    /// Whether a body goes on after its last byte, and how many of the parts too many were read.
    longer: std::sync::atomic::AtomicBool,
    too_many: Arc<AtomicUsize>,
}

type Side = (TenantId, Arc<dyn Transfers>, Arc<dyn VersionStore>);
type Save = (Context, NodeId, Bytes);
type Saves = std::sync::Mutex<std::collections::VecDeque<Option<Save>>>;

impl Between {
    fn new(a: &dyn Harness, b: &dyn Harness) -> Self {
        let side = |h: &dyn Harness| (h.owner().tenant, h.transfers(), h.versions());
        Self {
            sides: [side(a), side(b)],
            saves: Default::default(),
            saves_at_get: Default::default(),
            opens: Default::default(),
            longer: Default::default(),
            too_many: Default::default(),
        }
    }
    fn side(&self, tenant: TenantId) -> &Side {
        self.sides.iter().find(|s| s.0 == tenant).unwrap()
    }
    async fn save(&self, (ctx, node, data): Save) -> VersionId {
        let t = &self.side(ctx.tenant).1;
        let w = t.put_content(&ctx, node, data, None, None).await.unwrap();
        w.value.1.id
    }
}

#[async_trait]
impl Transfers for Between {
    async fn open_content(
        &self,
        ctx: &Context,
        node: NodeId,
        version: Option<VersionId>,
        range: Option<ByteRange>,
    ) -> crate::Result<super::Content> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let save = self.saves.lock().unwrap().pop_front().flatten();
        if let Some(save) = save {
            self.save(save).await;
        }
        let t = &self.side(ctx.tenant).1;
        let mut c = t.open_content(ctx, node, version, range).await?;
        if self.longer.load(Ordering::SeqCst) {
            let read = self.too_many.clone();
            let more = futures::stream::iter(0..100).map(move |_| {
                read.fetch_add(1, Ordering::SeqCst);
                Ok(Bytes::from_static(b"more"))
            });
            c.body = c.body.chain(more).boxed();
        }
        Ok(c)
    }
    async fn create_upload(&self, _: &Context, _: NewUpload) -> crate::Result<super::Upload> {
        unimplemented!()
    }
    async fn get_upload(&self, _: &Context, _: UploadId) -> crate::Result<super::Upload> {
        unimplemented!()
    }
    async fn put_chunk(&self, _: &Context, _: UploadId, _: Hash, _: Bytes) -> crate::Result<()> {
        unimplemented!()
    }
    async fn complete_upload_checked(
        &self,
        _: &Context,
        _: UploadId,
        _: Option<i64>,
        _: Option<i64>,
    ) -> crate::Result<Written<(Node, Version)>> {
        unimplemented!()
    }
    async fn abort_upload(&self, _: &Context, _: UploadId) -> crate::Result<()> {
        unimplemented!()
    }
    async fn put_content_with(
        &self,
        _: &Context,
        _: NodeId,
        _: Bytes,
        _: Option<String>,
        _: Option<VersionId>,
        _: bool,
    ) -> crate::Result<Written<(Node, Version)>> {
        unimplemented!()
    }
    async fn content_grant(
        &self,
        _: &Context,
        _: NodeId,
        _: Option<VersionId>,
        _: super::Disposition,
    ) -> crate::Result<(String, super::ContentClaims)> {
        unimplemented!()
    }
    async fn open_granted(
        &self,
        _: &str,
        _: Option<ByteRange>,
    ) -> crate::Result<(super::Content, super::ContentClaims)> {
        unimplemented!()
    }
}

#[async_trait]
impl VersionStore for Between {
    async fn list_filtered(
        &self,
        ctx: &Context,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> crate::Result<crate::paging::Page<Version>> {
        let vs = &self.side(ctx.tenant).2;
        vs.list_filtered(ctx, node, filter, page).await
    }
    async fn get(&self, ctx: &Context, node: NodeId, v: VersionId) -> crate::Result<Version> {
        let save = self.saves_at_get.lock().unwrap().pop_front().flatten();
        if let Some(save) = save {
            self.save(save).await;
        }
        self.side(ctx.tenant).2.get(ctx, node, v).await
    }
    async fn restore(
        &self,
        _: &Context,
        _: NodeId,
        _: VersionId,
    ) -> crate::Result<Written<Version>> {
        unimplemented!()
    }
    async fn set_label(
        &self,
        _: &Context,
        _: NodeId,
        _: VersionId,
        _: Option<String>,
    ) -> crate::Result<Written<Version>> {
        unimplemented!()
    }
}

/// A diff plugin that answers with the two contents and counts its runs.
struct Counted(Arc<AtomicUsize>);

impl crate::versions::DiffPlugin for Counted {
    fn id(&self) -> &str {
        "counted@1.0.0"
    }
    fn matches(&self, _: &crate::versions::diff::ContentInfo<'_>) -> Option<u32> {
        Some(1000)
    }
    fn diff(&self, old: &[u8], new: &[u8]) -> crate::Result<crate::versions::DiffResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let text = |b: &[u8]| Some(String::from_utf8(b.to_vec()).unwrap());
        let mut r = crate::versions::plugins::binary_result(0, 0, false);
        r.plugin = self.id().into();
        r.changes[0].old = text(old);
        r.changes[0].new = text(new);
        Ok(r)
    }
}

/// Card DIFF-1: a comparison reads the content that it selected and keeps results per workspace.
async fn a_comparison_reads_what_it_selected(h: &dyn Harness, other: &dyn Harness) {
    use crate::versions::diff::{DiffRegistry, DiffService, MAX_ATTEMPTS, PluginDiffService};
    const OLD: &[u8] = b"first.";
    const NEW: &[u8] = b"second";

    let between = Arc::new(Between::new(h, other));
    // The same two contents in both tenants. The editor's saves join the editor's version.
    let mut files = Vec::new();
    for side in [h, other] {
        let owner = side.owner();
        let editor = side.user_with(Role::Edit, side.docs()).await;
        let target = new_file(side.docs(), "compare.txt", OnConflict::Fail);
        let t = side.transfers();
        let (node, v1) = upload(&*t, &owner, target, OLD).await.unwrap();
        h.know(&node);
        let v2 = between
            .save((editor.clone(), node.id, Bytes::from_static(NEW)))
            .await;
        assert_ne!(v1.id, v2);
        files.push((owner, editor, node.id, v1.id, v2));
    }
    let (owner, editor, node, v1, v2) = files.remove(0);
    let (other_owner, _, other_node, other_v1, other_v2) = files.remove(0);

    let runs = Arc::new(AtomicUsize::new(0));
    let ran = || runs.load(Ordering::SeqCst);
    let diffs = PluginDiffService::with_registry(
        h.nodes(),
        between.clone(),
        between.clone(),
        DiffRegistry::new(vec![Box::new(Counted(runs.clone()))]),
    );
    let save = |data: &[u8]| (editor.clone(), node, Bytes::copy_from_slice(data));
    let next = |saves: Vec<Option<Save>>| *between.saves.lock().unwrap() = saves.into();
    let compare = async || {
        let r = diffs.diff(&owner, node, v1, v2, None).await?;
        assert_eq!(r.changes[0].old.as_deref(), Some("first."));
        assert_eq!((r.from, r.to), (Some(v1), Some(v2)));
        crate::Result::Ok(r.changes[0].new.clone().unwrap())
    };

    // A save before each of the reads: the head of the new version, the old one, the new one.
    for before in 0..3 {
        let (selected, late) = (format!("chosen {before}"), format!("later {before}."));
        assert_eq!(between.save(save(selected.as_bytes())).await, v2);
        let mut saves = vec![None; before];
        saves.push(Some(save(late.as_bytes())));
        next(saves);
        assert_eq!(compare().await.unwrap(), late);
        // The selected content again.
        assert_eq!(between.save(save(selected.as_bytes())).await, v2);
        assert_eq!(compare().await.unwrap(), selected, "a save before {before}");
    }
    between.save(save(NEW)).await;
    assert_eq!(compare().await.unwrap(), "second");

    // Another tenant with the same contents gets a result of its own.
    let before = ran();
    for _ in 0..2 {
        let r = diffs
            .diff(&other_owner, other_node, other_v1, other_v2, None)
            .await
            .unwrap();
        assert_eq!(r.changes[0].new.as_deref(), Some("second"));
        assert_eq!(ran(), before + 1, "one run in this tenant, then the cache");
    }

    // A file that changes at each try: a clear answer, and nothing was compared.
    let busy = || {
        let contents: [&[u8]; 3] = [b"sixth.", NEW, b"eighth"];
        assert_eq!(contents.len(), MAX_ATTEMPTS);
        next(contents.map(|c| Some(save(c))).into());
        between.opens.store(0, Ordering::SeqCst);
    };
    let before = ran();
    busy();
    assert_eq!(code(compare().await), ErrorCode::Conflict);
    assert_eq!(between.opens.load(Ordering::SeqCst), MAX_ATTEMPTS);
    assert_eq!(ran(), before);
    assert_eq!(compare().await.unwrap(), "eighth");
    // The same for the plugins that match.
    between.save(save(NEW)).await;
    busy();
    assert_eq!(code(diffs.plugins(&owner, node).await), ErrorCode::Conflict);
    next(vec![Some(save(b"ninth."))]);
    assert_eq!(
        diffs.plugins(&owner, node).await.unwrap()[0].name,
        "counted"
    );

    // The head of a large content is a ranged read. The save changes only bytes after the range,
    // or leaves no bytes at all.
    let large = |last: &str| format!("{}{last}", "x".repeat(5000));
    between.save(save(large("1").as_bytes())).await;
    next(vec![Some(save(large("2").as_bytes()))]);
    between.opens.store(0, Ordering::SeqCst);
    assert_eq!(compare().await.unwrap(), large("2"));
    assert_eq!(between.opens.load(Ordering::SeqCst), 1 + 3);
    next(vec![Some(save(b""))]);
    assert_eq!(compare().await.unwrap(), "");
    // An empty content that was selected is checked like any other.
    next(vec![Some(save(b"filled"))]);
    assert_eq!(compare().await.unwrap(), "filled");
    between.save(save(b"")).await;
    *between.saves_at_get.lock().unwrap() = [None, Some(save(b"filled"))].into();
    let same = diffs.diff(&owner, node, v2, v2, None).await.unwrap();
    assert!(same.changes.is_empty(), "one version equals itself");

    // A body with more bytes than its version is not read to its end.
    between.save(save(b"tenth.")).await;
    let before = ran();
    between.longer.store(true, Ordering::SeqCst);
    assert!(matches!(compare().await, Err(Error::Internal(_))));
    assert_eq!(between.too_many.load(Ordering::SeqCst), 1);
    assert_eq!(ran(), before);
}

/// A diff plugin for file names with this ending, which may fail on every content.
struct ByName {
    id: &'static str,
    ending: &'static str,
    priority: u32,
    fails: bool,
}

impl crate::versions::DiffPlugin for ByName {
    fn id(&self) -> &str {
        self.id
    }
    fn matches(&self, info: &crate::versions::diff::ContentInfo<'_>) -> Option<u32> {
        info.name.ends_with(self.ending).then_some(self.priority)
    }
    fn diff(&self, _: &[u8], _: &[u8]) -> crate::Result<crate::versions::DiffResult> {
        if self.fails {
            return Err(Error::Internal("not this content".into()));
        }
        let mut r = crate::versions::plugins::binary_result(0, 1, false);
        r.plugin = self.id.into();
        Ok(r)
    }
}

/// Backlog T-570: when the first plugin fails, the name of the file says which one comes next. A
/// file with the same contents and another name does not get that plugin's kept result.
async fn a_kept_fallback_is_for_the_same_plugins_only(h: &dyn Harness) {
    use crate::versions::diff::{DiffRegistry, DiffService, PluginDiffService};
    let by_name = |id, ending, priority, fails| -> Box<dyn crate::versions::DiffPlugin> {
        Box::new(ByName {
            id,
            ending,
            priority,
            fails,
        })
    };
    let diffs = PluginDiffService::with_registry(
        h.nodes(),
        h.versions(),
        h.transfers(),
        DiffRegistry::new(vec![
            by_name("first@1.0.0", "", 30, true),
            by_name("better@1.0.0", ".better", 20, false),
            by_name("plain@1.0.0", "", 10, false),
        ]),
    );
    let owner = h.owner();
    let editor = h.user_with(Role::Edit, h.docs()).await;
    let t = h.transfers();
    for (name, plugin) in [
        ("a.txt", "plain@1.0.0"),
        ("a.better", "better@1.0.0"),
        ("b.txt", "plain@1.0.0"),
    ] {
        let target = new_file(h.docs(), name, OnConflict::Fail);
        let (node, v1) = upload(&*t, &owner, target, b"old").await.unwrap();
        h.know(&node);
        let new = Bytes::from_static(b"new");
        let saved = t.put_content(&editor, node.id, new, None, None).await;
        let v2 = saved.unwrap().value.1.id;
        assert_ne!(v1.id, v2);
        let r = diffs.diff(&owner, node.id, v1.id, v2, None).await.unwrap();
        assert_eq!(r.plugin, plugin, "{name}");
    }
}

struct MemoryHarness(World);

#[async_trait]
impl Harness for MemoryHarness {
    fn transfers(&self) -> Arc<dyn Transfers> {
        self.0.store.clone()
    }
    fn versions(&self) -> Arc<dyn VersionStore> {
        self.0.store.clone()
    }
    fn owner(&self) -> Context {
        self.0.owner_ctx()
    }
    fn docs(&self) -> NodeId {
        self.0.docs
    }
    async fn user_with(&self, role: Role, node: NodeId) -> Context {
        self.0.user_with(role, node).await
    }
    async fn events(&self) -> Vec<EventType> {
        self.0
            .journal
            .entries(self.0.tenant)
            .iter()
            .map(|e| e.event)
            .collect()
    }
    async fn head_of(&self, node: NodeId) -> (Option<VersionId>, i64) {
        let n = self.0.nodes.get(&self.0.owner_ctx(), node).await.unwrap();
        (n.head_version, n.size_bytes)
    }
    async fn gc(&self, grace: time::Duration) -> GcReport {
        self.0
            .store
            .collect_garbage(self.0.tenant, grace)
            .await
            .unwrap()
    }
    async fn revision_of(&self, node: NodeId) -> i64 {
        self.0
            .nodes
            .get(&self.0.owner_ctx(), node)
            .await
            .unwrap()
            .revision
    }
    async fn age_chunks(&self, by: time::Duration) {
        self.0.store.age_chunks(by);
    }
    async fn copy_head(&self, from: NodeId) -> (NodeId, Option<crate::versions::Version>) {
        let w = &self.0;
        let to = super::testing::node(
            w.tenant,
            NodeId::new(),
            Some(w.docs),
            &format!("copy {}.bin", uuid::Uuid::now_v7()),
            NodeKind::File,
            w.owner,
        );
        w.authz
            .write(vec![RelationshipUpdate::Touch(tuples::node_parent(
                to.id, w.docs,
            ))])
            .await
            .unwrap();
        w.nodes.insert(to.clone());
        let id = to.id;
        (
            id,
            w.store.copy_head(&w.owner_ctx(), from, to).await.unwrap(),
        )
    }
    async fn trash(&self, node: NodeId) {
        let mut nodes = self.0.nodes.nodes.write().unwrap();
        let n = nodes.get_mut(&node).expect("the node");
        n.trashed_at = Some(crate::now());
    }
    fn nodes(&self) -> Arc<dyn NodeStore> {
        self.0.nodes.clone()
    }
    fn know(&self, node: &Node) {
        self.0.nodes.insert(node.clone());
    }
}

#[tokio::test]
async fn memory_content_store_conforms() {
    content_suite(&MemoryHarness(World::new().await)).await;
}

#[tokio::test]
async fn memory_preconditions_stop_lost_updates() {
    preconditions_stop_lost_updates(&MemoryHarness(World::new().await)).await;
}

#[tokio::test]
async fn memory_upload_names_are_normalized() {
    upload_names_are_normalized(&MemoryHarness(World::new().await)).await;
}

#[tokio::test]
async fn memory_a_comparison_reads_what_it_selected() {
    let (h, other) = (World::new().await, World::new().await);
    a_comparison_reads_what_it_selected(&MemoryHarness(h), &MemoryHarness(other)).await;
}

#[tokio::test]
async fn memory_a_kept_fallback_is_for_the_same_plugins_only() {
    a_kept_fallback_is_for_the_same_plugins_only(&MemoryHarness(World::new().await)).await;
}

#[tokio::test]
async fn memory_a_sweep_spares_reused_chunks() {
    let mut gate = None;
    let world =
        World::with_blob_store(|blobs| gate.insert(Arc::new(GatedBlobs::new(blobs))).clone()).await;
    a_sweep_spares_reused_chunks(&MemoryHarness(world), &gate.unwrap()).await;
}

/// A node store over the `nodes` table, for the Postgres suite (the nodes area builds the real
/// one). `get` and `ancestors` only.
struct PgNodes {
    pool: PgPool,
    inner: Arc<super::testing::FakeNodes>,
}

#[async_trait]
impl NodeStore for PgNodes {
    async fn root(&self, c: &Context) -> crate::Result<Node> {
        self.inner.root(c).await
    }
    async fn create(
        &self,
        c: &Context,
        r: crate::nodes::NewNode,
    ) -> crate::Result<crate::journal::Written<Node>> {
        self.inner.create(c, r).await
    }
    async fn get(&self, ctx: &Context, id: NodeId) -> crate::Result<Node> {
        let r = sqlx::query(
            "select id, parent_id, name, kind, type, head_version, size_bytes, revision, owner_id \
             from nodes where tenant_id = $1 and id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| Error::not_found("node"))?;
        let mut n = super::testing::node(
            ctx.tenant,
            id,
            r.get::<Option<uuid::Uuid>, _>("parent_id").map(NodeId),
            &r.get::<String, _>("name"),
            r.get("kind"),
            UserId(r.get("owner_id")),
        );
        n.node_type = r.get("type");
        n.head_version = r
            .get::<Option<uuid::Uuid>, _>("head_version")
            .map(VersionId);
        n.size_bytes = r.get("size_bytes");
        n.revision = r.get("revision");
        Ok(n)
    }
    async fn get_by_path(&self, c: &Context, p: &str) -> crate::Result<Node> {
        self.inner.get_by_path(c, p).await
    }
    async fn list_children(
        &self,
        c: &Context,
        p: NodeId,
        o: crate::nodes::ChildOrder,
        pg: PageRequest,
    ) -> crate::Result<crate::paging::Page<Node>> {
        self.inner.list_children(c, p, o, pg).await
    }
    async fn rename(
        &self,
        c: &Context,
        i: NodeId,
        n: String,
        o: OnConflict,
        r: Option<i64>,
    ) -> crate::Result<crate::journal::Written<Node>> {
        self.inner.rename(c, i, n, o, r).await
    }
    async fn move_node(
        &self,
        c: &Context,
        i: NodeId,
        r: crate::nodes::MoveRequest,
    ) -> crate::Result<crate::journal::Written<Node>> {
        self.inner.move_node(c, i, r).await
    }
    async fn copy(
        &self,
        c: &Context,
        i: NodeId,
        r: crate::nodes::CopyRequest,
    ) -> crate::Result<crate::journal::Written<Node>> {
        self.inner.copy(c, i, r).await
    }
    async fn trash(
        &self,
        c: &Context,
        i: NodeId,
        r: Option<i64>,
    ) -> crate::Result<crate::journal::Written<Node>> {
        self.inner.trash(c, i, r).await
    }
    async fn restore(
        &self,
        c: &Context,
        i: NodeId,
        r: crate::nodes::RestoreRequest,
    ) -> crate::Result<crate::journal::Written<Node>> {
        self.inner.restore(c, i, r).await
    }
    async fn list_trash(
        &self,
        c: &Context,
        a: bool,
        p: PageRequest,
    ) -> crate::Result<crate::paging::Page<Node>> {
        self.inner.list_trash(c, a, p).await
    }
    async fn purge(&self, c: &Context, i: NodeId) -> crate::Result<crate::journal::Written<()>> {
        self.inner.purge(c, i).await
    }
    async fn empty_trash(
        &self,
        c: &Context,
    ) -> crate::Result<(u32, Option<crate::journal::ChangeInfo>)> {
        self.inner.empty_trash(c).await
    }
    async fn path_of(&self, c: &Context, i: NodeId) -> crate::Result<String> {
        self.inner.path_of(c, i).await
    }
    async fn ancestors(&self, ctx: &Context, id: NodeId) -> crate::Result<Vec<NodeId>> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "with recursive up(id, parent_id, depth) as ( \
               select id, parent_id, 0 from nodes where tenant_id = $1 and id = $2 \
               union all select n.id, n.parent_id, up.depth + 1 from nodes n \
               join up on n.id = up.parent_id where n.tenant_id = $1) \
             select id from up where depth > 0 order by depth desc",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids.into_iter().map(NodeId).collect())
    }
}

struct PgHarness {
    pool: PgPool,
    store_pool: PgPool,
    tenant: TenantId,
    owner: UserId,
    docs: NodeId,
    authz: Arc<MemoryAuthz>,
    nodes: Arc<PgNodes>,
    store: Arc<PgContentStore>,
}

/// A second pool on the test database whose connections set `ruum.system = on`, so the harness
/// can seed and check rows across row-level security. The store under test uses the plain pool.
async fn system_pool(pool: &PgPool) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("select set_config('ruum.system', 'on', false)")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap()
}

impl PgHarness {
    async fn new(store_pool: PgPool) -> Self {
        Self::with_blobs(store_pool, Arc::new(MemoryBlobStore::default())).await
    }

    async fn with_blobs(store_pool: PgPool, blobs: Arc<dyn BlobStore>) -> Self {
        let pool = system_pool(&store_pool).await;
        let tenant = TenantId::new();
        let owner = UserId::new();
        let root = NodeId::new();
        let docs = NodeId::new();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
             values ($1, 'mine', 'personal', 'personal', $2, 'user', $3)",
        )
        .bind(tenant.0)
        .bind(root.0)
        .bind(owner.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, $3, true, 'Owner')",
        )
        .bind(owner.0)
        .bind(tenant.0)
        .bind(format!("{}@example.test", owner.0))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into memberships (tenant_id, user_id, role, created_kind, created_by) \
             values ($1, $2, 'owner', 'user', $2)",
        )
        .bind(tenant.0)
        .bind(owner.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        for (id, parent, name) in [(root, None, "root"), (docs, Some(root), "Docs")] {
            sqlx::query(
                "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, \
                 created_kind, created_by, updated_kind, updated_by) \
                 values ($1, $2, $3, $4, 'folder', $5, 'user', $5, 'user', $5)",
            )
            .bind(id.0)
            .bind(tenant.0)
            .bind(parent.map(|p: NodeId| p.0))
            .bind(name)
            .bind(owner.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let authz = Arc::new(MemoryAuthz::default());
        authz
            .write(vec![
                RelationshipUpdate::Touch(tuples::personal_root_owner(root, owner)),
                RelationshipUpdate::Touch(tuples::node_tenant(root, tenant)),
                RelationshipUpdate::Touch(tuples::node_parent(docs, root)),
            ])
            .await
            .unwrap();
        let nodes = Arc::new(PgNodes {
            pool: pool.clone(),
            inner: Arc::new(super::testing::FakeNodes {
                nodes: Default::default(),
                authz: authz.clone(),
                journal: Default::default(),
            }),
        });
        let store = Arc::new(PgContentStore::new(
            store_pool.clone(),
            authz.clone(),
            nodes.clone(),
            blobs,
            ContentSigner::random(),
        ));
        Self {
            pool,
            store_pool,
            tenant,
            owner,
            docs,
            authz,
            nodes,
            store,
        }
    }
}

#[async_trait]
impl Harness for PgHarness {
    fn transfers(&self) -> Arc<dyn Transfers> {
        self.store.clone()
    }
    fn versions(&self) -> Arc<dyn VersionStore> {
        self.store.clone()
    }
    fn owner(&self) -> Context {
        Context {
            tenant: self.tenant,
            actor: Actor::user(self.owner),
            scope: None,
            idempotency_key: None,
        }
    }
    fn docs(&self) -> NodeId {
        self.docs
    }
    async fn user_with(&self, role: Role, node: NodeId) -> Context {
        let u = UserId::new();
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, $3, true, 'User')",
        )
        .bind(u.0)
        .bind(self.tenant.0)
        .bind(format!("{}@example.test", u.0))
        .execute(&self.pool)
        .await
        .unwrap();
        self.authz
            .write(vec![RelationshipUpdate::Touch(
                crate::authz::Relationship {
                    object: crate::authz::ObjectRef::node(node),
                    relation: role.relation().to_string(),
                    subject: crate::authz::SubjectRef::user(u),
                },
            )])
            .await
            .unwrap();
        Context {
            actor: Actor::user(u),
            ..self.owner()
        }
    }
    async fn events(&self) -> Vec<EventType> {
        sqlx::query("select type from journal where tenant_id = $1 order by seq")
            .bind(self.tenant.0)
            .fetch_all(&self.pool)
            .await
            .unwrap()
            .iter()
            .map(|r| EventType::parse(&r.get::<String, _>("type")).unwrap())
            .collect()
    }
    async fn head_of(&self, node: NodeId) -> (Option<VersionId>, i64) {
        let r = sqlx::query(
            "select head_version, size_bytes from nodes where tenant_id = $1 and id = $2",
        )
        .bind(self.tenant.0)
        .bind(node.0)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        (
            r.get::<Option<uuid::Uuid>, _>("head_version")
                .map(VersionId),
            r.get("size_bytes"),
        )
    }
    async fn gc(&self, grace: time::Duration) -> GcReport {
        self.store
            .collect_garbage(self.tenant, grace)
            .await
            .unwrap()
    }
    async fn revision_of(&self, node: NodeId) -> i64 {
        sqlx::query_scalar("select revision from nodes where id = $1")
            .bind(node.0)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
    async fn age_chunks(&self, by: time::Duration) {
        sqlx::query(
            "update chunks set created_at = created_at - $2 * interval '1 second', \
             last_marked_at = last_marked_at - $2 * interval '1 second' where tenant_id = $1",
        )
        .bind(self.tenant.0)
        .bind(by.whole_seconds() as f64)
        .execute(&self.pool)
        .await
        .unwrap();
    }
    async fn copy_head(&self, from: NodeId) -> (NodeId, Option<crate::versions::Version>) {
        let to = NodeId::new();
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, \
             created_kind, created_by, updated_kind, updated_by) \
             values ($1, $2, $3, $4, 'file', $5, 'user', $5, 'user', $5)",
        )
        .bind(to.0)
        .bind(self.tenant.0)
        .bind(self.docs.0)
        .bind(format!("copy {}.bin", to.0))
        .bind(self.owner.0)
        .execute(&self.pool)
        .await
        .unwrap();
        self.authz
            .write(vec![RelationshipUpdate::Touch(tuples::node_parent(
                to, self.docs,
            ))])
            .await
            .unwrap();
        let ctx = self.owner();
        let mut tx = crate::journal::postgres::begin_tenant(&self.store_pool, ctx.tenant)
            .await
            .unwrap();
        let v = crate::blobs::postgres::copy_head(&mut tx, &ctx, from, to)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (to, v)
    }
    async fn trash(&self, node: NodeId) {
        sqlx::query(
            "update nodes set trashed_at = now(), trash_root = id, \
             purge_after = now() + interval '30 days' where tenant_id = $1 and id = $2",
        )
        .bind(self.tenant.0)
        .bind(node.0)
        .execute(&self.pool)
        .await
        .unwrap();
    }
    fn nodes(&self) -> Arc<dyn NodeStore> {
        self.nodes.clone()
    }
    fn know(&self, _: &Node) {} // Both harnesses use the tables of one database.
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_content_store_conforms(pool: PgPool) {
    let h = PgHarness::new(pool.clone()).await;
    content_suite(&h).await;
    // The relationship of the new file reached the engine through the outbox.
    let pending = crate::authz::outbox::pending_count(&pool).await.unwrap();
    assert_eq!(pending, 0);
    // Maintenance (expiry, retention, garbage collection) runs.
    h.store
        .maintain(h.tenant, crate::blobs::gc::DEFAULT_GRACE)
        .await
        .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_preconditions_stop_lost_updates(pool: PgPool) {
    preconditions_stop_lost_updates(&PgHarness::new(pool).await).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_upload_names_are_normalized(pool: PgPool) {
    upload_names_are_normalized(&PgHarness::new(pool).await).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_comparison_reads_what_it_selected(pool: PgPool) {
    let h = PgHarness::new(pool.clone()).await;
    let other = PgHarness::new(pool).await;
    a_comparison_reads_what_it_selected(&h, &other).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_kept_fallback_is_for_the_same_plugins_only(pool: PgPool) {
    a_kept_fallback_is_for_the_same_plugins_only(&PgHarness::new(pool).await).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_sweep_spares_reused_chunks(pool: PgPool) {
    let gate = Arc::new(GatedBlobs::new(Arc::new(MemoryBlobStore::default())));
    let h = PgHarness::with_blobs(pool, gate.clone()).await;
    a_sweep_spares_reused_chunks(&h, &gate).await;
}

/// Card FILES-SAFE, FILES-4: a copy shares the chunks of a head that it does not lock. It uses only
/// chunks with a fresh mark (a collection leaves those alone), and `hold_heads`, which `copyNode`
/// runs before its transaction, makes them fresh.
#[sqlx::test(migrations = "../../migrations")]
async fn a_copy_uses_only_chunks_that_a_collection_leaves(pool: PgPool) {
    let h = PgHarness::new(pool.clone()).await;
    let owner = h.owner();
    let (node, _) = upload(
        &*h.transfers(),
        &owner,
        new_file(h.docs(), "old.txt", OnConflict::Fail),
        b"stored long ago",
    )
    .await
    .unwrap();
    h.age_chunks(time::Duration::hours(100)).await;
    let mut tx = crate::journal::postgres::begin_tenant(&pool, owner.tenant)
        .await
        .unwrap();
    // The check is before the first write, so the target does not matter.
    let refused = crate::blobs::postgres::copy_head(&mut tx, &owner, node.id, h.docs()).await;
    assert_eq!(code(refused), ErrorCode::Conflict);
    drop(tx);
    crate::blobs::postgres::hold_heads(&pool, owner.tenant, &[node.id])
        .await
        .unwrap();
    let (copy, version) = h.copy_head(node.id).await;
    assert!(version.is_some());
    assert_eq!(
        read_all(&*h.transfers(), &owner, copy, None).await,
        b"stored long ago"
    );
}

/// Card FILES-SAFE, FILES-4: `copyNode` itself marks the chunks of what it copies, so it copies a file
/// that was stored long ago, and a collection afterwards leaves the content of the copy.
#[sqlx::test(migrations = "../../migrations")]
async fn copy_node_holds_the_chunks_of_old_files(pool: PgPool) {
    let h = PgHarness::new(pool.clone()).await;
    let owner = h.owner();
    let (node, _) = upload(
        &*h.transfers(),
        &owner,
        new_file(h.docs(), "old.txt", OnConflict::Fail),
        b"stored long ago",
    )
    .await
    .unwrap();
    h.age_chunks(time::Duration::hours(100)).await;
    let nodes = crate::nodes::postgres::PgNodeStore::new(h.store_pool.clone(), h.authz.clone());
    let to = crate::nodes::CopyRequest {
        parent_id: h.docs(),
        name: Some("copy.txt".into()),
        on_conflict: OnConflict::Fail,
    };
    let copy = nodes.copy(&owner, node.id, to).await.unwrap().value;
    assert_eq!(h.gc(time::Duration::hours(1)).await.deleted, 0);
    assert_eq!(
        read_all(&*h.transfers(), &owner, copy.id, None).await,
        b"stored long ago"
    );
}

/// Card FILES-SAFE, FILES-4 (Kimi's independent review): a restore locks the version that it restores.
/// When the retention deletes that version first, the restore answers `404` and makes no version.
#[sqlx::test(migrations = "../../migrations")]
async fn a_restore_of_a_version_that_goes_is_a_404(pool: PgPool) {
    use std::time::Duration;
    let h = PgHarness::new(pool.clone()).await;
    let owner = h.owner();
    let (node, first) = upload(
        &*h.transfers(),
        &owner,
        new_file(h.docs(), "restore.txt", OnConflict::Fail),
        b"first",
    )
    .await
    .unwrap();
    let editor = h.user_with(Role::Edit, h.docs()).await;
    h.transfers()
        .put_content(&editor, node.id, Bytes::from_static(b"second"), None, None)
        .await
        .unwrap();
    let head = h.head_of(node.id).await;
    assert_ne!(head.0, Some(first.id));
    // The retention, as `prune` does it, not yet committed.
    let mut prune = crate::journal::postgres::begin_tenant(&pool, owner.tenant)
        .await
        .unwrap();
    sqlx::query("delete from versions where tenant_id = $1 and id = $2")
        .bind(owner.tenant.0)
        .bind(first.id.0)
        .execute(&mut *prune)
        .await
        .unwrap();
    let (versions, ctx) = (h.versions(), owner.clone());
    let restore = tokio::spawn(async move { versions.restore(&ctx, node.id, first.id).await });
    let waits = "select exists (select 1 from pg_stat_activity where datname = current_database() \
                 and wait_event_type = 'Lock')";
    let start = std::time::Instant::now();
    while !sqlx::query_scalar::<_, bool>(waits)
        .fetch_one(&pool)
        .await
        .unwrap()
    {
        assert!(start.elapsed() < Duration::from_secs(20), "no wait");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    prune.commit().await.unwrap();
    assert_eq!(code(restore.await.unwrap()), ErrorCode::NotFound);
    assert_eq!(h.head_of(node.id).await, head);
}

/// Card PLAN-2, T-314: the commit of an upload waits while the limit lock of the tenant is held
/// (a plan change or a counted write), and then checks the storage quota again under the plan
/// written meanwhile: an upload admitted on a larger plan is refused at its commit when the
/// smaller plan has no room for it.
#[sqlx::test(migrations = "../../migrations")]
async fn a_file_commit_waits_for_the_limit_lock(pool: PgPool) {
    use std::time::Duration;
    let h = PgHarness::new(pool.clone()).await;
    let owner = h.owner();
    let t = h.transfers();
    // The space uses exactly the storage of the free plan (5 GiB), on the personal plan.
    let free = crate::tenants::tenant_limits(crate::tenants::Plan::Free, 1).storage_bytes;
    sqlx::query("update nodes set size_bytes = $2 where id = $1")
        .bind(h.docs.0)
        .bind(free)
        .execute(&h.pool)
        .await
        .unwrap();
    let start = |name: &'static str| {
        let (t, owner) = (t.clone(), owner.clone());
        let docs = h.docs;
        async move {
            let data = name.as_bytes();
            let req = request(new_file(docs, name, OnConflict::Fail), data);
            let up = t.create_upload(&owner, req.clone()).await.unwrap();
            let mut off = 0usize;
            for c in &req.chunks {
                let part = Bytes::copy_from_slice(&data[off..off + c.size as usize]);
                off += c.size as usize;
                if up.missing.contains(&c.hash) {
                    t.put_chunk(&owner, up.id, c.hash, part).await.unwrap();
                }
            }
            up.id
        }
    };
    let held = start("held.txt").await;
    let later = start("later.txt").await;
    // A plan change holds the lock and moves the space to Free.
    let mut lock = h.pool.begin().await.unwrap();
    sqlx::query("select 1 from tenants where id = $1 for no key update")
        .bind(h.tenant.0)
        .execute(&mut *lock)
        .await
        .unwrap();
    let (tt, o) = (t.clone(), owner.clone());
    let done = tokio::spawn(async move { tt.complete_upload(&o, held).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!done.is_finished(), "the commit waits for the lock");
    sqlx::query("update tenants set plan = 'free' where id = $1")
        .bind(h.tenant.0)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(10), done)
        .await
        .expect("the commit goes on")
        .unwrap()
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::QuotaExceeded, "{e:?}");
    // Back on Personal, an upload commits.
    let mut back = h.pool.begin().await.unwrap();
    sqlx::query("update tenants set plan = 'personal' where id = $1")
        .bind(h.tenant.0)
        .execute(&mut *back)
        .await
        .unwrap();
    back.commit().await.unwrap();
    t.complete_upload(&owner, later).await.unwrap();
}
