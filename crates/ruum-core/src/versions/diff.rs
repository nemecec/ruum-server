//! Diff plugins and the one result model (`docs/DESIGN.md`, section 5.4).
//!
//! A plugin is a pipeline of unpack, normalise and compare steps. In step 1 the built-in plugins
//! are text, JSON, XML and image, plus the binary fallback ([`super::plugins`]). Third-party
//! plugins run later as WebAssembly components (wasmtime); the [`DiffPlugin`] trait is the border
//! they will implement. All plugins return [`DiffResult`].
//!
//! [`PluginDiffService`] is the one [`DiffService`] for the in-memory and the Postgres stores: it
//! reads versions through [`VersionStore`] and [`Transfers`], so the permission checks are theirs.
//!
//! A diff is work that any reader can ask for, on content that any writer made, so it is bounded
//! (card FILES-SAFE, FILES-1 and FILES-2): each plugin has a largest input
//! ([`DiffPlugin::max_bytes`]) and stops by itself after a time; it runs on the blocking pool,
//! never on a worker thread; and at most [`MAX_DIFFS`] run at once in the process, at most
//! [`MAX_TENANT_DIFFS`] of one tenant ([`DiffSlots`]). A slot is taken before the contents are
//! read into memory.
//!
//! A comparison reads the content that it selected, and keeps its results per workspace. When a
//! selected version is saved meanwhile, it selects again, at most [`MAX_ATTEMPTS`] times in all.

use crate::actor::Context;
use crate::blobs::{Hash, Transfers};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, VersionId};
use crate::nodes::NodeStore;
use crate::paging::PageRequest;
use crate::versions::{Version, VersionStore};
use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The kind of one change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffChangeKind {
    Insert,
    Delete,
    Modify,
    Move,
    Format,
    Replace,
}

/// The counts of changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSummary {
    pub inserted: u32,
    pub deleted: u32,
    pub modified: u32,
    pub moved: u32,
}

/// One change. `path` is stable inside a format, so comments can point at a change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffChange {
    pub kind: DiffChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// A description of a format change, for example `bold on`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detail: Vec<DiffChange>,
}

/// Links to rendered forms of the diff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRender {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

/// The result of every diff plugin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffResult {
    /// `name@version` of the plugin, for example `text@1.0.0`.
    pub plugin: String,
    /// The old version (set by the service, not by plugins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<VersionId>,
    /// The new version (set by the service, not by plugins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<VersionId>,
    pub summary: DiffSummary,
    pub changes: Vec<DiffChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render: Option<DiffRender>,
    /// True when the plugin stopped early because of size or time limits.
    #[serde(default)]
    pub truncated: bool,
}

/// What a plugin knows about the content when it decides if it matches.
#[derive(Clone, Debug)]
pub struct ContentInfo<'a> {
    pub name: &'a str,
    pub content_type: Option<&'a str>,
    /// The first bytes of the content, for a content check.
    pub head: &'a [u8],
}

/// A diff plugin. The most specific plugin that matches wins; the fallback chain ends in the
/// binary plugin.
pub trait DiffPlugin: Send + Sync {
    /// `name@version`.
    fn id(&self) -> &str;
    /// The priority when the plugin matches the content, or `None`. Higher wins.
    fn matches(&self, info: &ContentInfo<'_>) -> Option<u32>;
    /// The most bytes of one version that the plugin compares. For larger content the next
    /// plugin of the chain runs.
    fn max_bytes(&self) -> u64 {
        MAX_DIFF_BYTES
    }
    /// Compares two contents. It runs on the blocking pool, and nothing can stop it from outside:
    /// it must end by itself, with a bounded depth of recursion and bounded memory.
    fn diff(&self, old: &[u8], new: &[u8]) -> Result<DiffResult>;
}

/// A plugin that matches a node (`DiffPluginInfo` in `openapi.yaml`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPluginInfo {
    /// The name, for example `text`.
    pub name: String,
    pub version: String,
    pub priority: u32,
}

/// Computes diffs between versions. Results are cached by `(plugins, hash a, hash b)`
/// per tenant.
#[async_trait]
pub trait DiffService: Send + Sync {
    /// The names of the plugins that match the node, best first.
    async fn plugins_for(&self, ctx: &Context, node: NodeId) -> Result<Vec<String>> {
        Ok(self
            .plugins(ctx, node)
            .await?
            .into_iter()
            .map(|p| p.name)
            .collect())
    }
    /// The plugins that match the node, best first (`listDiffPlugins`). Needs `view`.
    async fn plugins(&self, ctx: &Context, node: NodeId) -> Result<Vec<DiffPluginInfo>>;
    /// Diffs two versions. `plugin` picks a plugin by name; the default is the best match.
    async fn diff(
        &self,
        ctx: &Context,
        node: NodeId,
        from: VersionId,
        to: VersionId,
        plugin: Option<String>,
    ) -> Result<DiffResult>;
}

/// The name of a plugin id (`text@1.0.0` → `text`).
pub fn plugin_name(id: &str) -> &str {
    id.split_once('@').map_or(id, |(n, _)| n)
}

/// The plugins, in the order of the fallback chain.
pub struct DiffRegistry {
    plugins: Vec<Box<dyn DiffPlugin>>,
}

impl Default for DiffRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl DiffRegistry {
    /// The built-in plugins of step 1.
    pub fn builtin() -> Self {
        Self::new(super::plugins::builtin())
    }

    /// A registry of these plugins.
    pub fn new(plugins: Vec<Box<dyn DiffPlugin>>) -> Self {
        Self { plugins }
    }

    /// The plugins that match, best first. The binary plugin always matches, so the list is
    /// never empty.
    pub fn candidates(&self, info: &ContentInfo<'_>) -> Vec<(&dyn DiffPlugin, u32)> {
        let mut out: Vec<(&dyn DiffPlugin, u32)> = self
            .plugins
            .iter()
            .filter_map(|p| p.matches(info).map(|prio| (p.as_ref(), prio)))
            .collect();
        out.sort_by_key(|p| std::cmp::Reverse(p.1));
        out
    }

    /// The plugin with this name (`text`) or id (`text@1.0.0`).
    pub fn by_name(&self, name: &str) -> Option<&dyn DiffPlugin> {
        self.plugins
            .iter()
            .find(|p| p.id() == name || plugin_name(p.id()) == name)
            .map(|p| p.as_ref())
    }

    /// Diffs with the best plugin that succeeds: when a plugin fails on the content (for example
    /// JSON that does not parse), or the content is over its [`DiffPlugin::max_bytes`], the next
    /// one in the chain runs. `forced` runs only that plugin.
    pub fn diff(
        &self,
        info: &ContentInfo<'_>,
        old: &[u8],
        new: &[u8],
        forced: Option<&dyn DiffPlugin>,
    ) -> Result<DiffResult> {
        let size = old.len().max(new.len()) as u64;
        if let Some(p) = forced {
            if size > p.max_bytes() {
                return Err(too_large_for(p));
            }
            return p.diff(old, new).map_err(|e| {
                Error::Api(
                    ApiError::new(
                        ErrorCode::ValidationFailed,
                        format!("the plugin {} cannot compare these versions", p.id()),
                    )
                    .with_hint(format!("leave out `plugin` to use the best match ({e})")),
                )
            });
        }
        let mut last = None;
        for (p, _) in self.candidates(info) {
            if size > p.max_bytes() {
                continue;
            }
            match p.diff(old, new) {
                Ok(r) => return Ok(r),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| Error::Internal("no diff plugin matched".into())))
    }
}

/// The `422` of a plugin that the caller named, for content over its [`DiffPlugin::max_bytes`].
fn too_large_for(p: &dyn DiffPlugin) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            format!("the plugin {} cannot compare these versions", p.id()),
        )
        .with_hint(format!(
            "leave out `plugin` to use the best match (this plugin compares at most {} bytes)",
            p.max_bytes()
        )),
    )
}

/// The most bytes of one version that a plugin reads, when it sets no other limit. Larger versions
/// get the binary result.
pub const MAX_DIFF_BYTES: u64 = 32 * 1024 * 1024;
/// The bytes of the content that plugins see when they decide if they match.
pub const HEAD_BYTES: u64 = 4096;
/// The diffs that this process runs at once. Provisional: the largest diff at the limits of the
/// plugins that was measured takes 172 MiB (see `super::plugins`) and at most 8 MiB of contents, so
/// two take about 360 MiB; the staging pod has 512 MiB for everything. A result that was made waits
/// for its client without a slot: about 4 MiB at most, and as much for its JSON body
/// ([`super::plugins::MAX_RESULT_BYTES`]).
pub const MAX_DIFFS: usize = 2;
/// The diffs of one tenant that this process runs at once: fewer than [`MAX_DIFFS`], so one tenant
/// never holds every slot. Provisional.
pub const MAX_TENANT_DIFFS: usize = 1;
/// The most cached results.
const CACHE_ENTRIES: usize = 1024;
/// The most bytes of all cached results together, roughly ([`result_bytes`]).
const CACHE_BYTES: usize = 32 * 1024 * 1024;
/// A result over this size is not cached.
const CACHE_RESULT_BYTES: usize = 1024 * 1024;

/// The most tries of one comparison when its versions are saved meanwhile. After the last one the
/// answer is `409 conflict`.
pub const MAX_ATTEMPTS: usize = 3;

/// The plugins that may answer, best first; the contents; and the tenant. The plugins are part of the
/// key because a file's name and type choose them, and when the first one fails the next one makes the
/// result (backlog T-570). A plugin that the caller names is alone.
type CacheKey = (Vec<String>, (Hash, Hash), TenantId);

/// The cached results. When it is full it starts again.
#[derive(Default)]
struct DiffCache {
    results: HashMap<CacheKey, DiffResult>,
    bytes: usize,
}

impl DiffCache {
    fn insert(&mut self, key: CacheKey, r: &DiffResult) {
        let bytes = result_bytes(r);
        if bytes > CACHE_RESULT_BYTES {
            return;
        }
        if self.results.len() >= CACHE_ENTRIES || self.bytes + bytes > CACHE_BYTES {
            self.results.clear();
            self.bytes = 0;
        }
        if self.results.insert(key, r.clone()).is_none() {
            self.bytes += bytes;
        }
    }
}

/// The memory of a result, roughly.
fn result_bytes(r: &DiffResult) -> usize {
    fn change(c: &DiffChange) -> usize {
        let text = |t: &Option<String>| t.as_ref().map_or(0, String::len);
        std::mem::size_of::<DiffChange>()
            + text(&c.path)
            + text(&c.label)
            + text(&c.old)
            + text(&c.new)
            + text(&c.change)
            + c.detail.iter().map(change).sum::<usize>()
    }
    std::mem::size_of::<DiffResult>() + r.changes.iter().map(change).sum::<usize>()
}

/// The slots of the running diffs (see the module docs).
struct DiffSlots {
    all: Arc<Semaphore>,
    tenants: Mutex<HashMap<TenantId, Arc<Semaphore>>>,
}

/// One slot. It goes into the blocking task: a request that ends early does not free the slot of a
/// plugin that still runs.
struct DiffSlot {
    _tenant: OwnedSemaphorePermit,
    _all: OwnedSemaphorePermit,
}

impl DiffSlots {
    fn new() -> Self {
        Self {
            all: Arc::new(Semaphore::new(MAX_DIFFS)),
            tenants: Mutex::new(HashMap::new()),
        }
    }

    /// Waits for a slot: first for one of the tenant, so the waiting diffs of one tenant do not
    /// stand in the queue of the others. The request timeout ends a wait that is too long.
    async fn take(&self, tenant: TenantId) -> Result<DiffSlot> {
        let closed =
            |_: tokio::sync::AcquireError| Error::Internal("the diff slots are closed".into());
        let own = {
            let mut tenants = self.tenants.lock().expect("diff slots");
            // A semaphore that nobody holds or waits for has all its permits.
            tenants.retain(|_, s| Arc::strong_count(s) > 1);
            tenants
                .entry(tenant)
                .or_insert_with(|| Arc::new(Semaphore::new(MAX_TENANT_DIFFS)))
                .clone()
        };
        let of_tenant = own.acquire_owned().await.map_err(closed)?;
        let of_all = self.all.clone().acquire_owned().await.map_err(closed)?;
        Ok(DiffSlot {
            _tenant: of_tenant,
            _all: of_all,
        })
    }
}

/// The diff service over the version store and the transfers (both permission-checked).
pub struct PluginDiffService {
    nodes: Arc<dyn NodeStore>,
    versions: Arc<dyn VersionStore>,
    transfers: Arc<dyn Transfers>,
    registry: Arc<DiffRegistry>,
    slots: DiffSlots,
    cache: Mutex<DiffCache>,
}

impl PluginDiffService {
    pub fn new(
        nodes: Arc<dyn NodeStore>,
        versions: Arc<dyn VersionStore>,
        transfers: Arc<dyn Transfers>,
    ) -> Self {
        Self::with_registry(nodes, versions, transfers, DiffRegistry::builtin())
    }

    /// The service with these plugins.
    pub fn with_registry(
        nodes: Arc<dyn NodeStore>,
        versions: Arc<dyn VersionStore>,
        transfers: Arc<dyn Transfers>,
        registry: DiffRegistry,
    ) -> Self {
        Self {
            nodes,
            versions,
            transfers,
            registry: Arc::new(registry),
            slots: DiffSlots::new(),
            cache: Mutex::new(DiffCache::default()),
        }
    }

    fn cached(&self, key: &CacheKey) -> Option<DiffResult> {
        let cache = self.cache.lock().expect("diff cache");
        cache.results.get(key).cloned()
    }

    /// The first `limit` bytes of the version `v`, as it was selected. `None` when it was saved
    /// meanwhile: the caller selects again.
    async fn read(
        &self,
        ctx: &Context,
        node: NodeId,
        v: &Version,
        limit: u64,
    ) -> Result<Option<Vec<u8>>> {
        let size = v.size_bytes.max(0) as u64;
        let expected = size.min(limit);
        let range = (size > limit).then(|| crate::blobs::ByteRange {
            start: 0,
            end: limit - 1,
        });
        let opened = self
            .transfers
            .open_content(ctx, node, Some(v.id), range)
            .await;
        let mut content = match opened {
            Ok(c) => c,
            // `v` has bytes, and the content has none now.
            Err(Error::Api(e)) if e.code == ErrorCode::RangeNotSatisfiable => return Ok(None),
            Err(e) => return Err(e),
        };
        // The hash and the size come from the same row as the chunks of the body.
        if content.content_hash != v.content_hash || content.total_size != size {
            return Ok(None);
        }
        let wrong_length =
            || Error::Internal(format!("version {} has not the bytes of its size", v.id.0));
        let mut out = Vec::with_capacity(expected as usize);
        while let Some(part) = content.body.next().await {
            let part = part?;
            if (out.len() + part.len()) as u64 > expected {
                return Err(wrong_length());
            }
            out.extend_from_slice(&part);
        }
        if out.len() as u64 != expected {
            return Err(wrong_length());
        }
        Ok(Some(out))
    }

    /// One try of [`DiffService::plugins`]. `None` when the version was saved meanwhile.
    async fn try_plugins(
        &self,
        ctx: &Context,
        node: NodeId,
    ) -> Result<Option<Vec<DiffPluginInfo>>> {
        // The version list checks `view` first (not_found for another tenant or no access);
        // only then is the node read.
        let head_version = self
            .versions
            .list(
                ctx,
                node,
                PageRequest {
                    cursor: None,
                    limit: Some(1),
                },
            )
            .await?
            .items
            .into_iter()
            .next();
        let n = self.nodes.get(ctx, node).await?;
        let (content_type, head) = match head_version {
            Some(v) => {
                let Some(head) = self.read(ctx, node, &v, HEAD_BYTES).await? else {
                    return Ok(None);
                };
                (v.content_type.or(n.node_type.clone()), head)
            }
            None => (n.node_type.clone(), vec![]),
        };
        let info = ContentInfo {
            name: &n.name,
            content_type: content_type.as_deref(),
            head: &head,
        };
        let plugins = self
            .registry
            .candidates(&info)
            .into_iter()
            .map(|(p, priority)| {
                let (name, version) = p.id().split_once('@').unwrap_or((p.id(), ""));
                DiffPluginInfo {
                    name: name.to_string(),
                    version: version.to_string(),
                    priority,
                }
            })
            .collect();
        Ok(Some(plugins))
    }

    /// One try of [`DiffService::diff`]. `None` when a version was saved meanwhile. `slot` stays
    /// with the caller until a plugin runs, so the next try does not wait again.
    async fn try_diff(
        &self,
        ctx: &Context,
        node: NodeId,
        (from, to): (VersionId, VersionId),
        forced: Option<&dyn DiffPlugin>,
        slot: &mut Option<DiffSlot>,
    ) -> Result<Option<DiffResult>> {
        let a = self.versions.get(ctx, node, from).await?;
        let b = self.versions.get(ctx, node, to).await?;
        let n = self.nodes.get(ctx, node).await?;
        let size = a.size_bytes.max(b.size_bytes).max(0) as u64;
        let equal = a.content_hash == b.content_hash;
        if let Some(p) = forced
            && size > p.max_bytes()
        {
            return Err(too_large_for(p));
        }
        let Some(head) = self.read(ctx, node, &b, HEAD_BYTES).await? else {
            return Ok(None);
        };
        let content_type = b.content_type.clone().or(n.node_type.clone());
        // The plugins that take content of this size, and whether a better one was left out.
        let (chain, left_out) = match forced {
            Some(p) => (vec![p.id().to_string()], false),
            None => {
                let candidates = self.registry.candidates(&ContentInfo {
                    name: &n.name,
                    content_type: content_type.as_deref(),
                    head: &head,
                });
                let fits = |p: &dyn DiffPlugin| size <= p.max_bytes();
                let left_out = candidates.first().is_some_and(|(p, _)| !fits(*p));
                let chain = candidates.iter().filter(|(p, _)| fits(*p));
                (chain.map(|(p, _)| p.id().to_string()).collect(), left_out)
            }
        };
        let chosen = chain
            .first()
            .ok_or_else(|| Error::Internal("no diff plugin matched".into()))?;
        let mut r = if chosen == super::plugins::BinaryPlugin::ID {
            // The sizes and the hashes say it all: no more is read than the head above.
            super::plugins::binary_result(a.size_bytes as u64, b.size_bytes as u64, equal)
        } else if equal {
            super::plugins::equal_result(chosen)
        } else {
            let hashes = (a.content_hash, b.content_hash);
            let key = (chain, hashes, ctx.tenant);
            match self.cached(&key) {
                Some(r) => r,
                None => {
                    if slot.is_none() {
                        *slot = Some(self.slots.take(ctx.tenant).await?);
                    }
                    // The same diff may have ended while this one waited.
                    match self.cached(&key) {
                        Some(r) => r,
                        None => {
                            let Some(old) = self.read(ctx, node, &a, MAX_DIFF_BYTES).await? else {
                                return Ok(None);
                            };
                            let Some(new) = self.read(ctx, node, &b, MAX_DIFF_BYTES).await? else {
                                return Ok(None);
                            };
                            let slot = slot.take();
                            let registry = self.registry.clone();
                            let forced = forced.map(|p| p.id().to_string());
                            let name = n.name.clone();
                            let r = tokio::task::spawn_blocking(move || {
                                let _slot = slot;
                                let info = ContentInfo {
                                    name: &name,
                                    content_type: content_type.as_deref(),
                                    head: &head,
                                };
                                let forced = forced.as_deref().and_then(|id| registry.by_name(id));
                                registry.diff(&info, &old, &new, forced)
                            })
                            .await
                            .map_err(|e| Error::Internal(format!("a diff plugin failed: {e}")))??;
                            self.cache.lock().expect("diff cache").insert(key, &r);
                            r
                        }
                    }
                }
            }
        };
        // A better plugin exists, but the versions are too large for it.
        r.truncated |= left_out && !equal;
        r.from = Some(from);
        r.to = Some(to);
        Ok(Some(r))
    }
}

/// The `409` after the last try.
fn changed_meanwhile() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the file changed while its versions were read",
        )
        .with_hint("try again in a few seconds"),
    )
}

#[async_trait]
impl DiffService for PluginDiffService {
    async fn plugins(&self, ctx: &Context, node: NodeId) -> Result<Vec<DiffPluginInfo>> {
        for _ in 0..MAX_ATTEMPTS {
            if let Some(found) = self.try_plugins(ctx, node).await? {
                return Ok(found);
            }
        }
        Err(changed_meanwhile())
    }

    async fn diff(
        &self,
        ctx: &Context,
        node: NodeId,
        from: VersionId,
        to: VersionId,
        plugin: Option<String>,
    ) -> Result<DiffResult> {
        let forced = match plugin.as_deref() {
            Some(name) => Some(self.registry.by_name(name).ok_or_else(|| {
                Error::Api(
                    ApiError::new(
                        ErrorCode::ValidationFailed,
                        format!("no diff plugin `{name}`"),
                    )
                    .with_hint("see GET /v1/nodes/{node_id}/diff/plugins"),
                )
            })?),
            None => None,
        };
        let mut slot = None;
        for _ in 0..MAX_ATTEMPTS {
            let versions = (from, to);
            if let Some(r) = self
                .try_diff(ctx, node, versions, forced, &mut slot)
                .await?
            {
                return Ok(r);
            }
        }
        Err(changed_meanwhile())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(bytes: usize) -> DiffResult {
        let mut r = super::super::plugins::binary_result(1, 2, false);
        r.changes[0].old = Some("x".repeat(bytes));
        r
    }

    fn key(n: usize) -> CacheKey {
        let h = Hash::of(&n.to_be_bytes());
        (vec!["text@1.0.0".into()], (h, h), TenantId::new())
    }

    /// Card FILES-SAFE, FILES-2: the cache is bounded in bytes, not only in results.
    #[test]
    fn the_cache_is_bounded_in_bytes() {
        let mut c = DiffCache::default();
        c.insert(key(0), &result(CACHE_RESULT_BYTES));
        assert!(c.results.is_empty(), "too large to keep");
        for n in 0..200 {
            c.insert(key(n), &result(CACHE_RESULT_BYTES / 2));
            let held: usize = c.results.values().map(result_bytes).sum();
            assert_eq!(held, c.bytes);
            assert!(held <= CACHE_BYTES);
        }
        assert!(!c.results.is_empty());
    }

    /// Card FILES-SAFE, FILES-2: one tenant never holds every slot, and a slot that is given back
    /// is free again.
    #[tokio::test]
    async fn one_tenant_does_not_take_every_slot() {
        let slots = DiffSlots::new();
        let (a, b) = (TenantId::new(), TenantId::new());
        let short = std::time::Duration::from_millis(50);
        let first = slots.take(a).await.unwrap();
        assert!(
            tokio::time::timeout(short, slots.take(a)).await.is_err(),
            "the second diff of the tenant waits"
        );
        let other = tokio::time::timeout(short, slots.take(b))
            .await
            .expect("another tenant has a slot")
            .unwrap();
        assert!(
            tokio::time::timeout(short, slots.take(TenantId::new()))
                .await
                .is_err(),
            "the process has no more slots"
        );
        drop((first, other));
        slots.take(a).await.unwrap();
        assert!(
            slots.tenants.lock().unwrap().len() <= 1,
            "no list of idle tenants"
        );
    }
}
