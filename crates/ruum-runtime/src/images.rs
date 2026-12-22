//! The app images of the cluster registry for the platform's sweep (card REG-CAP): the real
//! [`ImageRegistry`] over the OCI distribution API.
//!
//! It talks to one registry (the configured URL; no redirect is followed, no proxy) as a user
//! of its own, which the registry lets read and delete app images (`ruum/**`) and nothing else:
//! no push, no base images (`charts/platform/templates/registry.yaml`). The credential goes as
//! HTTP basic auth (the zot registry's htpasswd) to that registry only.
//!
//! - [`ImageRegistry::repositories`] pages through `/v2/_catalog` and keeps the names of app
//!   repositories ([`ImageRepo::parse`]); other names are skipped.
//! - [`ImageRegistry::tagged`] pages through `/v2/<repo>/tags/list` and reads each tag's
//!   manifest. A tag outside the OCI grammar is skipped (it never reaches a URL).
//! - [`ImageRegistry::image`] reads a manifest by digest and checks the body against it.
//! - [`ImageRegistry::delete`] deletes a manifest by digest (`DELETE` by tag would only untag).
//!
//! A repository that does not exist means "not there", as a missing manifest does: a `404`, or
//! a `400` whose only error code is `NAME_UNKNOWN` (zot answers a `DELETE` in a repository it
//! does not have so; card SWEEP-FIX: every sweep on staging failed on the recorded digest of
//! such a repository). Any other `400` stays an error.
//!
//! Every answer is read under a cap. A manifest is immutable under its digest, and a tag is
//! never moved (the push user may create, not update), so the parsed manifests are cached
//! ([`CACHE_ENTRIES`], cleared when full): a measure of all tenants reads each manifest once.
//! One case makes a cached tag stale: another server deletes the image, and a rebuild of the
//! release pushes a new one under the same tag (card APP-HEAL). So
//! [`ImageRegistry::tagged_by`] always asks the registry, and a digest that the registry no
//! longer has takes the cached tags that named it with it.

use crate::builder::registry::{DOCKER_LIST, DOCKER_MANIFEST, OCI_INDEX, OCI_MANIFEST};
use async_trait::async_trait;
use bytes::Bytes;
use ruum_core::runtime::images::{ImageBlob, ImageRegistry, ImageRepo, StoredImage, image_tag};
use ruum_core::runtime::{OciDigest, RuntimeError, SecretValue};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// The page size of the catalog and of tag lists.
pub const PAGE: usize = 1000;

/// The most pages one listing reads (a million names).
pub const MAX_PAGES: usize = 1000;

/// How often a listing starts again when its cursor went away.
pub const LIST_RESTARTS: usize = 3;

/// The largest list page the client reads.
pub const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;

/// The largest manifest the client reads.
pub const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;

/// The most parsed manifests the client keeps.
pub const CACHE_ENTRIES: usize = 16 * 1024;

fn unavailable(what: &str, e: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Unavailable {
        reason: format!("the registry of app images ({what}): {e}"),
    }
}

/// The most bytes of an error answer the client reads (to find `NAME_UNKNOWN`).
const MAX_ERROR_BYTES: usize = 64 * 1024;

/// Whether an answer says that the repository does not exist: a `404`, or a `400` whose
/// errors are all `NAME_UNKNOWN` (OCI distribution spec error codes; zot answers a `DELETE` of a
/// manifest in a repository it does not have with `400 NAME_UNKNOWN`). The body of a `400` is
/// read under [`MAX_ERROR_BYTES`]; a body that cannot be read or parsed is not "absent".
async fn absent(r: reqwest::Response) -> bool {
    match r.status() {
        reqwest::StatusCode::NOT_FOUND => true,
        reqwest::StatusCode::BAD_REQUEST => {
            let Ok(body) = read_capped(r, MAX_ERROR_BYTES).await else {
                return false;
            };
            name_unknown(&body)
        }
        _ => false,
    }
}

/// Whether an OCI error body (`{"errors": [{"code": ...}, ...]}`) holds at least one error and
/// only `NAME_UNKNOWN` ones.
fn name_unknown(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Item {
        code: String,
    }
    #[derive(serde::Deserialize)]
    struct Errors {
        errors: Vec<Item>,
    }
    serde_json::from_slice::<Errors>(body)
        .is_ok_and(|e| !e.errors.is_empty() && e.errors.iter().all(|i| i.code == "NAME_UNKNOWN"))
}

/// What the cursor of a listing names ([`RegistryImages::list`]).
#[derive(Clone, Copy, Debug)]
enum Cursor {
    /// A repository of the catalog.
    Repository,
    /// A tag of this repository.
    Tag(ImageRepo),
}

/// Whether `name` is a repository name of the OCI grammar
/// (`[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*(/[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*)*`, at most 255
/// bytes): no `..`, no empty part, so it is safe in a URL path.
fn valid_name(name: &str) -> bool {
    fn component(c: &str) -> bool {
        let b = c.as_bytes();
        if b.is_empty() || !b[0].is_ascii_alphanumeric() || !b[b.len() - 1].is_ascii_alphanumeric()
        {
            return false;
        }
        let mut i = 0;
        while i < b.len() {
            let x = b[i];
            if x.is_ascii_lowercase() || x.is_ascii_digit() {
                i += 1;
                continue;
            }
            // A separator: `.`, `_`, `__` or a run of `-`, between alphanumerics.
            let sep = match x {
                b'.' => 1,
                b'_' if b.get(i + 1) == Some(&b'_') => 2,
                b'_' => 1,
                b'-' => b[i..].iter().take_while(|&&y| y == b'-').count(),
                _ => return false,
            };
            i += sep;
            if !b
                .get(i)
                .is_some_and(|y| y.is_ascii_lowercase() || y.is_ascii_digit())
            {
                return false;
            }
        }
        true
    }
    name.len() <= 255 && name.split('/').all(component)
}

/// Whether `tag` is an OCI tag (`[A-Za-z0-9_][A-Za-z0-9._-]{0,127}`).
fn valid_tag(tag: &str) -> bool {
    tag.len() <= 128
        && tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// The app images of one registry (see the module docs).
pub struct RegistryImages {
    http: reqwest::Client,
    origin: reqwest::Url,
    user: String,
    password: SecretValue,
    cache: Mutex<HashMap<(String, String), StoredImage>>,
    /// The page size of lists ([`PAGE`]; smaller in tests).
    page: usize,
}

impl std::fmt::Debug for RegistryImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryImages")
            .field("origin", &self.origin.as_str())
            .field("user", &self.user)
            .field("password", &"<hidden>")
            .finish()
    }
}

impl RegistryImages {
    /// A client of the registry at `registry_url` (`http(s)://host[:port]`, no path) as `user`.
    pub fn new(
        registry_url: &str,
        user: &str,
        password: SecretValue,
    ) -> Result<Self, RuntimeError> {
        let bad = |what: &str| RuntimeError::Internal {
            reason: format!("the registry of app images: {what}"),
        };
        let origin = reqwest::Url::parse(registry_url.trim_end_matches('/'))
            .map_err(|_| bad("the registry URL"))?;
        if !matches!(origin.scheme(), "http" | "https")
            || origin.host_str().is_none()
            || !matches!(origin.path(), "" | "/")
            || origin.query().is_some()
            || !origin.username().is_empty()
            || origin.password().is_some()
        {
            return Err(bad("the registry URL must be http(s)://host[:port]"));
        }
        if user.is_empty() {
            return Err(bad("no user"));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| bad(&e.to_string()))?;
        Ok(Self {
            http,
            origin,
            user: user.to_owned(),
            password,
            cache: Mutex::new(HashMap::new()),
            page: PAGE,
        })
    }

    /// The same client with lists paged by `n` (tests of the paging).
    #[cfg(test)]
    pub(crate) fn with_page(mut self, n: usize) -> Self {
        self.page = n.max(1);
        self
    }

    /// The URL of `path` (which starts with `/v2/`) on the registry, with `query`.
    fn url(&self, path: &str, query: &[(&str, &str)]) -> reqwest::Url {
        let mut u = self.origin.clone();
        u.set_path(path);
        if !query.is_empty() {
            u.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        u
    }

    async fn send(
        &self,
        what: &str,
        b: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, RuntimeError> {
        b.basic_auth(&self.user, Some(self.password.expose()))
            .send()
            .await
            .map_err(|e| unavailable(what, e.without_url()))
    }

    /// One page of a list: the names under `key` (`repositories` or `tags`) and whether the
    /// registry says more follow (a `Link` header with `rel="next"`), or `None` when the
    /// repository does not exist (a `404`, or a `400 NAME_UNKNOWN`: [`absent`]). Only a list of
    /// one repository (`scoped`, its tag list) can be absent: any other answer than success of
    /// the catalog is an error (Kimi review of SWEEP-FIX, round 3, finding 2: a `NAME_UNKNOWN`
    /// catalog read as empty made the erasure of a deleted tenant a silent no-op).
    async fn page(
        &self,
        what: &str,
        path: &str,
        key: &str,
        last: Option<&str>,
        scoped: bool,
    ) -> Result<Option<(Vec<String>, bool)>, RuntimeError> {
        let n = self.page.to_string();
        let mut query = vec![("n", n.as_str())];
        if let Some(l) = last {
            query.push(("last", l));
        }
        let r = self
            .send(what, self.http.get(self.url(path, &query)))
            .await?;
        if !r.status().is_success() {
            let status = r.status();
            if scoped && absent(r).await {
                return Ok(None);
            }
            return Err(unavailable(what, status));
        }
        let more = r
            .headers()
            .get_all(reqwest::header::LINK)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.contains("rel=\"next\""));
        let body = read_capped(r, MAX_LIST_BYTES).await?;
        let v: serde_json::Value =
            serde_json::from_slice(&body).map_err(|_| unavailable(what, "not a list"))?;
        let names = match v.get(key) {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .map(|n| {
                    n.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| unavailable(what, "a name is not a string"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(unavailable(what, "not a list")),
        };
        Ok(Some((names, more)))
    }

    /// Every name of a paged list (`None` when the repository of a tag list does not exist; the
    /// catalog is never `None`). A listing is whole or an error, never a part (Kimi review of
    /// REG-CAP, finding 6): a page that does not move on is an error, a later page whose
    /// repository is gone starts the listing again (Kimi review of SWEEP-FIX, round 3, finding
    /// 1: the names read so far are no whole list; the next first page tells whether the
    /// repository is gone), and
    /// an empty page where the registry said more follow (its cursor was deleted meanwhile:
    /// zot needs `last` to exist) starts the listing again, at most [`LIST_RESTARTS`] times.
    /// zot also says more follow after a full last page (measured on v2.1.20, card SWEEP-FIX),
    /// and then the next page is empty too. So after an empty page the client asks whether the
    /// cursor still exists ([`Cursor`]): if it does, the empty page was the end and the list
    /// is whole; if it does not (or cannot be asked), the listing starts again. (Kimi review
    /// of SWEEP-FIX, 2: a repeated equal listing is no proof.) What remains is a cursor that is
    /// deleted and made again between two requests: a tag is never made again (the push user
    /// cannot update, and a tag names one deployment), and a repository comes back only by a
    /// new push of its app.
    async fn list(
        &self,
        what: &str,
        path: &str,
        key: &str,
        cursor: Cursor,
    ) -> Result<Option<Vec<String>>, RuntimeError> {
        let scoped = matches!(cursor, Cursor::Tag(_));
        'listing: for _ in 0..=LIST_RESTARTS {
            let mut all: Vec<String> = Vec::new();
            let mut last: Option<String> = None;
            let mut said_more = false;
            for _ in 0..MAX_PAGES {
                let Some((page, more)) =
                    self.page(what, path, key, last.as_deref(), scoped).await?
                else {
                    if last.is_none() {
                        // The repository does not exist (its images went with it).
                        return Ok(None);
                    }
                    // It went away after the first page: read again from the start.
                    continue 'listing;
                };
                let Some(next) = page.last().cloned() else {
                    if said_more && !self.cursor_exists(cursor, last.as_deref()).await? {
                        continue 'listing;
                    }
                    return Ok(Some(all));
                };
                if last
                    .as_deref()
                    .is_some_and(|l| page.iter().any(|n| n.as_str() <= l))
                {
                    return Err(unavailable(what, "a page did not move on"));
                }
                let full = page.len() >= self.page;
                all.extend(page);
                if !(more || full) {
                    return Ok(Some(all));
                }
                said_more = more;
                last = Some(next);
            }
            return Err(unavailable(what, "too many pages"));
        }
        Err(unavailable(
            what,
            "the list kept changing while it was read",
        ))
    }

    /// Whether the cursor `last` of a listing still exists: a repository of the catalog (its tag
    /// list answers), or a tag of a repository (its manifest answers). A name outside the OCI
    /// grammar never reaches a URL and counts as gone.
    async fn cursor_exists(
        &self,
        cursor: Cursor,
        last: Option<&str>,
    ) -> Result<bool, RuntimeError> {
        let Some(last) = last else {
            return Ok(false);
        };
        match cursor {
            Cursor::Repository => {
                if !valid_name(last) {
                    return Ok(false);
                }
                let path = format!("/v2/{last}/tags/list");
                Ok(self
                    .page("cursor", &path, "tags", None, true)
                    .await?
                    .is_some())
            }
            Cursor::Tag(repo) => {
                if !valid_tag(last) {
                    return Ok(false);
                }
                Ok(self.manifest(repo, last, Some(last), true).await?.is_some())
            }
        }
    }

    /// The manifest `reference` (a tag or a digest) of `repo`, parsed; `None` when absent.
    /// `fresh` asks the registry also when the cache has it.
    async fn manifest(
        &self,
        repo: ImageRepo,
        reference: &str,
        tag: Option<&str>,
        fresh: bool,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        let name = repo.name();
        let key = (name.clone(), reference.to_owned());
        if !fresh
            && let Some(i) = self
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
        {
            return Ok(Some(i.clone()));
        }
        let accept = format!("{OCI_MANIFEST}, {DOCKER_MANIFEST}, {OCI_INDEX}, {DOCKER_LIST}");
        let url = self.url(&format!("/v2/{name}/manifests/{reference}"), &[]);
        let r = self
            .send(
                "manifest",
                self.http.get(url).header(reqwest::header::ACCEPT, accept),
            )
            .await?;
        if !r.status().is_success() {
            let status = r.status();
            if absent(r).await {
                self.cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|k, i| k != &key && !(k.0 == name && i.digest.as_str() == reference));
                return Ok(None);
            }
            return Err(unavailable("manifest", status));
        }
        let body = read_capped(r, MAX_MANIFEST_BYTES).await?;
        let digest = OciDigest::of(&body);
        if reference.starts_with("sha256:") && digest.as_str() != reference {
            return Err(unavailable("manifest", "the digest does not match"));
        }
        let image = parse_manifest(&body, digest, tag.map(str::to_owned))?;
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, image.clone());
        Ok(Some(image))
    }
}

/// The blobs of a manifest: its config and layers (an index names no blob of its own).
fn parse_manifest(
    body: &Bytes,
    digest: OciDigest,
    tag: Option<String>,
) -> Result<StoredImage, RuntimeError> {
    #[derive(serde::Deserialize)]
    struct Desc {
        digest: String,
        size: u64,
    }
    #[derive(serde::Deserialize)]
    struct Manifest {
        config: Option<Desc>,
        #[serde(default)]
        layers: Vec<Desc>,
    }
    let m: Manifest =
        serde_json::from_slice(body).map_err(|_| unavailable("manifest", "not a manifest"))?;
    let blobs = m
        .config
        .into_iter()
        .chain(m.layers)
        .map(|d| {
            Ok(ImageBlob {
                digest: OciDigest::parse(&d.digest)
                    .map_err(|_| unavailable("manifest", "a blob digest is not sha256"))?,
                size: d.size,
            })
        })
        .collect::<Result<Vec<_>, RuntimeError>>()?;
    Ok(StoredImage {
        digest,
        tag,
        manifest_size: body.len() as u64,
        blobs,
    })
}

async fn read_capped(r: reqwest::Response, cap: usize) -> Result<Bytes, RuntimeError> {
    use futures::StreamExt;
    if r.content_length().is_some_and(|n| n > cap as u64) {
        return Err(unavailable("read", "the answer is too large"));
    }
    let mut out = Vec::new();
    let mut s = r.bytes_stream();
    while let Some(chunk) = s.next().await {
        let chunk = chunk.map_err(|e| unavailable("read", e.without_url()))?;
        if out.len() + chunk.len() > cap {
            return Err(unavailable("read", "the answer is too large"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(out))
}

#[async_trait]
impl ImageRegistry for RegistryImages {
    fn name(&self) -> &str {
        "registry"
    }

    async fn repositories(&self) -> Result<Vec<ImageRepo>, RuntimeError> {
        let names = self
            .list(
                "catalog",
                "/v2/_catalog",
                "repositories",
                Cursor::Repository,
            )
            .await?
            .ok_or_else(|| unavailable("catalog", "no catalog"))?;
        Ok(names.iter().filter_map(|n| ImageRepo::parse(n)).collect())
    }

    async fn tagged(&self, repo: ImageRepo) -> Result<Vec<StoredImage>, RuntimeError> {
        let path = format!("/v2/{}/tags/list", repo.name());
        let Some(tags) = self.list("tags", &path, "tags", Cursor::Tag(repo)).await? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for tag in tags.iter().filter(|t| valid_tag(t)) {
            // A tag deleted between the list and the read is skipped.
            if let Some(i) = self.manifest(repo, tag, Some(tag), false).await? {
                out.push(i);
            }
        }
        Ok(out)
    }

    async fn tagged_by(
        &self,
        repo: ImageRepo,
        deployment: uuid::Uuid,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        let tag = image_tag(deployment);
        self.manifest(repo, &tag, Some(&tag), true).await
    }

    async fn image(
        &self,
        repo: ImageRepo,
        digest: &OciDigest,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        self.manifest(repo, digest.as_str(), None, false).await
    }

    async fn contains(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        Ok(self
            .manifest(repo, digest.as_str(), None, true)
            .await?
            .is_some())
    }

    async fn delete(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError> {
        let name = repo.name();
        let url = self.url(&format!("/v2/{name}/manifests/{digest}"), &[]);
        let r = self.send("delete", self.http.delete(url)).await?;
        let found = match r.status() {
            reqwest::StatusCode::ACCEPTED | reqwest::StatusCode::OK => true,
            s => {
                if !absent(r).await {
                    return Err(unavailable("delete", s));
                }
                false
            }
        };
        self.cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(r, _), i| !(r == &name && &i.digest == digest));
        Ok(found)
    }
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
