//! Card FILESAFE2: the largest file of the plan is checked again when content is committed (a
//! completion and a direct save), because the plan may change after the first check. Both stores.
//!
//! The tests lower the plan table of the process ([`configure_plans`]), so they have a test binary
//! of their own and run one after the other.

use async_trait::async_trait;
use bytes::Bytes;
use futures::future::BoxFuture;
use ruum_core::actor::{Actor, Context};
use ruum_core::authz::memory::MemoryAuthz;
use ruum_core::authz::{Authz, RelationshipUpdate, tuples};
use ruum_core::blobs::memory::MemoryBlobStore;
use ruum_core::blobs::postgres::PgContentStore;
use ruum_core::blobs::testing::World;
use ruum_core::blobs::{
    BlobStore, ContentSigner, Hash, NewUpload, Transfers, UploadTarget, chunk, chunking_for,
};
use ruum_core::error::{Error, ErrorCode, Result};
use ruum_core::ids::{NodeId, TenantId, UserId};
use ruum_core::nodes::OnConflict;
use ruum_core::nodes::postgres::PgNodeStore;
use ruum_core::tenants::limits::{PlanTable, configure_plans};
use sqlx::PgPool;
use std::sync::{Arc, Mutex};

/// The largest file of the smaller plan in these tests.
const SMALL: i64 = 10;

/// One test at a time changes the plan table.
static PLANS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Sets the largest file of the free plan. The other plans keep their numbers.
fn free_plan_file(max_file_bytes: i64) {
    let mut plans = PlanTable::default();
    plans.free.max_file_bytes = max_file_bytes;
    configure_plans(plans);
}

/// A blob store that runs a piece of work inside its next `put_chunk`.
#[derive(Default)]
struct WorkOnPut {
    inner: MemoryBlobStore,
    work: Mutex<Option<BoxFuture<'static, ()>>>,
}

#[async_trait]
impl BlobStore for WorkOnPut {
    async fn put_chunk(&self, t: TenantId, h: Hash, data: Bytes) -> Result<()> {
        let work = self.work.lock().unwrap().take();
        if let Some(work) = work {
            work.await;
        }
        self.inner.put_chunk(t, h, data).await
    }
    async fn get_chunk(&self, t: TenantId, h: Hash) -> Result<Bytes> {
        self.inner.get_chunk(t, h).await
    }
    async fn has_chunks(&self, t: TenantId, hashes: &[Hash]) -> Result<Vec<bool>> {
        self.inner.has_chunks(t, hashes).await
    }
    async fn delete_chunk(&self, t: TenantId, h: Hash) -> Result<()> {
        self.inner.delete_chunk(t, h).await
    }
}

fn code<T: std::fmt::Debug>(r: Result<T>) -> ErrorCode {
    match r {
        Err(Error::Api(e)) => e.code,
        other => panic!("expected an API error, got {other:?}"),
    }
}

/// Starts an upload of `data` and sends its one chunk.
async fn sent(
    t: &dyn Transfers,
    ctx: &Context,
    target: UploadTarget,
    data: &'static [u8],
) -> ruum_core::ids::UploadId {
    let params = chunking_for(data.len() as u64, Some("text/plain"));
    let chunks = chunk(data, params.clone());
    let hash = chunks[0].hash;
    let up = t
        .create_upload(
            ctx,
            NewUpload {
                target,
                content_type: Some("text/plain".into()),
                chunking: params.id.to_string(),
                size: data.len() as u64,
                content_hash: Hash::of(data),
                chunks,
            },
        )
        .await
        .unwrap();
    t.put_chunk(ctx, up.id, hash, Bytes::from_static(data))
        .await
        .unwrap();
    up.id
}

/// `set_plan(true)` gives the tenant the plan with the small file limit, `set_plan(false)` the
/// larger one.
async fn a_smaller_plan_refuses_a_larger_file_at_the_commit<F>(
    t: &dyn Transfers,
    ctx: &Context,
    docs: NodeId,
    blobs: &WorkOnPut,
    set_plan: F,
) where
    F: Fn(bool) -> BoxFuture<'static, ()>,
{
    let new_file = |name: &str| UploadTarget::NewFile {
        parent_id: docs,
        name: name.into(),
        on_conflict: OnConflict::Fail,
    };
    set_plan(false).await;
    let first = sent(t, ctx, new_file("first.txt"), b"first").await;
    let file = t.complete_upload(ctx, first).await.unwrap().value.0;
    let onto = UploadTarget::NewVersion {
        node_id: file.id,
        base_version: None,
        coalesce: false,
    };

    // Uploads that began under the larger plan: a new file and a new version.
    let created = sent(
        t,
        ctx,
        new_file("large.txt"),
        b"a new file that is too large",
    )
    .await;
    let version = sent(t, ctx, onto, b"a new version that is too large").await;
    set_plan(true).await;
    for (what, id) in [("a new file", created), ("a new version", version)] {
        let refused = code(t.complete_upload(ctx, id).await);
        assert_eq!(refused, ErrorCode::PayloadTooLarge, "{what}");
    }

    // A direct save: the plan changes after its first check, while its chunk is stored.
    set_plan(false).await;
    *blobs.work.lock().unwrap() = Some(set_plan(true));
    let data = Bytes::from_static(b"a direct save that is too large");
    let refused = code(t.put_content(ctx, file.id, data.clone(), None, None).await);
    assert!(
        blobs.work.lock().unwrap().is_none(),
        "the first check passed"
    );
    assert_eq!(refused, ErrorCode::PayloadTooLarge, "a direct save");

    // Under the larger plan again, the same writes are allowed.
    set_plan(false).await;
    t.complete_upload(ctx, created).await.unwrap();
    t.complete_upload(ctx, version).await.unwrap();
    t.put_content(ctx, file.id, data, None, None).await.unwrap();
}

#[tokio::test]
async fn memory_a_smaller_plan_refuses_a_larger_file_at_the_commit() {
    let _one = PLANS.lock().await;
    let blobs = Arc::new(WorkOnPut::default());
    let w = World::with_blob_store(|_| blobs.clone()).await;
    // Without a tenant store every tenant is on the free plan, so the plan itself changes.
    let set_plan = |small: bool| -> BoxFuture<'static, ()> {
        Box::pin(async move {
            free_plan_file(if small { SMALL } else { 1000 });
        })
    };
    a_smaller_plan_refuses_a_larger_file_at_the_commit(
        &*w.store,
        &w.owner_ctx(),
        w.docs,
        &blobs,
        set_plan,
    )
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_smaller_plan_refuses_a_larger_file_at_the_commit(pool: PgPool) {
    let _one = PLANS.lock().await;
    free_plan_file(SMALL);
    let (tenant, owner) = (TenantId::new(), UserId::new());
    let (root, docs) = (NodeId::new(), NodeId::new());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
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
         values ($1, $2, 'owner@example.test', true, 'Owner')",
    )
    .bind(owner.0)
    .bind(tenant.0)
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
    for (id, parent, name) in [(root, None, "root"), (docs, Some(root.0), "Docs")] {
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, \
             created_kind, created_by, updated_kind, updated_by) \
             values ($1, $2, $3, $4, 'folder', $5, 'user', $5, 'user', $5)",
        )
        .bind(id.0)
        .bind(tenant.0)
        .bind(parent)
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
    let blobs = Arc::new(WorkOnPut::default());
    let store = PgContentStore::new(
        pool.clone(),
        authz.clone(),
        Arc::new(PgNodeStore::new(pool.clone(), authz)),
        blobs.clone(),
        ContentSigner::random(),
    );
    let set_plan = |small: bool| -> BoxFuture<'static, ()> {
        let pool = pool.clone();
        Box::pin(async move {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("select set_config('ruum.system', 'on', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("update tenants set plan = $2::plan where id = $1")
                .bind(tenant.0)
                .bind(if small { "free" } else { "personal" })
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        })
    };
    let ctx = Context {
        tenant,
        actor: Actor::user(owner),
        scope: None,
        idempotency_key: None,
    };
    a_smaller_plan_refuses_a_larger_file_at_the_commit(&store, &ctx, docs, &blobs, set_plan).await;
}
