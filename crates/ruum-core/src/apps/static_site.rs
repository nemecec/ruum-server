//! The object layout of static sites, version 1 (card W-2s writes, card G-1a reads; the seam 1
//! of `panel/step3-wave2.md`).
//!
//! - Each file of a static image is one whole object, named by its BLAKE3 hash:
//!   `apps/static/<tenant_id>/files/<blake3 hex>` (R-1's [`StaticFile::content`]). Files of
//!   several deployments of one tenant share objects (content-addressed). No object is shared
//!   across tenants.
//! - The site index of one deployment is one object:
//!   `apps/static/<tenant_id>/sites/<deployment_id>.json`, the JSON of [`SiteIndex`]:
//!   `{"v":1, "tree": "<hex>", "spa_fallback": "<path>" | null, "files": {"<path>": {"hash":
//!   "<hex>", "size": n, "type": "<media type>"}}}`. Paths are relative to `static.root` of the
//!   manifest, with `/` separators, and follow the archive path rules of decision 0006 H.
//! - The index is written before the deployment becomes `ready` and is never changed.
//! - The gateway never builds an object key from a request path: it looks the path up in the
//!   index ([`SiteIndex::resolve`]: an exact match, then `<path>/index.html`, then
//!   `spa_fallback` for navigations); a miss is the gateway's own `404`. A path segment that is
//!   empty, `.` or `..`, or that holds `%`, `\` or a control byte, is refused before the lookup
//!   ([`request_path`]; decision 0006 G point 4).
//!
//! Everything goes through the `object_store` abstraction: `InMemory` in tests and on a server
//! without S3, Garage or S3 for real.
//!
//! # A bucket of their own, and no key in the gateway (decision 0008-4)
//!
//! The objects live in a bucket of their own (`RUUM_STATIC_S3_BUCKET`), not in the tenant blob
//! bucket. Only the core holds a key and writes. The Internet-facing gateway holds no object
//! store key at all: for each request it asks the core's internal listener for the file of a
//! path ([`StaticSites::link`]), and the core answers with the index entry and a link that it
//! signs with its own key (S3 SigV4 query signing, `GET` of that one object, valid for
//! [`LINK_TTL`]). The gateway fetches the bytes from the object store with that link. So a
//! compromised gateway can read only the files of sites that serve now (the core checks the
//! deployment first) and can change nothing. Hetzner keys cannot be limited to one bucket or to
//! reads, so a "read-only gateway key" is not possible there without running Garage as well;
//! a signed link needs no extra service and limits each grant to one object and one minute.
//!
//! A server of an earlier release wrote the objects under the same keys into the blob bucket.
//! [`StaticSites::migrate_legacy`] copies them into the static bucket (the files of an index
//! before the index); until a site has moved, [`StaticSites::link`] links to it in the blob
//! bucket. The copies in the blob bucket stay in this release, so a rollback to the earlier
//! release still finds every site it wrote (Kimi k14i6, 2); `migrate_legacy` can delete them,
//! and a later release does that (backlog I6-3D-3).
//!
//! Objects stay when a preview expires (they may be shared with another deployment); the
//! sweeper deletes only the index of an expired preview. The garbage collection of static sites
//! ([`StaticSites::collect`], run by [`super::static_gc`]; backlog W2S-1) deletes the indexes of
//! deployments that can no longer be served or deployed again, then every file object that no
//! remaining index names. Objects younger than a grace period stay, and a site is written under
//! a shared lock that the collection takes exclusively, so a file that a writer found and did
//! not store again is never deleted under it.
//!
//! The objects of a tenant count against its storage quota ([`StaticSites::stored_bytes`]); a
//! site is written only when its new objects fit ([`StaticSites::write_site_within`]).

use crate::blobs::Hash;
use crate::error::{Error, Result};
use crate::ids::TenantId;
use crate::runtime::{StaticFile, StaticImage};
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path;
use object_store::signer::Signer;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

/// The version of the layout and of the index JSON.
pub const LAYOUT_VERSION: u32 = 1;

/// The largest index object [`StaticSites::read_index`] reads (a site of the largest file
/// count with long paths stays far below it).
pub const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;

/// The object key of a file of a static site.
pub fn file_key(tenant: TenantId, hash: &Hash) -> Path {
    Path::from(format!("apps/static/{tenant}/files/{}", hash.to_hex()))
}

/// The object key of the index of one deployment.
pub fn index_key(tenant: TenantId, deployment: Uuid) -> Path {
    Path::from(format!("apps/static/{tenant}/sites/{deployment}.json"))
}

/// How many indexes [`StaticSites::delete_indexes`] deletes in one request (the most that one
/// bulk delete of S3 takes), the page size of the purge of an app's sites, and the largest
/// delete request of that purge (its requests start at one key and double).
pub const DELETE_BATCH: usize = 1000;

/// The deployment ID of an index key ([`index_key`]).
fn index_id(path: &Path) -> Result<Uuid> {
    path.filename()
        .and_then(|n| n.strip_suffix(".json"))
        .and_then(|n| n.parse::<Uuid>().ok())
        .ok_or_else(|| Error::Internal(format!("not the key of a site index: {path}")))
}

/// The prefix of every static object of all tenants.
const ROOT_PREFIX: &str = "apps/static";

/// The prefix of every static object of a tenant.
fn tenant_prefix(tenant: TenantId) -> Path {
    Path::from(format!("{ROOT_PREFIX}/{tenant}"))
}

/// The prefix of the file objects of a tenant.
fn files_prefix(tenant: TenantId) -> Path {
    Path::from(format!("{ROOT_PREFIX}/{tenant}/files"))
}

/// The prefix of the site indexes of a tenant.
fn sites_prefix(tenant: TenantId) -> Path {
    Path::from(format!("{ROOT_PREFIX}/{tenant}/sites"))
}

/// The distinct contents of a site's files: `(hash, size)`, in order of first use. CPU work
/// (BLAKE3 over every byte): call it on the blocking pool for a large site.
pub fn site_contents(files: &[(String, Bytes)]) -> Vec<(Hash, u64)> {
    distinct_contents(&static_files(files))
}

/// The files of a site as entries of a static image (one BLAKE3 pass over every byte).
fn static_files(files: &[(String, Bytes)]) -> Vec<StaticFile> {
    files
        .iter()
        .map(|(path, data)| StaticFile {
            path: path.clone(),
            content: Hash::of(data),
            size: data.len() as u64,
        })
        .collect()
}

/// The distinct contents of image entries, in order of first use.
fn distinct_contents(list: &[StaticFile]) -> Vec<(Hash, u64)> {
    let mut seen = std::collections::HashSet::new();
    list.iter()
        .map(|f| (f.content, f.size))
        .filter(|(h, _)| seen.insert(*h))
        .collect()
}

/// The serialized index of a site (what [`StaticSites::write_site`] stores last).
fn index_bytes(index: &SiteIndex) -> Result<Bytes> {
    serde_json::to_vec(index)
        .map(Bytes::from)
        .map_err(|e| Error::Internal(format!("site index: {e}")))
}

/// What a site needs from the storage quota (backlog W2S-1): the distinct contents of its
/// files and the size of its index. A deployment stores the file objects that do not exist
/// yet and always one new index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SiteNeed {
    /// `(hash, size)` of each distinct content, in order of first use.
    pub contents: Vec<(Hash, u64)>,
    /// The bytes of the site's index object.
    pub index_bytes: u64,
}

impl SiteNeed {
    /// The need of a site with `files` (as [`StaticSites::write_site`] takes them). CPU work
    /// (BLAKE3 over every byte): call it on the blocking pool for a large site.
    pub fn of(files: &[(String, Bytes)], spa_fallback: Option<String>) -> Result<Self> {
        let list = static_files(files);
        let contents = distinct_contents(&list);
        let index = SiteIndex::of(&StaticImage::new(list), spa_fallback);
        Ok(Self {
            contents,
            index_bytes: index_bytes(&index)?.len() as u64,
        })
    }

    /// The bytes of every content and the index, as if nothing were stored yet.
    pub fn total_bytes(&self) -> u64 {
        self.contents
            .iter()
            .fold(self.index_bytes, |t, (_, n)| t.saturating_add(*n))
    }
}

/// How many object store requests one site write, check or copy sends at the same time.
const OBJECT_CONCURRENCY: usize = 16;

/// `403 quota_exceeded`: the new objects of a site do not fit into the tenant's storage.
/// Only the bytes the site needs are named: the free storage of the tenant is not shown,
/// because every caller with `edit` on the app reads a stage error, guests too, and a guest
/// may not read the tenant's usage (`getLimits` needs a member).
pub fn quota_exceeded(needed: u64) -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::QuotaExceeded,
            format!(
                "the space has no storage left for the files of this site \
                 ({needed} new bytes)"
            ),
        )
        .with_hint(
            "delete files (and empty the trash) or apps you do not need, or ask the tenant owner \
             about a larger plan",
        )
        .with_details(serde_json::json!({ "needed_bytes": needed })),
    )
}

/// `409 conflict`: the static site files of a deployment are gone, so it cannot go live (card
/// IMAGE-LIFE, backlog W2S-4). The text holds for a version that somebody goes back to and for a
/// preview that somebody publishes (backlog T-569).
pub(crate) fn version_files_gone(deployment: Uuid) -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the static files of this deployment are no longer available, so it cannot go live",
        )
        .with_hint("deploy a new preview and publish it, or go back to another version")
        .with_details(serde_json::json!({
            "reason": "version_files_gone",
            "deployment_id": deployment,
        })),
    )
}

/// What the garbage collection does with the index of one deployment
/// ([`StaticSites::collect`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexFate {
    /// The deployment may still be served or deployed again: its files stay.
    Keep,
    /// An old published release beyond the retention window while `RUUM_APP_VERSION_RECLAIM`
    /// is off (card IMAGE-LIFE, backlog W2S-4): keep the index and its files, but count what
    /// would be deleted if reclamation were enabled.
    KeepWouldDelete,
    /// The deployment ended for good (or its app was purged): the index goes now.
    Delete,
    /// No row names the deployment: a release whose row is not written yet, or what is left of
    /// a purged app. The index goes once it is older than the grace period.
    DeleteIfOld,
}

/// What one run of [`StaticSites::collect`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiteGcReport {
    pub indexes_deleted: u64,
    pub files_deleted: u64,
    /// The bytes of the deleted objects (indexes and files).
    pub bytes_freed: u64,
    pub indexes_kept: u64,
    pub files_kept: u64,
    /// Tenants whose file sweep waited for a deployment that may still write its site (see
    /// [`StaticSites::collect`]).
    pub file_sweeps_skipped: u64,
    /// Old published release indexes beyond the retention window that would be deleted if
    /// `RUUM_APP_VERSION_RECLAIM` were enabled (card IMAGE-LIFE, backlog W2S-4).
    pub would_reclaim_releases: u64,
    /// File objects referenced only by those old releases (and older than the grace cutoff)
    /// that would be deleted if `RUUM_APP_VERSION_RECLAIM` were enabled.
    pub would_delete_release_files: u64,
    /// Bytes of those old release indexes and exclusive files that would be freed.
    pub would_free_release_bytes: u64,
}

impl std::ops::AddAssign for SiteGcReport {
    fn add_assign(&mut self, o: Self) {
        self.indexes_deleted += o.indexes_deleted;
        self.files_deleted += o.files_deleted;
        self.bytes_freed += o.bytes_freed;
        self.indexes_kept += o.indexes_kept;
        self.files_kept += o.files_kept;
        self.file_sweeps_skipped += o.file_sweeps_skipped;
        self.would_reclaim_releases += o.would_reclaim_releases;
        self.would_delete_release_files += o.would_delete_release_files;
        self.would_free_release_bytes += o.would_free_release_bytes;
    }
}

/// The size of an object, `None` when it does not exist. Takes owned values, so many of these
/// run at the same time inside a future that must be `Send`.
async fn object_size(store: Arc<dyn ObjectStore>, key: Path) -> Result<Option<u64>> {
    match store.head(&key).await {
        Ok(m) => Ok(Some(m.size)),
        Err(object_store::Error::NotFound { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// True when the object was written at or before `cutoff` (Unix milliseconds).
fn older(meta: &object_store::ObjectMeta, cutoff_ms: i128) -> bool {
    i128::from(meta.last_modified.timestamp_millis()) <= cutoff_ms
}

/// One file of a [`SiteIndex`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// The BLAKE3 hash of the file (lower-case hex): its object is [`file_key`].
    pub hash: String,
    pub size: u64,
    /// The media type the gateway sends (`Content-Type`).
    #[serde(rename = "type")]
    pub media_type: String,
}

impl IndexEntry {
    /// The hash of the entry.
    pub fn content_hash(&self) -> Result<Hash> {
        Hash::from_hex(&self.hash)
            .map_err(|_| Error::Internal(format!("a site index names a bad hash {}", self.hash)))
    }
}

/// The index of one deployment's static site (layout v1, see the module docs).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteIndex {
    pub v: u32,
    /// The tree hash of R-1 ([`StaticImage::tree_hash`]), lower-case hex.
    pub tree: String,
    /// The file served for a navigation that matches no file (a single-page app).
    pub spa_fallback: Option<String>,
    /// The files by path.
    pub files: BTreeMap<String, IndexEntry>,
}

impl SiteIndex {
    /// The index of a static image.
    pub fn of(image: &StaticImage, spa_fallback: Option<String>) -> Self {
        let files = image
            .files
            .iter()
            .map(|f| {
                (
                    f.path.clone(),
                    IndexEntry {
                        hash: f.content.to_hex(),
                        size: f.size,
                        media_type: media_type(&f.path).to_string(),
                    },
                )
            })
            .collect();
        Self {
            v: LAYOUT_VERSION,
            tree: image.tree.to_hex(),
            spa_fallback,
            files,
        }
    }

    /// The static image this index describes (R-1's type), with its tree hash checked.
    pub fn image(&self) -> Result<StaticImage> {
        let mut files = Vec::with_capacity(self.files.len());
        for (path, e) in &self.files {
            files.push(StaticFile {
                path: path.clone(),
                content: e.content_hash()?,
                size: e.size,
            });
        }
        let image = StaticImage::new(files);
        if image.tree.to_hex() != self.tree {
            return Err(Error::Internal(
                "a site index does not match its tree hash".into(),
            ));
        }
        Ok(image)
    }

    /// The file with this name, else with the same text all composed or all decomposed: an archive
    /// made on macOS can hold `ö` as `o` and a combining mark, and the page's link has the one
    /// letter (card GATEWAY-3). Three lookups, never a walk through the names: anybody can ask.
    fn find(&self, name: &str) -> Option<(&String, &IndexEntry)> {
        use unicode_normalization::UnicodeNormalization as _;
        if let Some(found) = self.files.get_key_value(name) {
            return Some(found);
        }
        if name.is_ascii() {
            return None;
        }
        self.files
            .get_key_value(&name.nfc().collect::<String>())
            .or_else(|| self.files.get_key_value(&name.nfd().collect::<String>()))
    }

    /// The entry for a request path (already checked by [`request_path`], without the leading
    /// `/`; empty for the site root): an exact match, then `<path>/index.html`, then
    /// `spa_fallback` when `navigation` is true. `None` is the gateway's own `404`. A match may
    /// differ in how its letters are composed ([`SiteIndex::find`]).
    pub fn resolve(&self, path: &str, navigation: bool) -> Option<(&str, &IndexEntry)> {
        if !path.is_empty()
            && let Some((k, e)) = self.find(path)
        {
            return Some((k.as_str(), e));
        }
        let index = if path.is_empty() {
            "index.html".to_string()
        } else {
            format!("{}/index.html", path.trim_end_matches('/'))
        };
        if let Some((k, e)) = self.find(&index) {
            return Some((k.as_str(), e));
        }
        if navigation
            && let Some(f) = &self.spa_fallback
            && let Some((k, e)) = self.find(f)
        {
            return Some((k.as_str(), e));
        }
        None
    }
}

/// Checks the path of a request (the part after the host, before `?`) and returns it without
/// the leading `/`. `None` refuses it before any lookup: a segment that is `.` or `..`, an
/// empty segment inside the path, a `%` (no encoded separators or bytes), a `\`, or a control
/// byte. A trailing `/` is allowed (a folder).
pub fn request_path(raw: &str) -> Option<&str> {
    let p = raw.strip_prefix('/')?;
    if p.bytes()
        .any(|b| b == b'%' || b == b'\\' || b.is_ascii_control() || b == 0x7f)
    {
        return None;
    }
    let body = p.strip_suffix('/').unwrap_or(p);
    if body.is_empty() {
        return if p.is_empty() { Some("") } else { None };
    }
    if body
        .split('/')
        .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return None;
    }
    Some(p)
}

/// The path of a request with its percent encoding decoded, once (card GATEWAY-3): browsers send
/// `/k%C3%B6%C3%B6k.jpg` for the file `köök.jpg`. `None` for a bad `%` form, an encoded `/` (it
/// would look like a separator afterwards), and bytes that are not UTF-8. The caller checks the
/// result with [`request_path`], which refuses what else an encoding can hide: dot segments,
/// `\`, control bytes, and a `%` (an encoding inside an encoding).
pub fn decode_path(raw: &str) -> Option<String> {
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut digit = || char::from(bytes.next()?).to_digit(16);
        let decoded = u8::try_from(digit()? * 16 + digit()?).ok()?;
        if decoded == b'/' {
            return None;
        }
        out.push(decoded);
    }
    String::from_utf8(out).ok()
}

/// The media type of a file name (by its extension; `application/octet-stream` otherwise).
pub fn media_type(path: &str) -> &'static str {
    let ext = path
        .rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "webmanifest" => "application/manifest+json",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "yaml" | "yml" => "text/yaml; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The index of a deployment in `store` (see [`StaticSites::read_index`]).
async fn read_index_in(
    store: &Arc<dyn ObjectStore>,
    tenant: TenantId,
    deployment: Uuid,
) -> Result<Option<SiteIndex>> {
    let r = match store.get(&index_key(tenant, deployment)).await {
        Ok(r) => r,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if r.meta.size > MAX_INDEX_BYTES {
        return Err(Error::Internal(format!(
            "the site index of {deployment} is too large"
        )));
    }
    let bytes = r.bytes().await?;
    let index: SiteIndex = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Internal(format!("the site index of {deployment}: {e}")))?;
    if index.v != LAYOUT_VERSION {
        return Err(Error::Internal(format!(
            "the site index of {deployment} has layout version {}",
            index.v
        )));
    }
    Ok(Some(index))
}

/// The bytes of every static object of `tenant` in `store` (tests).
#[cfg(test)]
async fn prefix_bytes(store: &Arc<dyn ObjectStore>, tenant: TenantId) -> Result<u64> {
    let mut list = store.list(Some(&tenant_prefix(tenant)));
    let mut total = 0u64;
    while let Some(meta) = list.next().await {
        total = total.saturating_add(meta?.size);
    }
    Ok(total)
}

/// What [`StaticSites::write_site`] did.
#[derive(Clone, Debug)]
pub struct WrittenSite {
    pub index: SiteIndex,
    pub image: StaticImage,
    /// The bytes of file objects that did not exist before (for the storage meter).
    pub new_bytes: u64,
}

/// How long a link of [`StaticSites::link`] is valid. The gateway fetches at once; the time
/// only covers a slow first byte of the object store.
pub const LINK_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// What one run of [`StaticSites::migrate_legacy`] did for one tenant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LegacyReport {
    /// Indexes that are now in the static bucket.
    pub indexes: u64,
    /// File objects copied into the static bucket.
    pub files_copied: u64,
    /// Objects deleted from the blob bucket.
    pub deleted: u64,
    pub bytes_deleted: u64,
    /// Objects that `delete` would have deleted (`RUUM_STATIC_DELETE_LEGACY`, backlog I6-3D-3).
    pub would_delete: u64,
    pub would_free_bytes: u64,
    /// Indexes left in the blob bucket: unreadable, or a file they name is missing.
    pub skipped: u64,
}

impl std::ops::AddAssign for LegacyReport {
    fn add_assign(&mut self, o: Self) {
        self.indexes += o.indexes;
        self.files_copied += o.files_copied;
        self.deleted += o.deleted;
        self.bytes_deleted += o.bytes_deleted;
        self.would_delete += o.would_delete;
        self.would_free_bytes += o.would_free_bytes;
        self.skipped += o.skipped;
    }
}

/// The static sites over an object store.
#[derive(Clone)]
pub struct StaticSites {
    store: Arc<dyn ObjectStore>,
    /// Signs the read links of [`StaticSites::link`] with the key of `store`. Set once, by the
    /// wiring of the server (or a test world); without it no link is made.
    links: Arc<std::sync::OnceLock<Arc<dyn Signer>>>,
    /// The blob bucket, where a server of an earlier release wrote the same objects
    /// ([`StaticSites::migrate_legacy`]).
    legacy: Option<Arc<dyn ObjectStore>>,
    /// Signs read links in the blob bucket, for a site whose objects have not moved yet.
    legacy_links: Option<Arc<dyn Signer>>,
}

impl std::fmt::Debug for StaticSites {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StaticSites({})", self.store)
    }
}

impl StaticSites {
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Self {
            store,
            links: Arc::default(),
            legacy: None,
            legacy_links: None,
        }
    }

    /// The sites with `signer` for their read links. `signer` must sign for the same bucket
    /// as the store (the server passes the same S3 client).
    pub fn with_links(self, signer: Arc<dyn Signer>) -> Self {
        self.set_links(signer);
        self
    }

    /// Sets the signer of the read links once (every clone shares it); `false` when one was
    /// set before (that one stays).
    pub fn set_links(&self, signer: Arc<dyn Signer>) -> bool {
        self.links.set(signer).is_ok()
    }

    /// True when the sites can sign read links (the gateway can serve their files).
    pub fn links_enabled(&self) -> bool {
        self.links.get().is_some()
    }

    /// The sites with `legacy`, the blob bucket that a server of an earlier release wrote the
    /// same objects into ([`StaticSites::migrate_legacy`]).
    pub fn with_legacy(mut self, legacy: Arc<dyn ObjectStore>) -> Self {
        self.legacy = Some(legacy);
        self
    }

    /// The signer of the blob bucket: until a site's objects have moved, [`StaticSites::link`]
    /// links to them there (Kimi k14i6, 1: no false `404` in the first sweep after an upgrade).
    pub fn with_legacy_links(mut self, signer: Arc<dyn Signer>) -> Self {
        self.legacy_links = Some(signer);
        self
    }

    /// True when there is a blob bucket to migrate from.
    pub fn has_legacy(&self) -> bool {
        self.legacy.is_some()
    }

    /// Sites in an in-process object store, for tests and a server without S3.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(object_store::memory::InMemory::new()))
    }

    /// Stores each file as a content-addressed object (skipping objects that exist), then the
    /// index of `deployment`. `files` are `(path, bytes)` with paths relative to the site root,
    /// already checked by the unpacker (decision 0006 H); a bad or repeated path is refused
    /// here too (R-1's [`StaticImage::verify`]). The index is written last, so a reader that
    /// finds it finds every file.
    pub async fn write_site(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        files: &[(String, Bytes)],
        spa_fallback: Option<String>,
    ) -> Result<WrittenSite> {
        self.write_site_within(tenant, deployment, files, spa_fallback, None)
            .await
    }

    /// [`StaticSites::write_site`] with a storage budget: when the file objects that do not
    /// exist yet and the new index need more than `budget` bytes, nothing is stored and the
    /// answer is [`quota_exceeded`]. `None` is no budget.
    pub async fn write_site_within(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        files: &[(String, Bytes)],
        spa_fallback: Option<String>,
        budget: Option<u64>,
    ) -> Result<WrittenSite> {
        let list = static_files(files);
        let data: std::collections::HashMap<Hash, &Bytes> = list
            .iter()
            .zip(files)
            .map(|(f, (_, d))| (f.content, d))
            .collect();
        let contents = distinct_contents(&list);
        let image = StaticImage::new(list);
        // Check the paths before anything is stored.
        image
            .verify()
            .map_err(|e| Error::Internal(format!("the static image is not valid: {e}")))?;
        let index = SiteIndex::of(&image, spa_fallback);
        let index_body = index_bytes(&index)?;
        // The objects that are missing, found before anything is stored (the budget check).
        let missing = self.missing(tenant, &contents).await?;
        let new_bytes: u64 = missing.iter().map(|(_, n)| *n).sum();
        if let Some(free) = budget {
            let needed = new_bytes.saturating_add(index_body.len() as u64);
            if needed > free {
                return Err(quota_exceeded(needed));
            }
        }
        // Owned futures (no borrow in the stream: the stage future must stay `Send`).
        let puts: Vec<_> = missing
            .iter()
            .filter_map(|(h, _)| data.get(h).map(|d| (file_key(tenant, h), (*d).clone())))
            .map(|(key, d)| {
                let store = self.store.clone();
                async move {
                    store
                        .put(&key, PutPayload::from_bytes(d))
                        .await
                        .map(|_| ())
                        .map_err(Error::from)
                }
            })
            .collect();
        futures::stream::iter(puts)
            .buffer_unordered(OBJECT_CONCURRENCY)
            .try_collect::<Vec<()>>()
            .await?;
        self.store
            .put(
                &index_key(tenant, deployment),
                PutPayload::from_bytes(index_body),
            )
            .await?;
        Ok(WrittenSite {
            index,
            image,
            new_bytes,
        })
    }

    /// True when the file object of `hash` exists with `size` bytes (tests).
    #[cfg(test)]
    async fn has_file(&self, tenant: TenantId, hash: &Hash, size: u64) -> Result<bool> {
        Ok(object_size(self.store.clone(), file_key(tenant, hash)).await? == Some(size))
    }

    /// The contents of `contents` whose file objects do not exist yet, in their order. The
    /// checks run [`OBJECT_CONCURRENCY`] at a time (a site has up to 10,000 files).
    async fn missing(
        &self,
        tenant: TenantId,
        contents: &[(Hash, u64)],
    ) -> Result<Vec<(Hash, u64)>> {
        let heads: Vec<_> = contents
            .iter()
            .map(|(hash, _)| object_size(self.store.clone(), file_key(tenant, hash)))
            .collect();
        let found: Vec<Option<u64>> = futures::stream::iter(heads)
            .buffered(OBJECT_CONCURRENCY)
            .try_collect()
            .await?;
        Ok(contents
            .iter()
            .zip(found)
            .filter(|((_, size), f)| *f != Some(*size))
            .map(|(c, _)| *c)
            .collect())
    }

    /// The bytes that the file objects of `contents` ([`site_contents`]) that do not exist yet
    /// would add.
    pub async fn missing_bytes(&self, tenant: TenantId, contents: &[(Hash, u64)]) -> Result<u64> {
        Ok(self
            .missing(tenant, contents)
            .await?
            .iter()
            .fold(0u64, |t, (_, n)| t.saturating_add(*n)))
    }

    /// The bytes of every static object of the tenant (file objects and indexes): what counts
    /// against its storage quota.
    pub async fn stored_bytes(&self, tenant: TenantId) -> Result<u64> {
        let mut total = 0u64;
        let mut here = std::collections::HashSet::new();
        let mut list = self.store.list(Some(&tenant_prefix(tenant)));
        while let Some(meta) = list.next().await {
            let meta = meta?;
            total = total.saturating_add(meta.size);
            if self.legacy.is_some() {
                here.insert(meta.location);
            }
        }
        drop(list);
        // The tenant's objects in the blob bucket that the static bucket does not have (not
        // copied yet, written there later by a server of an earlier release, or left there by a
        // move that skipped them) count too: the union of both buckets (Kimi k14i6, 3).
        if let Some(legacy) = &self.legacy {
            let mut list = legacy.list(Some(&tenant_prefix(tenant)));
            while let Some(meta) = list.next().await {
                let meta = meta?;
                if !here.contains(&meta.location) {
                    total = total.saturating_add(meta.size);
                }
            }
        }
        Ok(total)
    }

    /// The tenants that have static objects (for the garbage collection of every tenant).
    /// Names under the prefix that are not tenant IDs are left out.
    pub async fn tenants(&self) -> Result<Vec<TenantId>> {
        let root = Path::from(ROOT_PREFIX);
        let r = self.store.list_with_delimiter(Some(&root)).await?;
        Ok(r.common_prefixes
            .iter()
            .filter_map(|p| p.filename())
            .filter_map(|n| n.parse::<Uuid>().ok())
            .map(TenantId)
            .collect())
    }

    /// The garbage collection of one tenant's static objects (the caller holds the tenant's
    /// site lock exclusively, [`super::static_gc`]). For each index, `fate` of its deployment
    /// decides: [`IndexFate::Keep`] keeps it, [`IndexFate::Delete`] deletes it,
    /// [`IndexFate::DeleteIfOld`] deletes it when it was written at or before `cutoff` and
    /// keeps it otherwise. The files of every kept index are marked; a file object that no
    /// kept index names and that was written at or before `cutoff` is deleted. An index that
    /// cannot be read stops the run before any file is deleted (a file is never freed on a
    /// list that could not be read). Objects whose names do not follow the layout are left
    /// alone.
    ///
    /// `in_flight`: deployments that may still be writing their site. When one of them has no
    /// index yet, no file is deleted in this run (the indexes are still collected): a writer
    /// that does not take the site lock (a server of the previous release during a rolling
    /// upgrade) may have found a file that no index names yet and skipped its upload.
    pub async fn collect(
        &self,
        tenant: TenantId,
        fate: &(dyn Fn(Uuid) -> IndexFate + Send + Sync),
        in_flight: &std::collections::HashSet<Uuid>,
        cutoff: time::OffsetDateTime,
    ) -> Result<SiteGcReport> {
        let cutoff_ms = cutoff.unix_timestamp_nanos() / 1_000_000;
        let mut report = SiteGcReport::default();
        let mut marked = std::collections::HashSet::new();
        let mut strictly_kept = std::collections::HashSet::new();
        let mut would_delete_files = std::collections::HashSet::new();
        // The indexes: mark or delete. Only their names and sizes are held.
        let mut indexes = Vec::new();
        let mut list = self.store.list(Some(&sites_prefix(tenant)));
        while let Some(meta) = list.next().await {
            // A stopped sweep only holds the lock.
            if super::sweep_lease::must_stop() {
                return Ok(report);
            }
            let meta = meta?;
            let Some(id) = meta
                .location
                .filename()
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|n| n.parse::<Uuid>().ok())
            else {
                continue;
            };
            indexes.push((id, meta));
        }
        drop(list);
        let writing = in_flight
            .iter()
            .any(|d| !indexes.iter().any(|(id, _)| id == d));
        for (id, meta) in indexes {
            if super::sweep_lease::must_stop() {
                return Ok(report);
            }
            let row_fate = fate(id);
            let delete = match row_fate {
                IndexFate::Keep | IndexFate::KeepWouldDelete => false,
                IndexFate::Delete => true,
                IndexFate::DeleteIfOld => older(&meta, cutoff_ms),
            };
            if delete {
                self.delete_index(tenant, id).await?;
                report.indexes_deleted += 1;
                report.bytes_freed = report.bytes_freed.saturating_add(meta.size);
                continue;
            }
            let would_reclaim = row_fate == IndexFate::KeepWouldDelete;
            if would_reclaim {
                report.would_reclaim_releases += 1;
                report.would_free_release_bytes =
                    report.would_free_release_bytes.saturating_add(meta.size);
            }
            // Deleted since the listing (the sweeper): nothing to mark.
            if let Some(index) = self.read_index(tenant, id).await? {
                for e in index.files.values() {
                    let h = e.content_hash()?;
                    marked.insert(h);
                    if would_reclaim {
                        would_delete_files.insert(h);
                    } else {
                        strictly_kept.insert(h);
                    }
                }
            }
            report.indexes_kept += 1;
        }
        if writing {
            report.file_sweeps_skipped += 1;
            return Ok(report);
        }
        // The files: sweep what no kept index names, as the listing streams (no list of every
        // file is held).
        let mut list = self.store.list(Some(&files_prefix(tenant)));
        while let Some(meta) = list.next().await {
            // For a kept file too: the rest of the listing would only hold the site lock.
            if super::sweep_lease::must_stop() {
                return Ok(report);
            }
            let meta = meta?;
            let Some(hash) = meta
                .location
                .filename()
                .and_then(|n| Hash::from_hex(n).ok())
            else {
                continue;
            };
            if marked.contains(&hash) || !older(&meta, cutoff_ms) {
                report.files_kept += 1;
                if older(&meta, cutoff_ms)
                    && would_delete_files.contains(&hash)
                    && !strictly_kept.contains(&hash)
                {
                    report.would_delete_release_files += 1;
                    report.would_free_release_bytes =
                        report.would_free_release_bytes.saturating_add(meta.size);
                }
                continue;
            }
            match self.store.delete(&meta.location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
            report.files_deleted += 1;
            report.bytes_freed = report.bytes_freed.saturating_add(meta.size);
        }
        Ok(report)
    }

    /// Checks that the site index and every file object of `deployment` exist in object
    /// storage (static or legacy bucket); otherwise refuses with [`version_files_gone`] before
    /// a rollback changes anything (card IMAGE-LIFE, backlog W2S-4).
    pub async fn check_site_present(&self, tenant: TenantId, deployment: Uuid) -> Result<()> {
        let (index, legacy) = match self.read_index(tenant, deployment).await? {
            Some(i) => (i, None),
            None => {
                let found = match &self.legacy {
                    Some(legacy) => read_index_in(legacy, tenant, deployment)
                        .await?
                        .map(|i| (i, legacy.clone())),
                    None => None,
                };
                let (i, legacy) = found.ok_or_else(|| version_files_gone(deployment))?;
                (i, Some(legacy))
            }
        };
        let hashes = index
            .files
            .values()
            .map(IndexEntry::content_hash)
            .collect::<Result<std::collections::HashSet<Hash>>>()?;
        let store = legacy.unwrap_or_else(|| self.store.clone());
        let heads: Vec<_> = hashes
            .iter()
            .map(|hash| object_size(store.clone(), file_key(tenant, hash)))
            .collect();
        let found: Vec<Option<u64>> = futures::stream::iter(heads)
            .buffer_unordered(OBJECT_CONCURRENCY)
            .try_collect()
            .await?;
        if found.iter().any(Option::is_none) {
            return Err(version_files_gone(deployment));
        }
        Ok(())
    }

    /// Writes the index of `to` with the files of the index of `from` (a publish or a rollback
    /// deploys the same files again under a new deployment). The file objects are shared.
    pub async fn copy_site(&self, tenant: TenantId, from: Uuid, to: Uuid) -> Result<SiteIndex> {
        self.copy_site_within(tenant, from, to, None).await
    }

    /// [`StaticSites::copy_site`] with a storage budget: when the new index needs more than
    /// `budget` bytes, nothing is stored and the answer is [`quota_exceeded`]. `None` is no
    /// budget.
    pub async fn copy_site_within(
        &self,
        tenant: TenantId,
        from: Uuid,
        to: Uuid,
        budget: Option<u64>,
    ) -> Result<SiteIndex> {
        // The static bucket; else, for a site an earlier release wrote into the blob bucket and
        // the move has not reached yet, the blob bucket (Kimi k14i6-recheck, 1: a publish or a
        // rollback right after an upgrade).
        let (index, legacy) = match self.read_index(tenant, from).await? {
            Some(i) => (i, None),
            None => {
                let found = match &self.legacy {
                    Some(legacy) => read_index_in(legacy, tenant, from)
                        .await?
                        .map(|i| (i, legacy.clone())),
                    None => None,
                };
                let (i, legacy) = found.ok_or_else(|| version_files_gone(from))?;
                (i, Some(legacy))
            }
        };
        let body = index_bytes(&index)?;
        if let Some(free) = budget
            && body.len() as u64 > free
        {
            return Err(quota_exceeded(body.len() as u64));
        }
        let hashes = index
            .files
            .values()
            .map(IndexEntry::content_hash)
            .collect::<Result<std::collections::HashSet<Hash>>>()?;
        // A site of the blob bucket: its files go into the static bucket first (they count
        // against the quota already, as objects of the blob bucket), so the new index names
        // only files that the static bucket has.
        if let Some(legacy) = &legacy {
            let sizes = index
                .files
                .values()
                .map(|e| Ok((e.content_hash()?, e.size)))
                .collect::<Result<std::collections::HashMap<Hash, u64>>>()?;
            for (hash, size) in &sizes {
                if self
                    .copy_legacy(legacy, &file_key(tenant, hash), *size)
                    .await?
                    .is_none()
                {
                    return Err(version_files_gone(from));
                }
            }
        }
        // Every file is still there (objects are never deleted while an index names them).
        let heads: Vec<_> = hashes
            .iter()
            .map(|hash| object_size(self.store.clone(), file_key(tenant, hash)))
            .collect();
        let found: Vec<Option<u64>> = futures::stream::iter(heads)
            .buffer_unordered(OBJECT_CONCURRENCY)
            .try_collect()
            .await?;
        if found.iter().any(Option::is_none) {
            return Err(version_files_gone(from));
        }
        self.store
            .put(&index_key(tenant, to), PutPayload::from_bytes(body))
            .await?;
        Ok(index)
    }

    /// The index of a deployment of the tenant; `None` when it has none (not deployed yet, not
    /// static, or expired). An index over [`MAX_INDEX_BYTES`] or of another layout version is
    /// an error.
    pub async fn read_index(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<SiteIndex>> {
        read_index_in(&self.store, tenant, deployment).await
    }

    /// Opens a file of a site for streaming. Fails when the object is larger than `max_bytes`
    /// or than the index says (a stored object never changes, so a difference is corruption),
    /// and stops a stream that delivers more than the index says.
    pub async fn open_file(
        &self,
        tenant: TenantId,
        entry: &IndexEntry,
        max_bytes: u64,
    ) -> Result<BoxStream<'static, Result<Bytes>>> {
        if entry.size > max_bytes {
            return Err(Error::Internal(format!(
                "the file is {} bytes, more than {max_bytes}",
                entry.size
            )));
        }
        let key = file_key(tenant, &entry.content_hash()?);
        let r = match self.store.get(&key).await {
            Ok(r) => r,
            Err(object_store::Error::NotFound { .. }) => {
                return Err(Error::not_found("static file"));
            }
            Err(e) => return Err(e.into()),
        };
        if r.meta.size != entry.size {
            return Err(Error::Internal(
                "a static file object does not have the size of its index entry".into(),
            ));
        }
        let limit = entry.size;
        let mut seen = 0u64;
        Ok(r.into_stream()
            .map(move |chunk| {
                let chunk = chunk?;
                seen += chunk.len() as u64;
                if seen > limit {
                    return Err(Error::Internal(
                        "a static file object is longer than its index entry".into(),
                    ));
                }
                Ok(chunk)
            })
            .boxed())
    }

    /// Reads a whole file of a site (at most `max_bytes`).
    pub async fn read_file(
        &self,
        tenant: TenantId,
        entry: &IndexEntry,
        max_bytes: u64,
    ) -> Result<Bytes> {
        let mut s = self.open_file(tenant, entry, max_bytes).await?;
        let mut out = Vec::with_capacity(entry.size as usize);
        while let Some(c) = s.next().await {
            out.extend_from_slice(&c?);
        }
        Ok(Bytes::from(out))
    }

    /// Deletes the indexes of `deployments` by their keys (the purge of an app, backlog
    /// W2S-4). No listing: the cost of a call does not depend on the other objects of the
    /// tenant, and the caller pages through the app's deployment rows. Yields, for each
    /// deployment whose index is gone, its ID and whether the store did not answer `NotFound`
    /// for it, in any order. An index that never existed or went before is gone too. S3 and
    /// the in-memory store answer success for a missing key, so the bool overstates the count
    /// of deleted objects there; it only goes into logs. The deletes go in batches of
    /// [`DELETE_BATCH`] (one bulk request each on S3).
    pub fn delete_indexes(
        &self,
        tenant: TenantId,
        deployments: Vec<Uuid>,
    ) -> BoxStream<'static, Result<(Uuid, bool)>> {
        let paths = deployments
            .into_iter()
            .map(move |id| Ok(index_key(tenant, id)));
        self.store
            .delete_stream(futures::stream::iter(paths).boxed())
            .map(|r| match r {
                Ok(path) => index_id(&path).map(|id| (id, true)),
                Err(object_store::Error::NotFound { path, .. }) => {
                    index_id(&Path::from(path)).map(|id| (id, false))
                }
                Err(e) => Err(e.into()),
            })
            .boxed()
    }

    /// The object store under the sites (the tests wrap it or serve it).
    pub fn object_store(&self) -> Arc<dyn ObjectStore> {
        self.store.clone()
    }

    /// The file of `path` in the site of `deployment` and a link that reads its object for
    /// [`LINK_TTL`] (decision 0008-4). `path` is the request path without its leading `/`
    /// (checked by [`request_path`] again here); it is looked up in the index
    /// ([`SiteIndex::resolve`]) and never becomes part of a key. `Ok(None)`: no index, or no
    /// file for the path. An error when no signer is set ([`StaticSites::links_enabled`]).
    pub async fn link(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        path: &str,
        navigation: bool,
    ) -> Result<Option<(IndexEntry, url::Url)>> {
        let Some(signer) = self.links.get() else {
            return Err(Error::Internal(
                "the static sites have no link signer".into(),
            ));
        };
        let raw = format!("/{path}");
        if request_path(&raw) != Some(path) {
            return Ok(None);
        }
        // The static bucket; else, for a site an earlier release wrote and the move has not
        // reached yet, the blob bucket (its files go before its index, so they are still there).
        let (index, signer) = match self.read_index(tenant, deployment).await? {
            Some(i) => (i, signer),
            None => match (&self.legacy, &self.legacy_links) {
                (Some(legacy), Some(legacy_signer)) => {
                    match read_index_in(legacy, tenant, deployment).await? {
                        Some(i) => (i, legacy_signer),
                        None => return Ok(None),
                    }
                }
                _ => return Ok(None),
            },
        };
        let Some((_, entry)) = index.resolve(path, navigation) else {
            return Ok(None);
        };
        let key = file_key(tenant, &entry.content_hash()?);
        let url = signer
            .signed_url(object_store::signer::Method::GET, &key, LINK_TTL)
            .await?;
        Ok(Some((entry.clone(), url)))
    }

    /// The tenants with static objects in the blob bucket (empty without one).
    pub async fn legacy_tenants(&self) -> Result<Vec<TenantId>> {
        let Some(legacy) = &self.legacy else {
            return Ok(Vec::new());
        };
        let root = Path::from(ROOT_PREFIX);
        let r = legacy.list_with_delimiter(Some(&root)).await?;
        Ok(r.common_prefixes
            .iter()
            .filter_map(|p| p.filename())
            .filter_map(|n| n.parse::<Uuid>().ok())
            .map(TenantId)
            .collect())
    }

    /// Copies one object from the blob bucket into the static bucket unless the static bucket
    /// has it with `size` bytes. `Ok(None)`: the blob bucket does not have it with that size.
    /// `Ok(Some(true))`: copied.
    async fn copy_legacy(
        &self,
        legacy: &Arc<dyn ObjectStore>,
        key: &Path,
        size: u64,
    ) -> Result<Option<bool>> {
        if object_size(self.store.clone(), key.clone()).await? == Some(size) {
            return Ok(Some(false));
        }
        let r = match legacy.get(key).await {
            Ok(r) => r,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if r.meta.size != size {
            return Ok(None);
        }
        let body = r.bytes().await?;
        if body.len() as u64 != size {
            return Ok(None);
        }
        self.store.put(key, PutPayload::from_bytes(body)).await?;
        Ok(Some(true))
    }

    /// Moves the static objects of `tenant` from the blob bucket into the static bucket (see
    /// the module docs; the caller holds the tenant's site lock shared). Each index goes only
    /// after every file it names is in the static bucket, so a reader that finds an index
    /// finds its files. File objects that no index names are copied too (the collection of
    /// the static bucket decides about them). With `delete`, the moved indexes and every file
    /// object that the static bucket has with the same size are deleted from the blob bucket;
    /// pass it only when no server of an earlier release can still write there. Objects whose
    /// names do not follow the layout stay.
    pub async fn migrate_legacy(&self, tenant: TenantId, delete: bool) -> Result<LegacyReport> {
        let mut report = LegacyReport::default();
        let Some(legacy) = self.legacy.clone() else {
            return Ok(report);
        };
        // The indexes first, as they are now; an index written later is moved by a later run.
        let mut indexes = Vec::new();
        let mut list = legacy.list(Some(&sites_prefix(tenant)));
        while let Some(meta) = list.next().await {
            let meta = meta?;
            if let Ok(id) = index_id(&meta.location) {
                indexes.push((id, meta));
            }
        }
        drop(list);
        let mut moved = Vec::new();
        // The files of an index that stays because one of its files is missing: they stay with it.
        let mut stay = std::collections::HashSet::new();
        for (id, meta) in indexes {
            if meta.size > MAX_INDEX_BYTES {
                report.skipped += 1;
                continue;
            }
            let body = match legacy.get(&meta.location).await {
                Ok(r) => r.bytes().await?,
                Err(object_store::Error::NotFound { .. }) => continue,
                Err(e) => return Err(e.into()),
            };
            let index = match serde_json::from_slice::<SiteIndex>(&body) {
                Ok(i) if i.v == LAYOUT_VERSION => i,
                _ => {
                    tracing::warn!(%tenant, deployment = %id,
                        "a site index in the blob bucket cannot be read; it stays there");
                    report.skipped += 1;
                    continue;
                }
            };
            let mut contents = std::collections::BTreeMap::new();
            let mut whole = true;
            for e in index.files.values() {
                match e.content_hash() {
                    Ok(h) => {
                        contents.insert(h.to_hex(), (h, e.size));
                    }
                    Err(_) => whole = false,
                }
            }
            for (hash, size) in contents.values() {
                if !whole {
                    break;
                }
                match self
                    .copy_legacy(&legacy, &file_key(tenant, hash), *size)
                    .await?
                {
                    Some(true) => report.files_copied += 1,
                    Some(false) => {}
                    None => whole = false,
                }
            }
            if !whole {
                tracing::warn!(%tenant, deployment = %id,
                    "a file of a site index in the blob bucket is missing; the index stays there");
                report.skipped += 1;
                stay.extend(contents.into_keys());
                continue;
            }
            let key = index_key(tenant, id);
            if object_size(self.store.clone(), key.clone())
                .await?
                .is_none()
            {
                self.store.put(&key, PutPayload::from_bytes(body)).await?;
            }
            report.indexes += 1;
            moved.push(meta);
        }
        // File objects that no index named.
        let mut files = Vec::new();
        let mut list = legacy.list(Some(&files_prefix(tenant)));
        while let Some(meta) = list.next().await {
            let meta = meta?;
            if meta
                .location
                .filename()
                .and_then(|n| Hash::from_hex(n).ok())
                .is_some()
            {
                files.push(meta);
            }
        }
        drop(list);
        for meta in files {
            // `None`: the static bucket has no copy, so the object stays.
            let Some(copied) = self.copy_legacy(&legacy, &meta.location, meta.size).await? else {
                continue;
            };
            report.files_copied += u64::from(copied);
            if !meta.location.filename().is_some_and(|n| stay.contains(n)) {
                moved.push(meta);
            }
        }
        if !delete {
            report.would_delete = moved.len() as u64;
            report.would_free_bytes = moved.iter().map(|m| m.size).sum();
            return Ok(report);
        }
        // The indexes first (they are the first in the list).
        for meta in moved {
            match legacy.delete(&meta.location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {
                    report.deleted += 1;
                    report.bytes_deleted += meta.size;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(report)
    }

    /// Deletes the index of a deployment (an expired preview). The file objects stay.
    pub async fn delete_index(&self, tenant: TenantId, deployment: Uuid) -> Result<()> {
        match self.store.delete(&index_key(tenant, deployment)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<(String, Bytes)> {
        vec![
            ("index.html".into(), Bytes::from_static(b"<h1>Hi</h1>")),
            (
                "assets/app.js".into(),
                Bytes::from_static(b"console.log(1)"),
            ),
            (
                "docs/index.html".into(),
                Bytes::from_static(b"<h1>Docs</h1>"),
            ),
        ]
    }

    #[test]
    fn keys_follow_layout_v1() {
        let t = TenantId(Uuid::nil());
        let h = Hash::of(b"x");
        assert_eq!(
            file_key(t, &h).as_ref(),
            format!("apps/static/{t}/files/{}", h.to_hex())
        );
        let d = Uuid::now_v7();
        assert_eq!(
            index_key(t, d).as_ref(),
            format!("apps/static/{t}/sites/{d}.json")
        );
    }

    #[tokio::test]
    async fn a_written_site_reads_back_and_resolves() {
        let sites = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let d = Uuid::now_v7();
        let w = sites
            .write_site(t, d, &files(), Some("index.html".into()))
            .await
            .unwrap();
        assert_eq!(w.new_bytes, 11 + 14 + 13);
        let index = sites.read_index(t, d).await.unwrap().unwrap();
        assert_eq!(index, w.index);
        assert_eq!(index.image().unwrap(), w.image);
        let json: serde_json::Value = serde_json::to_value(&index).unwrap();
        assert_eq!(json["v"], 1);
        assert_eq!(
            json["files"]["index.html"]["type"],
            "text/html; charset=utf-8"
        );
        assert_eq!(index.resolve("", false).unwrap().0, "index.html");
        assert_eq!(index.resolve("docs/", false).unwrap().0, "docs/index.html");
        assert_eq!(index.resolve("docs", false).unwrap().0, "docs/index.html");
        assert_eq!(
            index.resolve("assets/app.js", false).unwrap().0,
            "assets/app.js"
        );
        assert!(index.resolve("nope", false).is_none());
        assert_eq!(index.resolve("nope", true).unwrap().0, "index.html");
        let (_, e) = index.resolve("assets/app.js", false).unwrap();
        let body = sites.read_file(t, e, 1024).await.unwrap();
        assert_eq!(&body[..], b"console.log(1)");
        assert!(sites.open_file(t, e, 3).await.is_err());
        // The same files again store nothing new; another tenant shares nothing.
        let again = sites
            .write_site(t, Uuid::now_v7(), &files(), None)
            .await
            .unwrap();
        assert_eq!(again.new_bytes, 0);
        let other = TenantId(Uuid::now_v7());
        assert!(sites.read_index(other, d).await.unwrap().is_none());
        assert!(sites.open_file(other, e, 1024).await.is_err());
        // A copy has the same files under the new deployment.
        let to = Uuid::now_v7();
        let copied = sites.copy_site(t, d, to).await.unwrap();
        assert_eq!(copied.files, index.files);
        sites.delete_index(t, d).await.unwrap();
        assert!(sites.read_index(t, d).await.unwrap().is_none());
        assert!(sites.read_index(t, to).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn bad_paths_are_refused() {
        let sites = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        for bad in ["../x", "/x", "a//b", "a\\b", ""] {
            let f = vec![(bad.to_string(), Bytes::from_static(b"x"))];
            assert!(
                sites.write_site(t, Uuid::now_v7(), &f, None).await.is_err(),
                "{bad:?}"
            );
        }
        let twice = vec![
            ("a".to_string(), Bytes::from_static(b"x")),
            ("a".to_string(), Bytes::from_static(b"y")),
        ];
        assert!(
            sites
                .write_site(t, Uuid::now_v7(), &twice, None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_site_over_its_budget_stores_nothing() {
        let sites = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let d = Uuid::now_v7();
        let need = SiteNeed::of(&files(), None).unwrap();
        assert_eq!(need.contents, site_contents(&files()));
        assert!(need.index_bytes > 0);
        // 38 new file bytes and the index do not fit into one byte less.
        let full = 38 + need.index_bytes;
        assert_eq!(need.total_bytes(), full);
        let err = sites
            .write_site_within(t, d, &files(), None, Some(full - 1))
            .await
            .unwrap_err();
        match &err {
            Error::Api(a) => {
                assert_eq!(a.code, crate::error::ErrorCode::QuotaExceeded);
                // The tenant's free storage is not shown.
                let details = a.details.as_deref().unwrap();
                assert_eq!(details, &serde_json::json!({ "needed_bytes": full }));
                assert!(!a.message.contains("free"), "{}", a.message);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(sites.stored_bytes(t).await.unwrap(), 0);
        assert!(sites.read_index(t, d).await.unwrap().is_none());
        assert_eq!(sites.missing_bytes(t, &need.contents).await.unwrap(), 38);
        // They fit exactly.
        sites
            .write_site_within(t, d, &files(), None, Some(full))
            .await
            .unwrap();
        assert_eq!(sites.stored_bytes(t).await.unwrap(), full);
        // The same files again need no file bytes, but a new index costs its bytes.
        assert!(
            sites
                .write_site_within(
                    t,
                    Uuid::now_v7(),
                    &files(),
                    None,
                    Some(need.index_bytes - 1)
                )
                .await
                .is_err()
        );
        let again = sites
            .write_site_within(t, Uuid::now_v7(), &files(), None, Some(need.index_bytes))
            .await
            .unwrap();
        assert_eq!(again.new_bytes, 0);
        assert_eq!(sites.missing_bytes(t, &need.contents).await.unwrap(), 0);
        // A copy of an index needs the bytes of the index.
        let copy = Uuid::now_v7();
        assert!(
            sites
                .copy_site_within(t, d, copy, Some(need.index_bytes - 1))
                .await
                .is_err()
        );
        assert!(sites.read_index(t, copy).await.unwrap().is_none());
        sites
            .copy_site_within(t, d, copy, Some(need.index_bytes))
            .await
            .unwrap();
        // Stored: the three files and the three indexes; another tenant has nothing.
        assert_eq!(
            sites.stored_bytes(t).await.unwrap(),
            38 + 3 * need.index_bytes
        );
        assert_eq!(
            sites.stored_bytes(TenantId(Uuid::now_v7())).await.unwrap(),
            0
        );
        assert_eq!(sites.tenants().await.unwrap(), vec![t]);
    }

    #[tokio::test]
    async fn the_collection_keeps_what_kept_indexes_name() {
        let sites = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let other = TenantId(Uuid::now_v7());
        let (keep, gone, rowless) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let shared = (
            "index.html".to_string(),
            Bytes::from_static(b"<h1>Shared</h1>"),
        );
        let only_gone = ("gone.js".to_string(), Bytes::from_static(b"gone()"));
        let only_rowless = ("young.js".to_string(), Bytes::from_static(b"young()"));
        sites
            .write_site(t, keep, std::slice::from_ref(&shared), None)
            .await
            .unwrap();
        sites
            .write_site(t, gone, &[shared.clone(), only_gone.clone()], None)
            .await
            .unwrap();
        sites
            .write_site(t, rowless, &[shared.clone(), only_rowless.clone()], None)
            .await
            .unwrap();
        // The same content in another tenant is another object.
        sites
            .write_site(other, gone, std::slice::from_ref(&only_gone), None)
            .await
            .unwrap();
        let fate = move |id: Uuid| {
            if id == keep {
                IndexFate::Keep
            } else if id == gone {
                IndexFate::Delete
            } else {
                IndexFate::DeleteIfOld
            }
        };
        // Within the grace period: the ended index goes, the row-less one and its file stay.
        let none = std::collections::HashSet::new();
        let r = sites
            .collect(t, &fate, &none, crate::now() - time::Duration::hours(1))
            .await
            .unwrap();
        assert_eq!((r.indexes_deleted, r.files_deleted), (1, 0));
        assert!(sites.read_index(t, gone).await.unwrap().is_none());
        assert!(sites.read_index(t, rowless).await.unwrap().is_some());
        let has = |tenant, data: &Bytes| {
            let sites = sites.clone();
            let (h, n) = (Hash::of(data), data.len() as u64);
            async move { sites.has_file(tenant, &h, n).await.unwrap() }
        };
        assert!(has(t, &only_gone.1).await, "young objects stay");
        // A deployment that may still write its site and has no index yet: the indexes are
        // collected, the files wait.
        let writer = std::collections::HashSet::from([Uuid::now_v7()]);
        let r = sites
            .collect(t, &fate, &writer, crate::now())
            .await
            .unwrap();
        assert_eq!((r.indexes_deleted, r.files_deleted), (1, 0), "{r:?}");
        assert_eq!(r.file_sweeps_skipped, 1);
        assert!(sites.read_index(t, rowless).await.unwrap().is_none());
        assert!(has(t, &only_gone.1).await);
        // Once it has an index (or is not in flight), the files only ended indexes named go.
        let r = sites
            .collect(
                t,
                &fate,
                &std::collections::HashSet::from([keep]),
                crate::now(),
            )
            .await
            .unwrap();
        assert_eq!(
            (r.indexes_deleted, r.files_deleted, r.file_sweeps_skipped),
            (0, 2, 0)
        );
        assert!(r.bytes_freed >= 13);
        assert!(has(t, &shared.1).await);
        assert!(!has(t, &only_gone.1).await);
        assert!(!has(t, &only_rowless.1).await);
        assert!(sites.read_index(t, keep).await.unwrap().is_some());
        // The kept site still reads; the other tenant lost nothing.
        let index = sites.read_index(t, keep).await.unwrap().unwrap();
        let (_, e) = index.resolve("", false).unwrap();
        assert_eq!(
            &sites.read_file(t, e, 1024).await.unwrap()[..],
            b"<h1>Shared</h1>"
        );
        assert!(has(other, &only_gone.1).await);
        assert!(sites.read_index(other, gone).await.unwrap().is_some());
    }

    /// A signer that names the key and the time in its link (no real signature).
    #[derive(Debug)]
    struct FakeSigner(&'static str);

    /// The host of the static bucket's links in these tests.
    const STATIC_HOST: &str = "objects.test";

    #[async_trait::async_trait]
    impl Signer for FakeSigner {
        async fn signed_url(
            &self,
            method: object_store::signer::Method,
            path: &Path,
            expires_in: std::time::Duration,
        ) -> object_store::Result<url::Url> {
            Ok(url::Url::parse(&format!(
                "https://{}/{path}?method={method}&ttl={}",
                self.0,
                expires_in.as_secs()
            ))
            .unwrap())
        }
    }

    #[tokio::test]
    async fn links_name_only_the_object_of_an_indexed_file() {
        let sites = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let d = Uuid::now_v7();
        sites
            .write_site(t, d, &files(), Some("index.html".into()))
            .await
            .unwrap();
        // No signer: no link at all (the server without S3 serves no static file).
        assert!(!sites.links_enabled());
        assert!(sites.link(t, d, "index.html", false).await.is_err());
        assert!(sites.clone().set_links(Arc::new(FakeSigner(STATIC_HOST))));
        assert!(sites.links_enabled(), "clones share the signer");
        assert!(
            !sites.set_links(Arc::new(FakeSigner(STATIC_HOST))),
            "set once"
        );
        let (entry, url) = sites
            .link(t, d, "assets/app.js", false)
            .await
            .unwrap()
            .unwrap();
        let hash = Hash::of(b"console.log(1)");
        assert_eq!(entry.hash, hash.to_hex());
        assert_eq!(entry.size, 14);
        assert_eq!(entry.media_type, "text/javascript; charset=utf-8");
        assert_eq!(
            url.as_str(),
            format!(
                "https://objects.test/{}?method=GET&ttl={}",
                file_key(t, &hash),
                LINK_TTL.as_secs()
            )
        );
        // A folder, the root and a navigation resolve through the index.
        let (e, _) = sites.link(t, d, "docs/", false).await.unwrap().unwrap();
        assert_eq!(e.size, 13);
        let (e, _) = sites.link(t, d, "", false).await.unwrap().unwrap();
        assert_eq!(e.size, 11);
        assert!(sites.link(t, d, "nope", false).await.unwrap().is_none());
        assert!(sites.link(t, d, "nope", true).await.unwrap().is_some());
        // A path that the gateway would refuse never reaches the index; another tenant or
        // deployment has no site.
        for bad in [
            "../x",
            "a//b",
            "/index.html",
            "%2e%2e/x",
            "a\\b",
            "./index.html",
        ] {
            assert!(
                sites.link(t, d, bad, true).await.unwrap().is_none(),
                "{bad:?}"
            );
        }
        let other = TenantId(Uuid::now_v7());
        assert!(
            sites
                .link(other, d, "index.html", false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            sites
                .link(t, Uuid::now_v7(), "index.html", false)
                .await
                .unwrap()
                .is_none()
        );
    }

    /// A publish or a rollback of a site that an earlier release wrote into the blob bucket,
    /// before the move reaches it: the files go into the static bucket, then the new index
    /// (Kimi k14i6-recheck, 1).
    #[tokio::test]
    async fn a_legacy_site_copies_before_its_move() {
        let blobs = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let (old, new, lost) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        blobs.write_site(t, old, &files(), None).await.unwrap();
        let gone = vec![("gone.txt".to_string(), Bytes::from_static(b"gone"))];
        blobs.write_site(t, lost, &gone, None).await.unwrap();
        blobs
            .object_store()
            .delete(&file_key(t, &Hash::of(b"gone")))
            .await
            .unwrap();
        let sites = StaticSites::in_memory().with_legacy(blobs.object_store());
        let index = sites.copy_site_within(t, old, new, None).await.unwrap();
        assert_eq!(
            Some(&index),
            blobs.read_index(t, old).await.unwrap().as_ref()
        );
        assert_eq!(sites.read_index(t, new).await.unwrap(), Some(index.clone()));
        assert!(
            sites.read_index(t, old).await.unwrap().is_none(),
            "only the new index"
        );
        for e in index.files.values() {
            assert!(
                sites
                    .has_file(t, &e.content_hash().unwrap(), e.size)
                    .await
                    .unwrap()
            );
        }
        let (_, e) = index.resolve("assets/app.js", false).unwrap();
        assert_eq!(
            &sites.read_file(t, e, 64).await.unwrap()[..],
            b"console.log(1)"
        );
        // The budget still applies, before anything is stored.
        let other = Uuid::now_v7();
        assert!(
            sites
                .copy_site_within(t, old, other, Some(1))
                .await
                .is_err()
        );
        assert!(sites.read_index(t, other).await.unwrap().is_none());
        // A legacy site with a missing file writes no index.
        assert!(sites.copy_site_within(t, lost, other, None).await.is_err());
        assert!(sites.read_index(t, other).await.unwrap().is_none());
        // Without a blob bucket there is nothing to copy from.
        let alone = StaticSites::in_memory();
        assert!(alone.copy_site_within(t, old, other, None).await.is_err());
    }

    /// Card IMAGE-LIFE (backlog I6-3D-3): without the switch the move counts what it would delete;
    /// with it, exactly that goes. An index that lost a file stays, with the files it still has.
    #[tokio::test]
    async fn the_move_counts_what_it_would_delete_and_keeps_an_incomplete_site_whole() {
        let blobs = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let (whole, half) = (Uuid::now_v7(), Uuid::now_v7());
        let one = vec![("a.txt".to_string(), Bytes::from_static(b"moved"))];
        blobs.write_site(t, whole, &one, None).await.unwrap();
        let two = vec![
            ("lost.txt".to_string(), Bytes::from_static(b"lost")),
            ("there.txt".to_string(), Bytes::from_static(b"there")),
        ];
        blobs.write_site(t, half, &two, None).await.unwrap();
        let bucket = blobs.object_store();
        bucket
            .delete(&file_key(t, &Hash::of(b"lost")))
            .await
            .unwrap();
        let bytes = bucket.head(&index_key(t, whole)).await.unwrap().size + 5;
        let sites = StaticSites::in_memory().with_legacy(bucket.clone());
        let r = sites.migrate_legacy(t, false).await.unwrap();
        assert_eq!((r.would_delete, r.would_free_bytes), (2, bytes), "{r:?}");
        assert_eq!((r.deleted, r.bytes_deleted, r.skipped), (0, 0, 1), "{r:?}");
        assert!(blobs.read_index(t, whole).await.unwrap().is_some());
        let r = sites.migrate_legacy(t, true).await.unwrap();
        assert_eq!((r.deleted, r.bytes_deleted), (2, bytes), "{r:?}");
        assert_eq!((r.would_delete, r.would_free_bytes), (0, 0), "{r:?}");
        assert!(blobs.read_index(t, whole).await.unwrap().is_none());
        assert!(blobs.read_index(t, half).await.unwrap().is_some());
        let there = file_key(t, &Hash::of(b"there"));
        assert!(bucket.head(&there).await.is_ok(), "the half site keeps it");
    }

    #[tokio::test]
    async fn legacy_objects_move_into_the_static_bucket() {
        // An earlier release wrote two sites into the blob bucket.
        let blobs = StaticSites::in_memory();
        let t = TenantId(Uuid::now_v7());
        let (a, b, broken) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        blobs.write_site(t, a, &files(), None).await.unwrap();
        let extra = vec![("x.css".to_string(), Bytes::from_static(b"body{}"))];
        blobs.write_site(t, b, &extra, None).await.unwrap();
        // An index whose file is gone stays where it is.
        let lost = vec![("lost.txt".to_string(), Bytes::from_static(b"lost"))];
        blobs.write_site(t, broken, &lost, None).await.unwrap();
        blobs
            .object_store()
            .delete(&file_key(t, &Hash::of(b"lost")))
            .await
            .unwrap();
        // A chunk of the blob store under its own prefix is never touched.
        let chunk = Path::from(format!("{t}/chunks/abc"));
        blobs
            .object_store()
            .put(&chunk, PutPayload::from_static(b"chunk"))
            .await
            .unwrap();
        let sites = StaticSites::in_memory()
            .with_legacy(blobs.object_store())
            .with_links(Arc::new(FakeSigner(STATIC_HOST)));
        assert!(sites.has_legacy());
        assert_eq!(sites.legacy_tenants().await.unwrap(), vec![t]);
        // Before the move, without a signer of the blob bucket: no link for the old site.
        assert!(
            sites
                .link(t, a, "index.html", false)
                .await
                .unwrap()
                .is_none()
        );
        let sites = sites.with_legacy_links(Arc::new(FakeSigner("blobs.test")));
        let (e, url) = sites
            .link(t, a, "index.html", false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(e.size, 11);
        assert_eq!(
            url.host_str(),
            Some("blobs.test"),
            "signed by the blob bucket"
        );
        assert!(
            url.as_str()
                .contains(&file_key(t, &Hash::of(b"<h1>Hi</h1>")).to_string())
        );
        // Before the move the quota counts the blob bucket's objects; after it, the copies.
        let legacy_bytes = blobs.stored_bytes(t).await.unwrap();
        assert!(legacy_bytes > 0);
        assert_eq!(sites.stored_bytes(t).await.unwrap(), legacy_bytes);
        // Without delete: everything readable is copied, nothing leaves the blob bucket. The
        // quota counts the copies and what stayed behind only in the blob bucket (the broken
        // index), each object once.
        let broken_bytes = blobs
            .object_store()
            .head(&index_key(t, broken))
            .await
            .unwrap()
            .size;
        let r = sites.migrate_legacy(t, false).await.unwrap();
        assert_eq!(
            sites.stored_bytes(t).await.unwrap(),
            prefix_bytes(&sites.object_store(), t).await.unwrap() + broken_bytes
        );
        assert_eq!(
            (r.indexes, r.files_copied, r.deleted, r.skipped),
            (2, 4, 0, 1),
            "{r:?}"
        );
        assert_eq!(
            sites.read_index(t, a).await.unwrap(),
            blobs.read_index(t, a).await.unwrap()
        );
        assert!(sites.read_index(t, broken).await.unwrap().is_none());
        let index = sites.read_index(t, b).await.unwrap().unwrap();
        let (_, e) = index.resolve("x.css", false).unwrap();
        assert_eq!(&sites.read_file(t, e, 64).await.unwrap()[..], b"body{}");
        // A copied site links through the static bucket's signer.
        let (_, url) = sites
            .link(t, a, "index.html", false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(url.host_str(), Some("objects.test"));
        // A site that a server of the earlier release writes after the copy counts at once.
        let late = Uuid::now_v7();
        let late_files = vec![("late.js".to_string(), Bytes::from_static(b"late()"))];
        blobs.write_site(t, late, &late_files, None).await.unwrap();
        let late_bytes = blobs.stored_bytes(t).await.unwrap() - legacy_bytes;
        assert_eq!(
            sites.stored_bytes(t).await.unwrap(),
            prefix_bytes(&sites.object_store(), t).await.unwrap() + broken_bytes + late_bytes
        );
        // Again: only the late site is new.
        let r = sites.migrate_legacy(t, false).await.unwrap();
        assert_eq!((r.indexes, r.files_copied, r.deleted), (3, 1, 0), "{r:?}");
        assert_eq!(
            sites.stored_bytes(t).await.unwrap(),
            prefix_bytes(&sites.object_store(), t).await.unwrap() + broken_bytes
        );
        assert!(blobs.read_index(t, a).await.unwrap().is_some());
        // With delete: the moved objects leave the blob bucket; the broken index and the
        // chunk stay.
        let r = sites.migrate_legacy(t, true).await.unwrap();
        assert_eq!((r.indexes, r.deleted, r.skipped), (3, 8, 1), "{r:?}");
        assert!(blobs.read_index(t, a).await.unwrap().is_none());
        assert!(blobs.read_index(t, b).await.unwrap().is_none());
        assert!(blobs.read_index(t, broken).await.unwrap().is_some());
        assert!(blobs.object_store().head(&chunk).await.is_ok());
        assert!(
            blobs
                .object_store()
                .head(&file_key(t, &Hash::of(b"body{}")))
                .await
                .is_err()
        );
        assert!(sites.read_index(t, a).await.unwrap().is_some());
        // Without a blob bucket nothing happens.
        let none = StaticSites::in_memory();
        assert_eq!(
            none.migrate_legacy(t, true).await.unwrap(),
            LegacyReport::default()
        );
        assert!(none.legacy_tenants().await.unwrap().is_empty());
    }

    #[test]
    fn paths_are_decoded_once_and_strictly() {
        for (raw, want) in [
            ("/", "/"),
            ("/pildid/k%C3%B6%c3%b6k.jpg", "/pildid/köök.jpg"),
            ("/Hinnakiri%202027.pdf", "/Hinnakiri 2027.pdf"),
            ("/köök", "/köök"),
            ("/a+b", "/a+b"),
        ] {
            assert_eq!(decode_path(raw).as_deref(), Some(want), "{raw}");
            assert!(request_path(want).is_some(), "{want}");
        }
        for bad in [
            "/%", "/%2", "/%zz", "/%+1", "/a%2Fb", "/a%2fb", "/%C3", "/%FF",
        ] {
            assert_eq!(decode_path(bad), None, "{bad}");
        }
        // Decoded, and then refused by the path check.
        for bad in [
            "/%2e%2E/x",
            "/a%5cb",
            "/a%00",
            "/a%7F",
            "/%252e%252e/x",
            "/100%25",
        ] {
            let path = decode_path(bad).unwrap();
            assert_eq!(request_path(&path), None, "{bad}");
        }
    }

    #[test]
    fn a_name_is_found_however_its_letters_are_composed() {
        let (one, two) = ("ko\u{308}o\u{308}k", "\u{f6}");
        let file = |p: String| (p, Bytes::from_static(b"x"));
        let list = static_files(&[
            file(format!("{one}/index.html")),
            file(format!("{two}.txt")),
            file("o\u{308}.txt".into()),
        ]);
        let index = SiteIndex::of(&StaticImage::new(list), Some("köök/index.html".into()));
        let name = |p: &str| index.resolve(p, false).map(|(k, _)| k.to_string());
        assert_eq!(name("köök/"), Some(format!("{one}/index.html")));
        assert_eq!(name("köök/index.html"), Some(format!("{one}/index.html")));
        // The exact name first.
        assert_eq!(name("\u{f6}.txt").as_deref(), Some("\u{f6}.txt"));
        assert_eq!(name("o\u{308}.txt").as_deref(), Some("o\u{308}.txt"));
        assert_eq!(name("kook/"), None);
        let fallback = index.resolve("tundmatu", true).map(|(k, _)| k.to_string());
        assert_eq!(fallback, Some(format!("{one}/index.html")));
    }

    #[test]
    fn request_paths() {
        assert_eq!(request_path("/"), Some(""));
        assert_eq!(request_path("/a/b.js"), Some("a/b.js"));
        assert_eq!(request_path("/docs/"), Some("docs/"));
        for bad in [
            "",
            "a",
            "//",
            "/a//b",
            "/./a",
            "/a/../b",
            "/..",
            "/%2e%2e/x",
            "/a%2fb",
            "/a\\b",
            "/a\nb",
            "/a\0b",
        ] {
            assert_eq!(request_path(bad), None, "{bad:?}");
        }
    }
}
