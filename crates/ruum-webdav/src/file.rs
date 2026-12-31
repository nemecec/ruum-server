//! Open files: a reader over [`Transfers::open_content`] with ranges, and a writer that spools
//! the body of a PUT and stores it as one new version through the upload flow.
//!
//! [`Transfers::open_content`]: ruum_core::blobs::Transfers::open_content

use crate::error::fs_error;
use crate::fs::Meta;
use axum::http::StatusCode;
use bytes::{Buf, Bytes};
use dav_server::fs::{DavFile, DavMetaData, FsError, FsFuture, FsResult};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use ruum_core::Services;
use ruum_core::actor::Context;
use ruum_core::blobs::{ByteRange, ChunkRef, ChunkingParams, Hash, NewUpload, UploadTarget};
use ruum_core::error::ErrorCode;
use ruum_core::ids::TenantId;
use ruum_core::nodes::{Node, OnConflict};
use ruum_core::tenants::Plan;
use ruum_core::tenants::limits::{plan_limits, tenant_limits};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::io::AsyncWriteExt;

// The chunks follow `ruum_core::blobs::chunking_for`, so a file gets the same chunks through
// WebDAV and through REST or the CLI.

// ------------------------------------------------------------------------------------- limits

// The spool folder of a server on staging is a volume of 2 GiB (`spool` in
// deploy/staging/charts/ruum/templates/server.yaml). All spool files together stay below it.

/// Provisional: the bytes of all spool files of this process at once (1792 MiB).
pub const DEFAULT_MAX_GLOBAL_SPOOL_BYTES: u64 = 1792 << 20;
/// Provisional: the bytes of the spool files of one tenant at once (1536 MiB). So this is also the
/// largest file of a WebDAV upload; the upload flow of REST and the CLI has no such limit. A
/// part of the budget is always left for the other tenants.
pub const DEFAULT_MAX_TENANT_SPOOL_BYTES: u64 = 1536 << 20;
/// Provisional: the writes of one tenant at once. It bounds the open files; a team whose people
/// save at the same time stays far below it.
pub const DEFAULT_MAX_TENANT_CONCURRENT_PUTS: usize = 64;

/// Limits on temporary files spooled by in-flight WebDAV writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpoolLimits {
    /// Total bytes of in-flight WebDAV spool files across all tenants.
    pub max_global_bytes: u64,
    /// Total bytes of in-flight WebDAV spool files for one tenant.
    pub max_tenant_bytes: u64,
    /// Concurrent in-flight spooled writes for one tenant.
    pub max_tenant_concurrent: usize,
}

impl Default for SpoolLimits {
    fn default() -> Self {
        Self {
            max_global_bytes: DEFAULT_MAX_GLOBAL_SPOOL_BYTES,
            max_tenant_bytes: DEFAULT_MAX_TENANT_SPOOL_BYTES,
            max_tenant_concurrent: DEFAULT_MAX_TENANT_CONCURRENT_PUTS,
        }
    }
}

#[derive(Default)]
struct TenantSpool {
    bytes: u64,
    in_flight: usize,
}

#[derive(Default)]
struct SpoolState {
    global_bytes: u64,
    tenants: HashMap<TenantId, TenantSpool>,
}

/// Tracks active spooled WebDAV writes and their bytes per tenant and globally.
pub(crate) struct SpoolBudget {
    limits: SpoolLimits,
    state: Mutex<SpoolState>,
}

impl SpoolBudget {
    pub fn new(limits: SpoolLimits) -> Self {
        Self {
            limits,
            state: Mutex::new(SpoolState::default()),
        }
    }

    /// Reserves a concurrent write slot for `tenant` and rejects a known length that exceeds the
    /// spool caps. The slot and any reserved bytes are released when the guard drops.
    pub fn acquire(
        self: &Arc<Self>,
        tenant: TenantId,
        expected: Option<u64>,
    ) -> FsResult<SpoolGuard> {
        if expected
            .is_some_and(|n| n > self.limits.max_tenant_bytes || n > self.limits.max_global_bytes)
        {
            return Err(FsError::InsufficientStorage);
        }
        if self.limits.max_tenant_concurrent == 0 {
            return Err(FsError::InsufficientStorage);
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st
            .tenants
            .get(&tenant)
            .is_some_and(|t| t.in_flight >= self.limits.max_tenant_concurrent)
        {
            return Err(FsError::InsufficientStorage);
        }
        st.tenants.entry(tenant).or_default().in_flight += 1;
        Ok(SpoolGuard {
            budget: Arc::clone(self),
            tenant,
            reserved: 0,
        })
    }
}

/// RAII reservation for one spooled WebDAV write.
pub(crate) struct SpoolGuard {
    budget: Arc<SpoolBudget>,
    tenant: TenantId,
    reserved: u64,
}

impl std::fmt::Debug for SpoolGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpoolGuard")
            .field("tenant", &self.tenant)
            .field("reserved", &self.reserved)
            .finish()
    }
}

impl SpoolGuard {
    /// Reserves `bytes` from both the tenant and global spool caps.
    pub fn reserve(&mut self, bytes: u64) -> FsResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        let mut st = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
        let next_global = st.global_bytes.checked_add(bytes);
        let cur_tenant = st.tenants.get(&self.tenant).map_or(0, |t| t.bytes);
        let next_tenant = cur_tenant.checked_add(bytes);
        if next_global.is_none_or(|g| g > self.budget.limits.max_global_bytes)
            || next_tenant.is_none_or(|t| t > self.budget.limits.max_tenant_bytes)
        {
            return Err(FsError::InsufficientStorage);
        }
        st.global_bytes = next_global.expect("checked");
        st.tenants.entry(self.tenant).or_default().bytes = next_tenant.expect("checked");
        self.reserved = self.reserved.saturating_add(bytes);
        Ok(())
    }

    /// Releases the byte reservation while keeping the concurrency slot until drop.
    pub fn release_bytes(&mut self) {
        if self.reserved == 0 {
            return;
        }
        let mut st = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
        st.global_bytes = st.global_bytes.saturating_sub(self.reserved);
        if let Some(t) = st.tenants.get_mut(&self.tenant) {
            t.bytes = t.bytes.saturating_sub(self.reserved);
        }
        self.reserved = 0;
    }
}

impl Drop for SpoolGuard {
    fn drop(&mut self) {
        let mut st = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
        st.global_bytes = st.global_bytes.saturating_sub(self.reserved);
        if let Some(t) = st.tenants.get_mut(&self.tenant) {
            t.bytes = t.bytes.saturating_sub(self.reserved);
            t.in_flight = t.in_flight.saturating_sub(1);
            if t.in_flight == 0 && t.bytes == 0 {
                st.tenants.remove(&self.tenant);
            }
        }
        self.reserved = 0;
    }
}

/// The plan limits that apply to one upload, read before the body is spooled.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UploadLimits {
    /// The largest file of the plan (`max_file_bytes`).
    pub max_file: u64,
    /// The remaining storage quota of the tenant, when usage is available.
    pub free: Option<u64>,
}

impl UploadLimits {
    /// The maximum bytes this upload may take under the tenant's remaining storage quota
    /// (`old` is the size of the file being replaced).
    pub fn quota_cap(&self, old: u64) -> Option<u64> {
        self.free.map(|free| free.saturating_add(old))
    }

    /// Refuses a body of `size` bytes that replaces `old` bytes: `413` over the largest file,
    /// `507` over the free storage.
    pub fn check(&self, size: u64, old: u64) -> FsResult<()> {
        if size > self.max_file {
            return Err(FsError::TooLarge);
        }
        if self.quota_cap(old).is_some_and(|cap| size > cap) {
            return Err(FsError::InsufficientStorage);
        }
        Ok(())
    }
}

/// The upload limits of the tenant of `ctx`. Reads the tenant usage internally so members and
/// guests get the same quota enforcement; falls back to the plan's `max_file_bytes` when usage
/// is unavailable.
pub(crate) async fn upload_limits(s: &Services, ctx: &Context) -> UploadLimits {
    let Ok(tenant) = s.tenants.get(ctx).await else {
        let max = [Plan::Free, Plan::Personal, Plan::Team]
            .into_iter()
            .map(|p| plan_limits(p).max_file_bytes)
            .max()
            .unwrap_or(0);
        return UploadLimits {
            max_file: max.max(0) as u64,
            free: None,
        };
    };
    let usage = match s.tenants.usage_of(ctx.tenant).await {
        Ok(u) => Ok(u),
        Err(_) => s.tenants.usage(ctx).await,
    };
    match usage {
        Ok(usage) => {
            let l = tenant_limits(tenant.plan, usage.members);
            UploadLimits {
                max_file: l.max_file_bytes.max(0) as u64,
                free: Some(l.storage_bytes.saturating_sub(usage.storage_bytes).max(0) as u64),
            }
        }
        Err(_) => UploadLimits {
            max_file: plan_limits(tenant.plan).max_file_bytes.max(0) as u64,
            free: None,
        },
    }
}

// ------------------------------------------------------------------------------------- reader

type ByteStream = BoxStream<'static, ruum_core::Result<Bytes>>;

/// A file opened for reading. It opens the content stream at the current position on the first
/// read after a seek, so a ranged GET reads only the bytes of the range.
pub(crate) struct Reader {
    s: Services,
    ctx: Context,
    node: Node,
    pos: u64,
    // In a mutex only to make the reader `Sync`; it is always used through `&mut self`.
    stream: Mutex<Option<ByteStream>>,
    pending: Bytes,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader")
            .field("node", &self.node.id)
            .field("pos", &self.pos)
            .finish()
    }
}

impl Reader {
    pub fn new(s: Services, ctx: Context, node: Node) -> Self {
        Reader {
            s,
            ctx,
            node,
            pos: 0,
            stream: Mutex::new(None),
            pending: Bytes::new(),
        }
    }

    fn len(&self) -> u64 {
        Meta::of(&self.node).len
    }

    async fn read(&mut self, count: usize) -> FsResult<Bytes> {
        let len = self.len();
        if self.pos >= len || count == 0 || self.node.head_version.is_none() {
            return Ok(Bytes::new());
        }
        if self.pending.is_empty() {
            let stream = self.stream.get_mut().map_err(|_| FsError::GeneralFailure)?;
            if stream.is_none() {
                let content = self
                    .s
                    .transfers
                    .open_content(
                        &self.ctx,
                        self.node.id,
                        self.node.head_version,
                        Some(ByteRange {
                            start: self.pos,
                            end: len - 1,
                        }),
                    )
                    .await
                    .map_err(|e| fs_error(&e))?;
                // A save can join the head version after the file was opened: then the same ID has
                // other bytes than the size and the entity tag of the answer say. Every save grows
                // the revision, so an equal one, read after the content was opened, says that they
                // belong together. Otherwise the answer breaks off, and the client asks again.
                let now = self.s.nodes.get(&self.ctx, self.node.id).await;
                if now.map_err(|e| fs_error(&e))?.revision != self.node.revision
                    || content.total_size != len
                {
                    tracing::info!(node = %self.node.id, "webdav: the file changed while it was read");
                    return Err(FsError::GeneralFailure);
                }
                *stream = Some(content.body);
            }
            let Some(s) = stream.as_mut() else {
                return Err(FsError::GeneralFailure);
            };
            match s.next().await {
                Some(Ok(b)) => self.pending = b,
                Some(Err(e)) => return Err(fs_error(&e)),
                None => return Ok(Bytes::new()),
            }
        }
        let n = count.min(self.pending.len());
        let out = self.pending.split_to(n);
        self.pos += n as u64;
        Ok(out)
    }
}

impl DavFile for Reader {
    fn metadata(&'_ mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let m: Box<dyn DavMetaData> = Box::new(Meta::of(&self.node));
        async move { Ok(m) }.boxed()
    }

    fn write_buf(&'_ mut self, _buf: Box<dyn Buf + Send>) -> FsFuture<'_, ()> {
        async { Err(FsError::Forbidden) }.boxed()
    }

    fn write_bytes(&'_ mut self, _buf: Bytes) -> FsFuture<'_, ()> {
        async { Err(FsError::Forbidden) }.boxed()
    }

    fn read_bytes(&'_ mut self, count: usize) -> FsFuture<'_, Bytes> {
        self.read(count).boxed()
    }

    fn seek(&'_ mut self, pos: SeekFrom) -> FsFuture<'_, u64> {
        async move {
            let len = self.len() as i128;
            let new = match pos {
                SeekFrom::Start(n) => n as i128,
                SeekFrom::End(d) => len + d as i128,
                SeekFrom::Current(d) => self.pos as i128 + d as i128,
            };
            if new < 0 {
                return Err(FsError::GeneralFailure);
            }
            let new = new as u64;
            if new != self.pos {
                self.pos = new;
                self.pending = Bytes::new();
                *self.stream.get_mut().map_err(|_| FsError::GeneralFailure)? = None;
            }
            Ok(new)
        }
        .boxed()
    }

    fn flush(&'_ mut self) -> FsFuture<'_, ()> {
        async { Ok(()) }.boxed()
    }
}

// ------------------------------------------------------------------------------------- writer

enum Target {
    Existing(Node),
    New { parent: Node, name: String },
}

/// A file opened for a PUT. The body goes to an anonymous temporary file; `flush` (called once,
/// after the whole body) stores it as one new version: a new file in the parent, or a new head
/// version of the existing file.
pub(crate) struct Writer {
    s: Services,
    ctx: Context,
    target: Target,
    /// The `Content-Length` of the request, if known. A shorter body stores nothing.
    expected: Option<u64>,
    /// The largest file to accept; a longer one fails with `413` while it is written.
    max_file: u64,
    /// The tenant's remaining quota cap for this write; a longer body fails with `507`.
    max_quota: Option<u64>,
    /// Whether the save may join the head version of an existing file (coalescing). Not for MOVE
    /// and COPY over a file: the content that they replace stays in the history.
    may_join: bool,
    /// Where the body is spooled (`None`: the system temporary folder).
    spool_dir: Option<PathBuf>,
    /// Reservation against the shared WebDAV spool budget.
    spool_guard: Option<SpoolGuard>,
    /// Atomic node revision precondition enforced at commit time.
    if_revision: Option<i64>,
    /// True when conditional headers required the target to exist (`If-Match`).
    require_exists: bool,
    /// True when conditional headers required the target not to exist (`If-None-Match`).
    require_absent: bool,
    /// Shared status override for reporting `412 Precondition Failed` out of `dav-server`.
    override_status: Option<Arc<AtomicU16>>,
    spool: Option<tokio::fs::File>,
    written: u64,
    done: Option<Node>,
    started: SystemTime,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer")
            .field("written", &self.written)
            .field("done", &self.done.as_ref().map(|n| n.id))
            .finish()
    }
}

/// The options of one writer.
#[derive(Debug)]
pub(crate) struct WriteOpts {
    pub expected: Option<u64>,
    pub max_file: u64,
    pub max_quota: Option<u64>,
    pub spool_dir: Option<PathBuf>,
    pub spool_guard: Option<SpoolGuard>,
    pub if_revision: Option<i64>,
    pub require_exists: bool,
    pub require_absent: bool,
    pub override_status: Option<Arc<AtomicU16>>,
}

impl Writer {
    pub fn existing(s: Services, ctx: Context, node: Node, opts: WriteOpts) -> Self {
        Self::with(s, ctx, Target::Existing(node), opts)
    }

    pub fn new_file(
        s: Services,
        ctx: Context,
        parent: Node,
        name: String,
        opts: WriteOpts,
    ) -> Self {
        Self::with(s, ctx, Target::New { parent, name }, opts)
    }

    /// A writer for a file that is already stored (an empty file made by LOCK): it takes no
    /// bytes, and `flush` stores nothing.
    pub fn stored(s: Services, ctx: Context, node: Node) -> Self {
        let mut w = Self::with(
            s,
            ctx,
            Target::Existing(node.clone()),
            WriteOpts {
                expected: Some(0),
                max_file: 0,
                max_quota: Some(0),
                spool_dir: None,
                spool_guard: None,
                if_revision: None,
                require_exists: false,
                require_absent: false,
                override_status: None,
            },
        );
        w.done = Some(node);
        w
    }

    fn with(s: Services, ctx: Context, target: Target, opts: WriteOpts) -> Self {
        Writer {
            s,
            ctx,
            target,
            expected: opts.expected,
            max_file: opts.max_file,
            max_quota: opts.max_quota,
            may_join: true,
            spool_dir: opts.spool_dir,
            spool_guard: opts.spool_guard,
            if_revision: opts.if_revision,
            require_exists: opts.require_exists,
            require_absent: opts.require_absent,
            override_status: opts.override_status,
            spool: None,
            written: 0,
            done: None,
            started: SystemTime::now(),
        }
    }

    fn record_precondition_failed(&self) {
        if let Some(slot) = &self.override_status {
            slot.store(StatusCode::PRECONDITION_FAILED.as_u16(), Ordering::Release);
        }
    }

    fn drop_spool(&mut self) {
        self.spool = None;
        if let Some(guard) = self.spool_guard.as_mut() {
            guard.release_bytes();
        }
    }

    /// The stored node, after `flush`.
    pub fn into_node(self) -> Option<Node> {
        self.done
    }

    fn name(&self) -> &str {
        match &self.target {
            Target::Existing(n) => &n.name,
            Target::New { name, .. } => name,
        }
    }

    async fn write(&mut self, data: &[u8]) -> FsResult<()> {
        if self.done.is_some() {
            return Err(FsError::GeneralFailure);
        }
        if data.is_empty() {
            return Ok(());
        }
        let next = self.written.saturating_add(data.len() as u64);
        if next > self.max_file {
            // Stop before the disk fills: the body is over the largest file of the plan.
            self.drop_spool();
            return Err(FsError::TooLarge);
        }
        if self.max_quota.is_some_and(|cap| next > cap) {
            // Stop before the disk fills: the body is over the tenant's remaining quota.
            self.drop_spool();
            return Err(FsError::InsufficientStorage);
        }
        if let Some(guard) = self.spool_guard.as_mut()
            && let Err(e) = guard.reserve(data.len() as u64)
        {
            self.drop_spool();
            return Err(e);
        }
        if self.spool.is_none() {
            let dir = self.spool_dir.clone();
            let f = tokio::task::spawn_blocking(move || match dir {
                Some(d) => tempfile::tempfile_in(d),
                None => tempfile::tempfile(),
            })
            .await
            .map_err(|_| {
                self.drop_spool();
                FsError::GeneralFailure
            })?
            .map_err(|e| {
                self.drop_spool();
                tracing::error!(error = %e, "webdav: cannot make a spool file");
                FsError::InsufficientStorage
            })?;
            self.spool = Some(tokio::fs::File::from_std(f));
        }
        let Some(spool) = self.spool.as_mut() else {
            self.drop_spool();
            return Err(FsError::GeneralFailure);
        };
        if let Err(e) = spool.write_all(data).await {
            self.drop_spool();
            tracing::error!(error = %e, "webdav: cannot write the spool file");
            return Err(FsError::InsufficientStorage);
        }
        self.written = next;
        Ok(())
    }

    async fn commit(&mut self) -> FsResult<()> {
        if self.done.is_some() {
            return Ok(());
        }
        if self.expected.is_some_and(|n| n != self.written) {
            // The body ended early: store nothing (dav-server then answers 400).
            return Err(FsError::GeneralFailure);
        }
        let content_type = content_type(self.name());
        let params = ruum_core::blobs::chunking_for(self.written, Some(&content_type));
        let (chunks, file) = match self.spool.take() {
            None => (Vec::new(), None),
            Some(mut f) => {
                f.flush().await.map_err(|_| FsError::GeneralFailure)?;
                let std = f.into_std().await;
                let p = params.clone();
                tokio::task::spawn_blocking(move || cut(std, &p))
                    .await
                    .map_err(|_| FsError::GeneralFailure)??
            }
        };
        let content_hash = match &file {
            None => Hash(*blake3::hash(&[]).as_bytes()),
            Some(f) => f.hash,
        };
        let target = match &self.target {
            Target::Existing(n) => UploadTarget::NewVersion {
                node_id: n.id,
                base_version: None,
                coalesce: self.may_join,
            },
            Target::New { parent, name } => UploadTarget::NewFile {
                parent_id: parent.id,
                name: name.clone(),
                on_conflict: OnConflict::Fail,
            },
        };
        let t = &self.s.transfers;
        let upload = t
            .create_upload(
                &self.ctx,
                NewUpload {
                    target,
                    content_type: Some(content_type),
                    chunking: params.id.to_string(),
                    size: self.written,
                    content_hash,
                    chunks: chunks.iter().map(|c| c.chunk).collect(),
                },
            )
            .await
            .map_err(|e| fs_error(&e))?;
        let result = async {
            if let Some(f) = file {
                let at: HashMap<Hash, &Cut> = chunks.iter().map(|c| (c.chunk.hash, c)).collect();
                for hash in &upload.missing {
                    let Some(c) = at.get(hash) else {
                        return Err(FsError::GeneralFailure);
                    };
                    let data = f.read(c.offset, c.chunk.size as usize).await?;
                    t.put_chunk(&self.ctx, upload.id, *hash, data)
                        .await
                        .map_err(|e| fs_error(&e))?;
                }
            }
            // Check `if_revision` atomically in the commit step when conditional headers constrain
            // the target, and pass `seen` so an unconditional concurrent save stays in the history
            // (card FILES-SAFE, FILES-5).
            let seen = match &self.target {
                Target::Existing(n) => Some(n.revision),
                Target::New { .. } => None,
            };
            t.complete_upload_checked(&self.ctx, upload.id, seen, self.if_revision)
                .await
                .map_err(|e| {
                    let is_precondition = matches!(
                        &e,
                        ruum_core::Error::Api(api)
                            if matches!(
                                api.code,
                                ErrorCode::PreconditionFailed | ErrorCode::VersionMismatch
                            ) || (api.code == ErrorCode::NameTaken && self.require_absent)
                                || (api.code == ErrorCode::NotFound
                                    && (self.require_exists || self.if_revision.is_some()))
                    );
                    if is_precondition {
                        self.record_precondition_failed();
                    }
                    fs_error(&e)
                })
        }
        .await;
        // The temporary spool file has been closed; release the spool budget now.
        self.spool_guard = None;
        match result {
            Ok(w) => {
                self.done = Some(w.value.0);
                Ok(())
            }
            Err(e) => {
                if let Err(abort) = t.abort_upload(&self.ctx, upload.id).await {
                    tracing::warn!(error = %abort, "webdav: cannot abort an upload");
                }
                Err(e)
            }
        }
    }
}

impl DavFile for Writer {
    fn metadata(&'_ mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let m: Box<dyn DavMetaData> = match &self.done {
            Some(n) => Box::new(Meta::of(n)),
            None => Box::new(Meta {
                dir: false,
                len: self.written,
                modified: self.started,
                created: self.started,
                etag: String::new(),
            }),
        };
        async move { Ok(m) }.boxed()
    }

    fn write_buf(&'_ mut self, mut buf: Box<dyn Buf + Send>) -> FsFuture<'_, ()> {
        async move {
            while buf.has_remaining() {
                let n = {
                    let chunk = buf.chunk();
                    let n = chunk.len();
                    let data = chunk.to_vec();
                    self.write(&data).await?;
                    n
                };
                buf.advance(n);
            }
            Ok(())
        }
        .boxed()
    }

    fn write_bytes(&'_ mut self, buf: Bytes) -> FsFuture<'_, ()> {
        async move { self.write(&buf).await }.boxed()
    }

    fn read_bytes(&'_ mut self, _count: usize) -> FsFuture<'_, Bytes> {
        async { Err(FsError::Forbidden) }.boxed()
    }

    fn seek(&'_ mut self, pos: SeekFrom) -> FsFuture<'_, u64> {
        // Only "where am I" seeks; partial writes are refused when the file is opened.
        let here = self.written;
        async move {
            match pos {
                SeekFrom::Start(n) if n == here => Ok(here),
                SeekFrom::Current(0) => Ok(here),
                _ => Err(FsError::NotImplemented),
            }
        }
        .boxed()
    }

    fn flush(&'_ mut self) -> FsFuture<'_, ()> {
        self.commit().boxed()
    }
}

/// One chunk of the spooled body and where it starts.
struct Cut {
    chunk: ChunkRef,
    offset: u64,
}

/// The spooled body after chunking.
struct Spooled {
    file: Mutex<std::fs::File>,
    hash: Hash,
}

impl Spooled {
    async fn read(&self, offset: u64, len: usize) -> FsResult<Bytes> {
        let f = {
            let f = self.file.lock().map_err(|_| FsError::GeneralFailure)?;
            f.try_clone().map_err(|_| FsError::GeneralFailure)?
        };
        tokio::task::spawn_blocking(move || {
            let mut f = f;
            f.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; len];
            f.read_exact(&mut buf)?;
            Ok::<_, std::io::Error>(Bytes::from(buf))
        })
        .await
        .map_err(|_| FsError::GeneralFailure)?
        .map_err(|_| FsError::GeneralFailure)
    }
}

/// Cuts the spooled body into chunks with FastCDC 2020 and the given parameters, and hashes the
/// chunks and the whole content with BLAKE3.
fn cut(mut file: std::fs::File, p: &ChunkingParams) -> FsResult<(Vec<Cut>, Option<Spooled>)> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| FsError::GeneralFailure)?;
    let reader = file.try_clone().map_err(|_| FsError::GeneralFailure)?;
    let mut whole = blake3::Hasher::new();
    let mut out = Vec::new();
    let cdc = fastcdc::v2020::StreamCDC::new(
        reader,
        p.min_size as usize,
        p.avg_size as usize,
        p.max_size as usize,
    );
    for c in cdc {
        let c = c.map_err(|_| FsError::GeneralFailure)?;
        whole.update(&c.data);
        out.push(Cut {
            chunk: ChunkRef {
                hash: Hash(*blake3::hash(&c.data).as_bytes()),
                size: c.length as u32,
            },
            offset: c.offset,
        });
    }
    Ok((
        out,
        Some(Spooled {
            file: Mutex::new(file),
            hash: Hash(*whole.finalize().as_bytes()),
        }),
    ))
}

/// Writes the head content of the file `from` as a new head version of the file `to`, through
/// the upload flow. Always a version of its own, so the old content of `to` stays in its history.
/// Chunks the tenant already has are not stored again, so for the usual case (the same chunking) no
/// chunk is written. Returns `to` after the write.
///
/// The core traits have no call that reads the chunk list of a version, so the content is read
/// and cut again here; with one, this could send the chunk list without reading the bytes.
pub(crate) async fn copy_content(
    s: &Services,
    ctx: &Context,
    from: &Node,
    to: Node,
    opts: WriteOpts,
    if_src_revision: Option<i64>,
) -> FsResult<Node> {
    let mut w = Writer::existing(s.clone(), ctx.clone(), to, opts);
    w.may_join = false;
    if from.head_version.is_some() {
        let mut content = s
            .transfers
            .open_content(ctx, from.id, from.head_version, None)
            .await
            .map_err(|e| fs_error(&e))?;
        w.expected = Some(content.total_size);
        while let Some(b) = content.body.next().await {
            w.write(&b.map_err(|e| fs_error(&e))?).await?;
        }
    } else {
        w.expected = Some(0);
    }
    if let Some(expected_rev) = if_src_revision {
        let current = s.nodes.get(ctx, from.id).await.map_err(|e| {
            if matches!(&e, ruum_core::Error::Api(api) if api.code == ErrorCode::NotFound) {
                w.record_precondition_failed();
            }
            fs_error(&e)
        })?;
        if current.revision != expected_rev {
            w.record_precondition_failed();
            return Err(FsError::GeneralFailure);
        }
    }
    w.commit().await?;
    w.into_node().ok_or(FsError::GeneralFailure)
}

/// The MIME type of a file, from the extension of its name.
pub(crate) fn content_type(name: &str) -> String {
    mime_guess::from_path(name)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_core::blobs::{DEFAULT_CHUNKING, SMALL_CHUNKING};
    use std::io::Write;

    #[test]
    fn cuts_and_hashes_like_one_pass() {
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(&data).unwrap();
        let (cuts, spooled) = cut(f, &SMALL_CHUNKING).unwrap();
        let spooled = spooled.unwrap();
        assert_eq!(spooled.hash.0, *blake3::hash(&data).as_bytes());
        assert!(cuts.len() > 1);
        let mut at = 0u64;
        for c in &cuts {
            assert_eq!(c.offset, at);
            let part = &data[at as usize..at as usize + c.chunk.size as usize];
            assert_eq!(c.chunk.hash.0, *blake3::hash(part).as_bytes());
            assert!(c.chunk.size <= SMALL_CHUNKING.max_size);
            at += c.chunk.size as u64;
        }
        assert_eq!(at, data.len() as u64);
    }

    #[test]
    fn picks_chunks_like_the_blobs_area() {
        assert_eq!(
            ruum_core::blobs::chunking_for(10, Some("image/png")).id,
            SMALL_CHUNKING.id
        );
        assert_eq!(
            ruum_core::blobs::chunking_for(4 << 20, None).id,
            SMALL_CHUNKING.id
        );
        assert_eq!(
            ruum_core::blobs::chunking_for(10 << 20, Some("text/plain")).id,
            SMALL_CHUNKING.id
        );
        assert_eq!(
            ruum_core::blobs::chunking_for(10 << 20, Some("application/json; charset=utf-8")).id,
            SMALL_CHUNKING.id
        );
        assert_eq!(
            ruum_core::blobs::chunking_for(100 << 20, Some("text/plain")).id,
            DEFAULT_CHUNKING.id
        );
        assert_eq!(
            ruum_core::blobs::chunking_for(100 << 20, Some("video/mp4")).id,
            DEFAULT_CHUNKING.id
        );
        assert_eq!(
            ruum_core::blobs::chunking_for(10 << 20, Some("application/zip")).id,
            DEFAULT_CHUNKING.id
        );
        assert_eq!(content_type("a.txt"), "text/plain");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }

    #[test]
    fn limits_refuse_large_bodies_and_full_quotas() {
        let l = UploadLimits {
            max_file: 100,
            free: Some(50),
        };
        assert!(l.check(50, 0).is_ok());
        assert!(matches!(l.check(101, 0), Err(FsError::TooLarge)));
        assert!(matches!(l.check(60, 0), Err(FsError::InsufficientStorage)));
        // A new version replaces the old content.
        assert!(l.check(60, 20).is_ok());
        let guest = UploadLimits {
            max_file: 100,
            free: None,
        };
        assert!(guest.check(100, 0).is_ok());
    }

    #[test]
    fn spool_budget_enforces_tenant_and_global_caps() {
        let budget = Arc::new(SpoolBudget::new(SpoolLimits {
            max_global_bytes: 150,
            max_tenant_bytes: 100,
            max_tenant_concurrent: 2,
        }));
        let t1 = TenantId::new();
        let t2 = TenantId::new();

        // A known length over the per-tenant or global cap is refused up front.
        assert!(matches!(
            budget.acquire(t1, Some(101)),
            Err(FsError::InsufficientStorage)
        ));

        let mut g1 = budget.acquire(t1, None).unwrap();
        let mut g2 = budget.acquire(t1, None).unwrap();
        // Third concurrent write for the same tenant is refused, while another tenant succeeds.
        assert!(matches!(
            budget.acquire(t1, None),
            Err(FsError::InsufficientStorage)
        ));
        let mut g3 = budget.acquire(t2, None).unwrap();

        // Per-tenant byte cap applies across concurrent writes of the same tenant.
        assert!(g1.reserve(60).is_ok());
        assert!(g2.reserve(40).is_ok());
        assert!(matches!(g2.reserve(1), Err(FsError::InsufficientStorage)));

        // Global byte cap applies across tenants (t1 holds 100; global max is 150).
        assert!(g3.reserve(50).is_ok());
        assert!(matches!(g3.reserve(1), Err(FsError::InsufficientStorage)));

        // Dropping guards frees both concurrency slots and byte reservations.
        drop(g1);
        assert!(g3.reserve(10).is_ok());
        let _g4 = budget.acquire(t1, None).unwrap();
    }

    #[tokio::test]
    async fn writer_enforces_quota_cap_on_unsized_put() {
        let s = Services::in_memory();
        let owner = s
            .identity
            .upsert_from_login(&ruum_core::identity::VerifiedLogin {
                issuer: "https://id.test".into(),
                subject: "owner".into(),
                email: Some("owner@test.example".into()),
                email_verified: true,
                name: Some("Owner".into()),
                id_token: None,
            })
            .await
            .unwrap();
        let tenant = s
            .tenants
            .create_team(&ruum_core::actor::Actor::user(owner.id), "Quota".into())
            .await
            .unwrap();
        let ctx = Context {
            tenant: tenant.id,
            actor: ruum_core::actor::Actor::user(owner.id),
            scope: None,
            idempotency_key: None,
        };
        let root = s.nodes.root(&ctx).await.unwrap();
        let budget = Arc::new(SpoolBudget::new(SpoolLimits {
            max_global_bytes: 1024,
            max_tenant_bytes: 1024,
            max_tenant_concurrent: 2,
        }));
        let guard = budget.acquire(tenant.id, None).unwrap();
        let mut writer = Writer::new_file(
            s,
            ctx,
            root,
            "stream.bin".into(),
            WriteOpts {
                expected: None,
                max_file: 1024,
                max_quota: Some(16),
                spool_dir: None,
                spool_guard: Some(guard),
                if_revision: None,
                require_exists: false,
                require_absent: false,
                override_status: None,
            },
        );
        assert!(writer.write(&[b'a'; 10]).await.is_ok());
        assert!(matches!(
            writer.write(&[b'b'; 10]).await,
            Err(FsError::InsufficientStorage)
        ));
        assert!(writer.spool.is_none());
        let st = budget.state.lock().unwrap();
        assert_eq!(st.global_bytes, 0);
    }

    #[tokio::test]
    async fn upload_limits_resolves_quota_for_guests() {
        let s = Services::in_memory();
        let owner = s
            .identity
            .upsert_from_login(&ruum_core::identity::VerifiedLogin {
                issuer: "https://id.test".into(),
                subject: "owner".into(),
                email: Some("owner@test.example".into()),
                email_verified: true,
                name: Some("Owner".into()),
                id_token: None,
            })
            .await
            .unwrap();
        let guest = s
            .identity
            .upsert_from_login(&ruum_core::identity::VerifiedLogin {
                issuer: "https://id.test".into(),
                subject: "guest".into(),
                email: Some("guest@test.example".into()),
                email_verified: true,
                name: Some("Guest".into()),
                id_token: None,
            })
            .await
            .unwrap();
        let tenant = s
            .tenants
            .create_team(&ruum_core::actor::Actor::user(owner.id), "Guests".into())
            .await
            .unwrap();
        let owner_ctx = Context {
            tenant: tenant.id,
            actor: ruum_core::actor::Actor::user(owner.id),
            scope: None,
            idempotency_key: None,
        };
        let (_inv, token) = s
            .tenants
            .invite(
                &owner_ctx,
                guest.email.clone(),
                ruum_core::tenants::MemberRole::Guest,
                None,
            )
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&ruum_core::actor::Actor::user(guest.id), &token)
            .await
            .unwrap();
        let guest_ctx = Context {
            tenant: tenant.id,
            actor: ruum_core::actor::Actor::user(guest.id),
            scope: None,
            idempotency_key: None,
        };
        let limits = upload_limits(&s, &guest_ctx).await;
        assert!(limits.free.is_some());
    }
}
