//! The blob store over `object_store` (Garage on the laptop, Hetzner Object Storage in
//! production). A chunk is the object `<tenant>/<hash-prefix>/<hash>` (section 5.1), where the
//! prefix is the first two hex characters of the hash.

use super::{BlobStore, Hash};
use crate::error::{Error, Result};
use crate::ids::TenantId;
use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use std::sync::Arc;

/// How many `HEAD` requests [`BlobStore::has_chunks`] sends at once.
const HEAD_CONCURRENCY: usize = 16;

/// The object path of a chunk.
pub fn chunk_path(tenant: TenantId, hash: &Hash) -> Path {
    let hex = hash.to_hex();
    Path::from(format!("{tenant}/{}/{hex}", &hex[..2]))
}

/// Chunks in an `object_store` bucket.
#[derive(Clone)]
pub struct ObjectBlobStore {
    store: Arc<dyn ObjectStore>,
}

impl std::fmt::Debug for ObjectBlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ObjectBlobStore({})", self.store)
    }
}

impl ObjectBlobStore {
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Self { store }
    }

    /// An in-process object store (`object_store::memory::InMemory`), for tests.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(object_store::memory::InMemory::new()))
    }

    /// The S3 store of these settings.
    pub fn s3(settings: &S3Settings) -> Result<Self> {
        Ok(Self::new(Arc::new(settings.build()?)))
    }
}

fn not_found_chunk() -> Error {
    Error::not_found("chunk")
}

#[async_trait]
impl BlobStore for ObjectBlobStore {
    async fn put_chunk(&self, tenant: TenantId, hash: Hash, data: Bytes) -> Result<()> {
        // Chunks are content-addressed: writing the same bytes again is harmless, so no
        // conditional put is needed (Garage has no `If-None-Match` on PUT).
        self.store
            .put(&chunk_path(tenant, &hash), PutPayload::from_bytes(data))
            .await?;
        Ok(())
    }

    async fn get_chunk(&self, tenant: TenantId, hash: Hash) -> Result<Bytes> {
        match self.store.get(&chunk_path(tenant, &hash)).await {
            Ok(r) => Ok(r.bytes().await?),
            Err(object_store::Error::NotFound { .. }) => Err(not_found_chunk()),
            Err(e) => Err(e.into()),
        }
    }

    async fn has_chunks(&self, tenant: TenantId, hashes: &[Hash]) -> Result<Vec<bool>> {
        let store = self.store.clone();
        stream::iter(hashes.iter().copied())
            .map(|h| {
                let store = store.clone();
                async move {
                    match store.head(&chunk_path(tenant, &h)).await {
                        Ok(_) => Ok(true),
                        Err(object_store::Error::NotFound { .. }) => Ok(false),
                        Err(e) => Err(Error::from(e)),
                    }
                }
            })
            .buffered(HEAD_CONCURRENCY)
            .try_collect()
            .await
    }

    async fn delete_chunk(&self, tenant: TenantId, hash: Hash) -> Result<()> {
        match self.store.delete(&chunk_path(tenant, &hash)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// The S3 settings of the blob store. `scripts/dev.sh env` sets them for Garage.
#[derive(Clone, Debug)]
pub struct S3Settings {
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// Path-style URLs (`<endpoint>/<bucket>/<key>`), as Garage needs.
    pub force_path_style: bool,
}

impl S3Settings {
    /// Reads `RUUM_S3_*`, falling back to `S3_*` (the names of `scripts/dev.sh env`):
    /// `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `FORCE_PATH_STYLE`.
    /// `None` when no bucket or no keys are set.
    pub fn from_env() -> Option<Self> {
        let var = |name: &str| {
            std::env::var(format!("RUUM_{name}"))
                .ok()
                .or_else(|| std::env::var(name).ok())
                .filter(|v| !v.trim().is_empty())
        };
        Some(Self {
            endpoint: var("S3_ENDPOINT"),
            region: var("S3_REGION").unwrap_or_else(|| "garage".into()),
            bucket: var("S3_BUCKET")?,
            access_key_id: var("S3_ACCESS_KEY_ID")?,
            secret_access_key: var("S3_SECRET_ACCESS_KEY")?,
            force_path_style: var("S3_FORCE_PATH_STYLE")
                .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                .unwrap_or(true),
        })
    }

    /// The bucket of the static app files (decision 0008-4): `RUUM_STATIC_S3_BUCKET`. It has
    /// the endpoint and the key of the blob store, never its bucket.
    pub fn static_bucket_from_env() -> Option<String> {
        std::env::var("RUUM_STATIC_S3_BUCKET")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// The same endpoint and key with another bucket.
    pub fn with_bucket(&self, bucket: &str) -> Self {
        Self {
            bucket: bucket.to_string(),
            ..self.clone()
        }
    }

    /// The endpoint that the `object_store` client gets. Path-style: `RUUM_S3_ENDPOINT` as given
    /// (the client adds `/<bucket>`). Virtual-hosted: the bucket becomes the first label of the
    /// endpoint's host (`https://fsn1.your-objectstorage.com` gives
    /// `https://<bucket>.fsn1.your-objectstorage.com`), because the client uses a virtual-hosted
    /// endpoint as given. `RUUM_S3_ENDPOINT` is always the service endpoint, never a bucket host:
    /// the static bucket (decision 0008-4) shares it. `None` without an endpoint (AWS defaults).
    pub fn client_endpoint(&self) -> Result<Option<String>> {
        let Some(raw) = &self.endpoint else {
            return Ok(None);
        };
        let raw = raw.trim().trim_end_matches('/');
        if self.force_path_style {
            return Ok(Some(raw.to_string()));
        }
        let bad = |why: &str| {
            Error::Internal(format!(
                "S3 settings: {why}; set RUUM_S3_FORCE_PATH_STYLE=true for path-style requests"
            ))
        };
        let mut url = url::Url::parse(raw)
            .map_err(|e| bad(&format!("RUUM_S3_ENDPOINT is not a URL ({e})")))?;
        let host = match url.host() {
            Some(url::Host::Domain(h)) => h.to_string(),
            Some(_) => {
                return Err(bad(
                    "virtual-hosted requests need a host name in RUUM_S3_ENDPOINT, not an IP address",
                ));
            }
            None => return Err(bad("RUUM_S3_ENDPOINT has no host")),
        };
        if url.path() != "/" || url.query().is_some() {
            return Err(bad(
                "with virtual-hosted requests RUUM_S3_ENDPOINT must have no path or query",
            ));
        }
        if !is_dns_label(&self.bucket) {
            return Err(bad(&format!(
                "the bucket {:?} cannot be a host name label (lower-case letters, digits and \
                 hyphens, 3 to 63 characters, no dots)",
                self.bucket
            )));
        }
        url.set_host(Some(&format!("{}.{host}", self.bucket)))
            .map_err(|e| bad(&format!("the bucket host is not valid ({e})")))?;
        Ok(Some(url.as_str().trim_end_matches('/').to_string()))
    }

    /// The base URL of the bucket's objects, for messages: `<endpoint>/<bucket>` (path-style) or
    /// `https://<bucket>.<host>` (virtual-hosted).
    pub fn bucket_url(&self) -> String {
        match self.client_endpoint() {
            Ok(Some(e)) if self.force_path_style => format!("{e}/{}", self.bucket),
            Ok(Some(e)) => e,
            Ok(None) if self.force_path_style => {
                format!("https://s3.{}.amazonaws.com/{}", self.region, self.bucket)
            }
            Ok(None) => format!("https://{}.s3.{}.amazonaws.com", self.bucket, self.region),
            Err(_) => format!(
                "(not valid) {}",
                self.endpoint.as_deref().unwrap_or_default()
            ),
        }
    }

    /// The `object_store` S3 builder of these settings.
    pub fn builder(&self) -> Result<object_store::aws::AmazonS3Builder> {
        let mut b = object_store::aws::AmazonS3Builder::new()
            .with_region(&self.region)
            .with_bucket_name(&self.bucket)
            .with_access_key_id(&self.access_key_id)
            .with_secret_access_key(&self.secret_access_key)
            .with_virtual_hosted_style_request(!self.force_path_style);
        if let Some(e) = self.client_endpoint()? {
            let http = e.starts_with("http://");
            b = b.with_endpoint(e).with_allow_http(http);
        }
        Ok(b)
    }

    /// The `object_store` S3 client. Blob writes, static site writes and the links that the
    /// core signs for the gateway (decision 0008-4) all use its bucket URL.
    pub fn build(&self) -> Result<object_store::aws::AmazonS3> {
        self.builder()?
            .build()
            .map_err(|e| Error::Internal(format!("S3 settings: {e}")))
    }

    /// The start check of a bucket: writes, reads back and deletes one small object under
    /// [`CHECK_PREFIX`], so a wrong endpoint, region, style, bucket or key stops the server at
    /// start, not at the first upload. A `HEAD` alone is not enough: a wrong URL and a missing
    /// object both answer 404. `setting` names the bucket's setting in the error
    /// (`RUUM_S3_BUCKET`, `RUUM_STATIC_S3_BUCKET`).
    pub async fn check_bucket(&self, setting: &str) -> Result<()> {
        let store = self.build()?;
        self.check_store(&store, setting).await
    }

    /// [`S3Settings::check_bucket`] on a store built from these settings.
    pub async fn check_store(&self, store: &dyn ObjectStore, setting: &str) -> Result<()> {
        let r = tokio::time::timeout(CHECK_TIMEOUT, probe(store)).await;
        let why = match r {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("no answer in {} s", CHECK_TIMEOUT.as_secs()),
        };
        Err(Error::Internal(format!(
            "object storage: cannot write and read back an object in {setting}={} at {} \
             ({why}). Check RUUM_S3_ENDPOINT, RUUM_S3_REGION, RUUM_S3_FORCE_PATH_STYLE \
             (now {}), {setting} and the key",
            self.bucket,
            self.bucket_url(),
            self.force_path_style
        )))
    }
}

/// The key prefix of the start check's objects. It is no tenant ID and not `apps/`, so no
/// sweep reads it.
pub const CHECK_PREFIX: &str = ".ruum-start-check";

/// How long the start check of one bucket may take.
const CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Writes, reads back and deletes one object.
async fn probe(store: &dyn ObjectStore) -> std::result::Result<(), String> {
    let key = Path::from(format!("{CHECK_PREFIX}/{}", uuid::Uuid::now_v7()));
    let body = Bytes::from_static(b"ruum start check");
    store
        .put(&key, PutPayload::from_bytes(body.clone()))
        .await
        .map_err(|e| format!("write: {e}"))?;
    let got = match store.get(&key).await {
        Ok(r) => r.bytes().await.map_err(|e| format!("read: {e}"))?,
        Err(e) => return Err(format!("read: {e}")),
    };
    if got != body {
        return Err("read: other bytes than were written".into());
    }
    store
        .delete(&key)
        .await
        .map_err(|e| format!("delete: {e}"))?;
    Ok(())
}

/// The storage check of `ruum-server storage-check` (card S3-EP), after the start check:
/// through the blob store and the static sites of the server, writes one chunk and one static
/// site of a new random tenant, reads both back, reads the static file again through a link
/// that the core signs for the gateway (decision 0008-4, as the gateway reads it: no proxy,
/// 2xx only) and deletes what it wrote, also when a step fails. The lines of the steps that
/// passed; the first failure is the error.
pub async fn storage_check(
    s3: &S3Settings,
    sites: &crate::apps::static_site::StaticSites,
    static_url: &str,
) -> Result<Vec<String>> {
    use crate::apps::static_site::{file_key, index_key};
    let fail = |what: &str| Error::Internal(format!("storage check: {what}"));
    let mut lines = Vec::new();

    let tenant = TenantId::new();
    let data = Bytes::from(format!("ruum storage check {}", uuid::Uuid::now_v7()));
    let hash = Hash::of(&data);
    let blobs = ObjectBlobStore::s3(s3)?;
    let blob = async {
        blobs.put_chunk(tenant, hash, data.clone()).await?;
        let has = blobs.has_chunks(tenant, &[hash]).await?;
        let got = blobs.get_chunk(tenant, hash).await?;
        Ok::<_, Error>((has, got))
    }
    .await;
    let cleanup = blobs.delete_chunk(tenant, hash).await;
    let (has, got) = blob.map_err(|e| fail(&format!("blob chunk in RUUM_S3_BUCKET: {e}")))?;
    if has != [true] {
        return Err(fail("the chunk was written, but HEAD does not find it"));
    }
    if got != data {
        return Err(fail("the chunk read back has other bytes"));
    }
    cleanup.map_err(|e| fail(&format!("delete the test chunk: {e}")))?;
    lines.push(format!(
        "blob chunk: written, found, read back and deleted ({})",
        s3.bucket_url()
    ));

    let deployment = uuid::Uuid::now_v7();
    let page = Bytes::from(format!("<p>ruum storage check {deployment}</p>"));
    let files = vec![("index.html".to_string(), page.clone())];
    let site = async {
        sites.write_site(tenant, deployment, &files, None).await?;
        sites.link(tenant, deployment, "", false).await
    }
    .await;
    let fetched = match &site {
        Ok(Some((_, url))) => Some(fetch_link(url.clone()).await),
        _ => None,
    };
    // Clean up before any verdict: the index and the file of the test tenant.
    let cleanup = delete_objects(
        sites.object_store().as_ref(),
        &[
            index_key(tenant, deployment),
            file_key(tenant, &Hash::of(&page)),
        ],
    )
    .await;
    let site = site.map_err(|e| fail(&format!("static file: {e}")))?;
    if site.is_none() {
        return Err(fail("the static site was written, but has no file for /"));
    }
    let body = match fetched {
        Some(r) => {
            r.map_err(|e| fail(&format!("read the static file through a signed link: {e}")))?
        }
        None => return Err(fail("no signed link")),
    };
    if body != page {
        return Err(fail("the signed link read other bytes"));
    }
    cleanup.map_err(|e| fail(&format!("delete the test site: {e}")))?;
    lines.push(format!(
        "static file: written, read back through a signed link and deleted ({static_url})"
    ));
    Ok(lines)
}

/// The bytes behind a signed link, as the gateway reads them (no proxy, 2xx only).
async fn fetch_link(url: url::Url) -> std::result::Result<Bytes, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let r = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = r.status();
    if !status.is_success() {
        return Err(format!("the link answered {status}"));
    }
    r.bytes().await.map_err(|e| e.to_string())
}

/// Deletes objects (a missing one is no error): the clean-up of `ruum-server storage-check`.
pub async fn delete_objects(store: &dyn ObjectStore, keys: &[Path]) -> Result<()> {
    for k in keys {
        match store.delete(k).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Whether a bucket name can be the first label of a host name (also under TLS: no dots).
fn is_dns_label(s: &str) -> bool {
    (3..=63).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::signer::{Method, Signer};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn settings(endpoint: &str, bucket: &str, path_style: bool) -> S3Settings {
        S3Settings {
            endpoint: Some(endpoint.into()),
            region: "fsn1".into(),
            bucket: bucket.into(),
            access_key_id: "test-key".into(),
            secret_access_key: "test-secret".into(),
            force_path_style: path_style,
        }
    }

    const HETZNER: &str = "https://fsn1.your-objectstorage.com";

    /// The URL of a signed `GET` link (decision 0008-4) without its query.
    async fn link(s: &S3Settings, key: &str) -> String {
        let store = s.build().unwrap();
        let url = store
            .signed_url(Method::GET, &Path::from(key), Duration::from_secs(60))
            .await
            .unwrap();
        assert!(url.query().unwrap_or_default().contains("X-Amz-Signature"));
        let mut u = url.clone();
        u.set_query(None);
        u.to_string()
    }

    /// The 2026-12-01 staging bug: with virtual-hosted requests every object went to
    /// `https://fsn1.your-objectstorage.com/<key>`, without the bucket.
    #[tokio::test]
    async fn virtual_hosted_requests_put_the_bucket_in_the_host() {
        let s = settings(HETZNER, "ruum-blobs", false);
        assert_eq!(
            s.client_endpoint().unwrap().as_deref(),
            Some("https://ruum-blobs.fsn1.your-objectstorage.com")
        );
        assert_eq!(
            s.bucket_url(),
            "https://ruum-blobs.fsn1.your-objectstorage.com"
        );
        assert_eq!(
            link(&s, "t/ab/abcd").await,
            "https://ruum-blobs.fsn1.your-objectstorage.com/t/ab/abcd"
        );
        // The static bucket shares the endpoint and gets its own host.
        let st = s.with_bucket("ruum-static");
        assert_eq!(
            link(&st, "apps/static/t/files/ff").await,
            "https://ruum-static.fsn1.your-objectstorage.com/apps/static/t/files/ff"
        );
        // A trailing slash and a port stay right.
        let s = settings("http://garage.localhost:3900/", "ruum-blobs", false);
        assert_eq!(
            s.client_endpoint().unwrap().as_deref(),
            Some("http://ruum-blobs.garage.localhost:3900")
        );
    }

    #[tokio::test]
    async fn path_style_requests_put_the_bucket_in_the_path() {
        let s = settings(HETZNER, "ruum-blobs", true);
        assert_eq!(s.client_endpoint().unwrap().as_deref(), Some(HETZNER));
        assert_eq!(
            s.bucket_url(),
            "https://fsn1.your-objectstorage.com/ruum-blobs"
        );
        assert_eq!(
            link(&s, "t/ab/abcd").await,
            "https://fsn1.your-objectstorage.com/ruum-blobs/t/ab/abcd"
        );
        let st = s.with_bucket("ruum-static");
        assert_eq!(
            link(&st, "apps/static/t/files/ff").await,
            "https://fsn1.your-objectstorage.com/ruum-static/apps/static/t/files/ff"
        );
        // Garage on the laptop: an IP address, path-style.
        let g = settings("http://127.0.0.1:3900", "ruum-blobs", true);
        assert_eq!(
            link(&g, "t/ab/abcd").await,
            "http://127.0.0.1:3900/ruum-blobs/t/ab/abcd"
        );
    }

    #[test]
    fn virtual_hosted_settings_that_cannot_work_are_refused() {
        for (endpoint, bucket) in [
            ("http://127.0.0.1:3900", "ruum-blobs"),
            ("https://fsn1.your-objectstorage.com/base", "ruum-blobs"),
            (HETZNER, "ruum.blobs"),
            (HETZNER, "Ruum-Blobs"),
            ("not a url", "ruum-blobs"),
        ] {
            let err = settings(endpoint, bucket, false).build().unwrap_err();
            assert!(
                err.to_string().contains("RUUM_S3_FORCE_PATH_STYLE=true"),
                "{endpoint} {bucket}: {err}"
            );
        }
    }

    #[test]
    fn without_an_endpoint_the_aws_defaults_stay() {
        let mut s = settings(HETZNER, "ruum-blobs", false);
        s.endpoint = None;
        assert_eq!(s.client_endpoint().unwrap(), None);
        assert_eq!(s.bucket_url(), "https://ruum-blobs.s3.fsn1.amazonaws.com");
    }

    #[tokio::test]
    async fn the_start_check_writes_reads_and_deletes() {
        let s = settings(HETZNER, "ruum-blobs", false);
        let store = object_store::memory::InMemory::new();
        s.check_store(&store, "RUUM_S3_BUCKET").await.unwrap();
        let left: Vec<_> = store.list(None).collect().await;
        assert!(left.is_empty(), "{left:?}");
    }

    /// A one-request HTTP proxy that answers 404 and returns the request line and `Host`.
    async fn proxy_404() -> (String, tokio::task::JoinHandle<(String, String)>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        let h = tokio::spawn(async move {
            let (mut c, _) = l.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = c.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let _ = c
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
            let text = String::from_utf8_lossy(&buf).to_string();
            let line = text.lines().next().unwrap_or_default().to_string();
            let host = text
                .lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
                        .map(|(_, v)| v.trim().to_string())
                })
                .unwrap_or_default();
            (line, host)
        });
        (addr, h)
    }

    /// The request that a write sends, in both styles (through a proxy, so no name has to
    /// resolve), and the start check's error, which names the settings.
    #[tokio::test]
    async fn the_start_check_names_the_setting_and_writes_to_the_bucket_url() {
        for (path_style, want_line, want_host) in [
            (
                false,
                "PUT http://ruum-static.objects.test/.ruum-start-check/",
                "ruum-static.objects.test",
            ),
            (
                true,
                "PUT http://objects.test/ruum-static/.ruum-start-check/",
                "objects.test",
            ),
        ] {
            let s = settings("http://objects.test", "ruum-static", path_style);
            let (proxy, seen) = proxy_404().await;
            let store = s.builder().unwrap().with_proxy_url(proxy).build().unwrap();
            let err = s
                .check_store(&store, "RUUM_STATIC_S3_BUCKET")
                .await
                .unwrap_err()
                .to_string();
            let (line, host) = seen.await.unwrap();
            assert!(line.starts_with(want_line), "{line}");
            assert_eq!(host, want_host);
            for part in [
                "RUUM_STATIC_S3_BUCKET=ruum-static",
                "RUUM_S3_ENDPOINT",
                "RUUM_S3_FORCE_PATH_STYLE",
                "write:",
            ] {
                assert!(err.contains(part), "{part}: {err}");
            }
            assert!(!err.contains("test-secret"), "{err}");
        }
    }
}
