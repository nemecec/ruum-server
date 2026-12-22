//! The real client of app images ([`RegistryImages`]) against a stand-in registry: the
//! conformance suite of `ruum_core::runtime::images`, the paging of the catalog and of tag lists,
//! the credential, the checks of what the registry answers, and the cache.

use super::*;
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::images::{ImagesFixture, image_tag, run_images};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const USER: &str = "ruum-sweep";
const PASSWORD: &str = "canary-sweep-password";

/// The state of the stand-in registry.
#[derive(Default)]
struct State {
    /// (repository, digest) -> manifest.
    manifests: BTreeMap<(String, String), Vec<u8>>,
    /// (repository, tag) -> digest.
    tags: BTreeMap<(String, String), String>,
    /// Names the catalog lists without a manifest (a base image, odd names).
    extra_repos: Vec<String>,
    /// Extra tags a list shows that have no manifest (odd names).
    extra_tags: Vec<(String, String)>,
    /// Manifest reads, by reference.
    reads: Vec<String>,
    /// Answers every list page with its first page (a broken registry).
    ignore_last: bool,
    /// A repository that is deleted right before a catalog page that starts after it (its
    /// name is that page's cursor), as a concurrent purge would.
    vanish: Option<String>,
    /// A repository that is gone whenever it is a cursor (an empty catalog page after it, and
    /// its tag list answers 404) but is back in every listing (Kimi review of SWEEP-FIX, 2).
    flap: Option<String>,
    /// The catalog answers `400 NAME_UNKNOWN` (as a proxy might; Kimi review of SWEEP-FIX,
    /// round 3, finding 2).
    catalog_unknown: bool,
    /// A repository whose tag list answers `400 NAME_UNKNOWN` to a page after the first, this
    /// many times (Kimi review of SWEEP-FIX, round 3, finding 1).
    unknown_later: Option<(String, usize)>,
}

/// zot's answer for a repository it does not have.
fn name_unknown_answer(repo: &str) -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(serde_json::json!({
        "errors": [{ "code": "NAME_UNKNOWN",
                     "message": "repository name not known to registry",
                     "detail": { "name": repo } }]
    }))
}

#[derive(Clone, Default)]
struct Fake(Arc<std::sync::Mutex<State>>);

/// A page of `names` and whether more follow (zot then sends a `Link` header).
fn page(names: Vec<String>, q: &HashMap<String, String>, ignore_last: bool) -> (Vec<String>, bool) {
    let n: usize = q
        .get("n")
        .and_then(|n| n.parse().ok())
        .unwrap_or(usize::MAX);
    let start = match q.get("last") {
        // As zot: after the name `last`; a name it does not know gives an empty page.
        Some(l) if !ignore_last => match names.iter().position(|x| x == l) {
            Some(i) => i + 1,
            None => names.len(),
        },
        _ => 0,
    };
    // As zot v2.1.20 (measured, card SWEEP-FIX): a full page says more follow, also when it is
    // the last one.
    let more = start.saturating_add(n) <= names.len() && start < names.len();
    (names.into_iter().skip(start).take(n).collect(), more)
}

/// The answer of a list page, with a `Link` header when more follow.
fn listed(body: serde_json::Value, more: bool) -> ResponseTemplate {
    let r = ResponseTemplate::new(200).set_body_json(body);
    if more {
        r.insert_header("Link", "</v2/next>; rel=\"next\"")
    } else {
        r
    }
}

impl Respond for Fake {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        use base64::Engine;
        let want = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))
        );
        let auth = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != want {
            return ResponseTemplate::new(401);
        }
        let mut st = self.0.lock().unwrap();
        let q: HashMap<String, String> = req.url.query_pairs().into_owned().collect();
        let path = req.url.path().to_owned();
        let method = req.method.as_str().to_owned();
        if path == "/v2/_catalog" && method == "GET" {
            if st.catalog_unknown {
                return name_unknown_answer("_catalog");
            }
            if let (Some(v), Some(l)) = (st.vanish.clone(), q.get("last"))
                && &v == l
            {
                st.vanish = None;
                st.manifests.retain(|(r, _), _| r != &v);
                st.tags.retain(|(r, _), _| r != &v);
            }
            if st.flap.is_some() && st.flap.as_ref() == q.get("last") {
                return listed(serde_json::json!({ "repositories": [] }), false);
            }
            let mut names: Vec<String> = st.manifests.keys().map(|(r, _)| r.clone()).collect();
            names.extend(st.extra_repos.iter().cloned());
            names.sort();
            names.dedup();
            let (p, more) = page(names, &q, st.ignore_last);
            return listed(serde_json::json!({ "repositories": p }), more);
        }
        let Some(rest) = path.strip_prefix("/v2/") else {
            return ResponseTemplate::new(404);
        };
        if let Some(repo) = rest.strip_suffix("/tags/list") {
            if st.flap.as_deref() == Some(repo) {
                return ResponseTemplate::new(404);
            }
            if q.contains_key("last")
                && let Some((r, times)) = st.unknown_later.as_mut()
                && r == repo
                && *times > 0
            {
                *times -= 1;
                return name_unknown_answer(repo);
            }
            let mut tags: Vec<String> = st
                .tags
                .keys()
                .filter(|(r, _)| r == repo)
                .map(|(_, t)| t.clone())
                .collect();
            tags.extend(
                st.extra_tags
                    .iter()
                    .filter(|(r, _)| r == repo)
                    .map(|(_, t)| t.clone()),
            );
            if tags.is_empty() && !st.manifests.keys().any(|(r, _)| r == repo) {
                return ResponseTemplate::new(404);
            }
            tags.sort();
            let (p, more) = page(tags, &q, st.ignore_last);
            return listed(serde_json::json!({ "name": repo, "tags": p }), more);
        }
        let Some((repo, reference)) = rest.split_once("/manifests/") else {
            return ResponseTemplate::new(404);
        };
        let (repo, reference) = (repo.to_owned(), reference.to_owned());
        match method.as_str() {
            "GET" => {
                st.reads.push(reference.clone());
                let digest = if reference.starts_with("sha256:") {
                    reference.clone()
                } else {
                    match st.tags.get(&(repo.clone(), reference.clone())) {
                        Some(d) => d.clone(),
                        None => return ResponseTemplate::new(404),
                    }
                };
                match st.manifests.get(&(repo, digest)) {
                    Some(m) => ResponseTemplate::new(200).set_body_bytes(m.clone()),
                    None => ResponseTemplate::new(404),
                }
            }
            "DELETE" => {
                // As zot: a repository it does not have is a 400 NAME_UNKNOWN (card SWEEP-FIX).
                if !st.manifests.keys().any(|(r, _)| r == &repo) {
                    return name_unknown_answer(&repo);
                }
                if st
                    .manifests
                    .remove(&(repo.clone(), reference.clone()))
                    .is_none()
                {
                    return ResponseTemplate::new(404);
                }
                st.tags.retain(|(r, _), d| !(r == &repo && d == &reference));
                ResponseTemplate::new(202)
            }
            _ => ResponseTemplate::new(405),
        }
    }
}

impl Fake {
    /// Stores a manifest of one config and one layer (`payload` makes it unique) under `tag`.
    fn put(&self, repo: &str, tag: Option<&str>, payload: &[u8]) -> OciDigest {
        let layer = OciDigest::of(payload);
        let config = OciDigest::of(b"config");
        let m = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": OCI_MANIFEST,
            "config": { "mediaType": "application/vnd.oci.image.config.v1+json",
                        "digest": config.as_str(), "size": 6 },
            "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                         "digest": layer.as_str(), "size": 100 + payload.len() }],
        });
        let body = serde_json::to_vec(&m).unwrap();
        let digest = OciDigest::of(&body);
        let mut st = self.0.lock().unwrap();
        st.manifests
            .insert((repo.to_owned(), digest.to_string()), body);
        if let Some(t) = tag {
            st.tags
                .insert((repo.to_owned(), t.to_owned()), digest.to_string());
        }
        digest
    }
}

async fn serve(fake: &Fake) -> MockServer {
    let s = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(fake.clone())
        .mount(&s)
        .await;
    s
}

fn client(s: &MockServer) -> RegistryImages {
    RegistryImages::new(&s.uri(), USER, SecretValue::new(PASSWORD.to_owned())).expect("client")
}

struct Fixture {
    fake: Fake,
    client: RegistryImages,
}

#[async_trait]
impl ImagesFixture for Fixture {
    fn registry(&self) -> &dyn ImageRegistry {
        &self.client
    }

    async fn push(&self, repo: ImageRepo, deployment: Uuid, payload: &[u8]) -> OciDigest {
        self.fake
            .put(&repo.name(), Some(&image_tag(deployment)), payload)
    }
}

#[tokio::test]
async fn the_registry_client_passes_the_images_suite() {
    let fake = Fake::default();
    fake.0.lock().unwrap().extra_repos = vec!["ruum-base/node22".into(), "ruum/odd".into()];
    let s = serve(&fake).await;
    // A small page, so the suite pages through the catalog and the tag lists.
    let client = client(&s).with_page(2);
    run_images(&Fixture { fake, client }).await;
}

/// The check of the sweep (card SWEEP-FIX) through the client, against the stand-in registry
/// (which answers a delete in a repository it does not have as zot does).
#[tokio::test]
async fn the_registry_client_passes_the_sweep_check() {
    let fake = Fake::default();
    let s = serve(&fake).await;
    let client = client(&s);
    ruum_core::apps::image_gc::run_image_sweep_check(&Fixture { fake, client }).await;
}

fn repo() -> ImageRepo {
    ImageRepo {
        tenant: TenantId(Uuid::now_v7()),
        app: NodeId(Uuid::now_v7()),
    }
}

#[tokio::test]
async fn the_catalog_pages_and_keeps_only_app_repositories() {
    let fake = Fake::default();
    let repos: Vec<ImageRepo> = (0..7).map(|_| repo()).collect();
    for (i, r) in repos.iter().enumerate() {
        fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), &[i as u8]);
    }
    fake.0.lock().unwrap().extra_repos = vec![
        "ruum-base/node22".into(),
        format!("ruum/{}", Uuid::now_v7()),
        format!("ruum/{}/{}/x", Uuid::now_v7(), Uuid::now_v7()),
    ];
    let s = serve(&fake).await;
    let mut got = client(&s).with_page(3).repositories().await.unwrap();
    got.sort();
    let mut want = repos.clone();
    want.sort();
    assert_eq!(got, want);
}

#[tokio::test]
async fn a_registry_that_repeats_a_page_is_an_error() {
    let fake = Fake::default();
    for i in 0..4u8 {
        fake.put(&repo().name(), None, &[i]);
    }
    fake.0.lock().unwrap().ignore_last = true;
    let s = serve(&fake).await;
    // The second page is the first again: an error, never a part of the list.
    assert!(matches!(
        client(&s).with_page(2).repositories().await,
        Err(RuntimeError::Unavailable { .. })
    ));
}

#[tokio::test]
async fn a_cursor_that_went_away_starts_the_listing_again() {
    let fake = Fake::default();
    let mut repos: Vec<ImageRepo> = (0..5).map(|_| repo()).collect();
    for (i, r) in repos.iter().enumerate() {
        fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), &[i as u8]);
    }
    repos.sort();
    // The second page starts after the second name, which a purge deletes meanwhile: zot
    // answers an empty page (it needs `last` to exist).
    fake.0.lock().unwrap().vanish = Some(repos[1].name());
    let s = serve(&fake).await;
    let mut got = client(&s).with_page(2).repositories().await.unwrap();
    got.sort();
    repos.remove(1);
    assert_eq!(got, repos, "the whole list but the deleted one");
}

/// Kimi review of SWEEP-FIX, 2: a cursor that is gone at every read (and back in every listing)
/// never makes a part of the list look whole: the listing fails.
#[tokio::test]
async fn a_cursor_that_is_gone_at_every_read_is_an_error() {
    let fake = Fake::default();
    let mut repos: Vec<ImageRepo> = (0..5).map(|_| repo()).collect();
    for (i, r) in repos.iter().enumerate() {
        fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), &[i as u8]);
    }
    repos.sort();
    fake.0.lock().unwrap().flap = Some(repos[1].name());
    let s = serve(&fake).await;
    assert!(client(&s).with_page(2).repositories().await.is_err());
    // A page size that never makes it a cursor: the whole list.
    assert_eq!(client(&s).repositories().await.unwrap().len(), 5);
}

/// Kimi review of SWEEP-FIX, round 3, finding 1: a tag list whose later page says the
/// repository is unknown is never taken as whole. The listing starts again; a repository that
/// stays unknown after the first page at every read is an error, never a part of its tags.
#[tokio::test]
async fn a_later_page_of_an_unknown_repository_is_no_whole_list() {
    let fake = Fake::default();
    let r = repo();
    for i in 0..5u8 {
        fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), &[i]);
    }
    let s = serve(&fake).await;
    // Once: the listing starts again and reads every tag.
    fake.0.lock().unwrap().unknown_later = Some((r.name(), 1));
    assert_eq!(client(&s).with_page(2).tagged(r).await.unwrap().len(), 5);
    // Always: an error.
    fake.0.lock().unwrap().unknown_later = Some((r.name(), usize::MAX));
    assert!(matches!(
        client(&s).with_page(2).tagged(r).await,
        Err(RuntimeError::Unavailable { .. })
    ));
    // A repository that is unknown from its first page has no images.
    assert!(
        client(&s)
            .with_page(2)
            .tagged(repo())
            .await
            .unwrap()
            .is_empty()
    );
}

/// Kimi review of SWEEP-FIX, round 3, finding 2: only a repository can be unknown. A catalog
/// that answers `NAME_UNKNOWN` (or `404`) is an error, never an empty registry (which would make
/// the erasure of a deleted tenant a silent no-op and the quota measure 0).
#[tokio::test]
async fn a_catalog_that_is_not_there_is_an_error() {
    let fake = Fake::default();
    fake.put(&repo().name(), None, b"x");
    fake.0.lock().unwrap().catalog_unknown = true;
    let s = serve(&fake).await;
    assert!(matches!(
        client(&s).repositories().await,
        Err(RuntimeError::Unavailable { .. })
    ));
    let s = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(404))
        .mount(&s)
        .await;
    assert!(client(&s).repositories().await.is_err());
}

#[test]
fn only_oci_repository_names_reach_a_url() {
    for ok in ["ruum/a/b", "ruum-base/node22", "a.b_c__d---e/f", "x"] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in [
        "",
        "/a",
        "a/",
        "a//b",
        "../x",
        "ruum/../x",
        "a/./b",
        "A",
        "a_",
        "-a",
        "a___b",
        "a b",
        "a?b",
        "a%2fb",
        ".",
        "..",
    ] {
        assert!(!valid_name(bad), "{bad}");
    }
    assert!(!valid_name(&"a".repeat(256)));
}

#[tokio::test]
async fn a_list_that_ends_on_a_full_page_is_whole() {
    let fake = Fake::default();
    let r = repo();
    for i in 0..4u8 {
        fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), &[i]);
    }
    let s = serve(&fake).await;
    assert_eq!(client(&s).with_page(2).tagged(r).await.unwrap().len(), 4);
    assert_eq!(client(&s).with_page(4).tagged(r).await.unwrap().len(), 4);
}

#[tokio::test]
async fn a_wrong_credential_is_an_error_and_no_image_is_assumed_gone() {
    let fake = Fake::default();
    let r = repo();
    let d = fake.put(&r.name(), Some("t"), b"x");
    let s = serve(&fake).await;
    let wrong = RegistryImages::new(&s.uri(), USER, SecretValue::new("wrong".to_owned())).unwrap();
    assert!(matches!(
        wrong.repositories().await,
        Err(RuntimeError::Unavailable { .. })
    ));
    assert!(wrong.tagged(r).await.is_err());
    assert!(wrong.image(r, &d).await.is_err());
    assert!(wrong.delete(r, &d).await.is_err());
    assert!(
        client(&s).image(r, &d).await.unwrap().is_some(),
        "nothing was deleted"
    );
}

#[tokio::test]
async fn odd_tags_are_skipped_and_a_manifest_must_match_its_digest() {
    let fake = Fake::default();
    let r = repo();
    let t = image_tag(Uuid::now_v7());
    let good = fake.put(&r.name(), Some(&t), b"good");
    fake.0.lock().unwrap().extra_tags = vec![
        (r.name(), "../../_catalog".into()),
        (r.name(), "-x".into()),
        (r.name(), "a%2fb".into()),
    ];
    let s = serve(&fake).await;
    let c = client(&s);
    let listed = c.tagged(r).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].digest, good);
    assert_eq!(listed[0].tag.as_deref(), Some(t.as_str()));
    assert_eq!(listed[0].deployment().map(image_tag), Some(t.clone()));
    // Config (6) and layer (104), each once, and the manifest itself.
    let bytes = ruum_core::runtime::images::repo_bytes(&listed);
    assert_eq!(bytes, 6 + 104 + listed[0].manifest_size);
    let reads = fake.0.lock().unwrap().reads.clone();
    assert_eq!(reads, vec![t.clone()], "no odd tag reached a URL");
    // A manifest stored under a digest it does not have is refused.
    let wrong = OciDigest::of(b"another body");
    {
        let mut st = fake.0.lock().unwrap();
        let body = st
            .manifests
            .get(&(r.name(), good.to_string()))
            .unwrap()
            .clone();
        st.manifests.insert((r.name(), wrong.to_string()), body);
    }
    assert!(c.image(r, &wrong).await.is_err());
}

#[tokio::test]
async fn manifests_are_read_once_and_a_delete_forgets_them() {
    let fake = Fake::default();
    let r = repo();
    let d = fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), b"one");
    fake.put(&r.name(), Some(&image_tag(Uuid::now_v7())), b"two");
    let s = serve(&fake).await;
    let c = client(&s);
    assert_eq!(c.tagged(r).await.unwrap().len(), 2);
    assert_eq!(c.tagged(r).await.unwrap().len(), 2);
    assert_eq!(
        fake.0.lock().unwrap().reads.len(),
        2,
        "each manifest read once"
    );
    assert!(c.delete(r, &d).await.unwrap());
    assert_eq!(c.tagged(r).await.unwrap().len(), 1);
    assert!(
        c.image(r, &d).await.unwrap().is_none(),
        "a deleted image is not served from the cache"
    );
}

/// A tag that was deleted and pushed again names its new image, also where a server cached the
/// old one (Kimi's review of APP-HEAL).
#[tokio::test]
async fn a_tag_that_came_back_names_its_new_image() {
    let fake = Fake::default();
    let r = repo();
    let release = Uuid::now_v7();
    let tag = image_tag(release);
    let lost = fake.put(&r.name(), Some(&tag), b"first build");
    let s = serve(&fake).await;
    let (here, elsewhere) = (client(&s), client(&s));
    // This server has the tag in its cache.
    assert_eq!(here.tagged(r).await.unwrap()[0].digest, lost);
    // Another server deletes the image, and a rebuild pushes another one under the same tag.
    assert!(elsewhere.delete(r, &lost).await.unwrap());
    assert!(here.tagged_by(r, release).await.unwrap().is_none());
    assert!(here.tagged(r).await.unwrap().is_empty());
    let first = fake.put(&r.name(), Some(&tag), b"second build");
    assert_eq!(here.tagged(r).await.unwrap()[0].digest, first);
    assert!(elsewhere.delete(r, &first).await.unwrap());
    let rebuilt = fake.put(&r.name(), Some(&tag), b"third build");
    // Never the cached one, and one request, not a listing.
    fake.0.lock().unwrap().reads.clear();
    let got = here.tagged_by(r, release).await.unwrap().expect("the tag");
    assert_eq!((got.digest, got.tag), (rebuilt.clone(), Some(tag.clone())));
    assert_eq!(fake.0.lock().unwrap().reads, vec![tag.clone()]);
    assert_eq!(here.tagged(r).await.unwrap()[0].digest, rebuilt);
    // A digest that is gone takes the cached tag that named it with it.
    assert!(elsewhere.delete(r, &rebuilt).await.unwrap());
    let last = fake.put(&r.name(), Some(&tag), b"fourth build");
    assert!(!here.contains(r, &rebuilt).await.unwrap());
    assert_eq!(here.tagged(r).await.unwrap()[0].digest, last);
}

/// The last check before a release asks the registry, not the cache: an image that another
/// server deleted is gone also where this server read it before (Kimi re-check 3 of REG-CAP).
#[tokio::test]
async fn contains_asks_the_registry_and_not_the_cache() {
    let fake = Fake::default();
    let r = repo();
    let d = fake.put(&r.name(), None, b"one");
    let s = serve(&fake).await;
    let (a, b) = (client(&s), client(&s));
    assert!(
        a.image(r, &d).await.unwrap().is_some(),
        "a caches the manifest"
    );
    assert!(a.contains(r, &d).await.unwrap());
    assert!(b.delete(r, &d).await.unwrap(), "another server deletes it");
    assert!(!a.contains(r, &d).await.unwrap(), "the registry is asked");
    assert!(
        a.image(r, &d).await.unwrap().is_none(),
        "and the cache forgets it"
    );
}

/// Card SWEEP-FIX: zot answers a `DELETE` in a repository it does not have with `400
/// NAME_UNKNOWN`. That is "not there"; any other `400` is still an error (nothing is assumed
/// gone).
#[tokio::test]
async fn an_unknown_repository_is_not_there_and_another_bad_request_is_an_error() {
    let fake = Fake::default();
    let s = serve(&fake).await;
    let c = client(&s);
    let d = OciDigest::of(b"recorded");
    assert!(
        !c.delete(repo(), &d).await.unwrap(),
        "NAME_UNKNOWN is not there"
    );
    assert!(!c.contains(repo(), &d).await.unwrap());

    let s = MockServer::start().await;
    for (code, body) in [
        (
            "UNSUPPORTED",
            serde_json::json!({ "errors": [{ "code": "UNSUPPORTED" }] }),
        ),
        (
            "mixed",
            serde_json::json!({ "errors": [{ "code": "NAME_UNKNOWN" }, { "code": "DENIED" }] }),
        ),
        ("empty", serde_json::json!({ "errors": [] })),
        ("no body", serde_json::Value::Null),
    ] {
        s.reset().await;
        let t = if body.is_null() {
            ResponseTemplate::new(400)
        } else {
            ResponseTemplate::new(400).set_body_json(body)
        };
        Mock::given(wiremock::matchers::any())
            .respond_with(t)
            .mount(&s)
            .await;
        let c = client(&s);
        assert!(c.delete(repo(), &d).await.is_err(), "delete, {code}");
        assert!(c.contains(repo(), &d).await.is_err(), "contains, {code}");
    }
}

#[test]
fn only_name_unknown_errors_mean_absent() {
    assert!(name_unknown(
        br#"{"errors":[{"code":"NAME_UNKNOWN","message":"m","detail":{}}]}"#
    ));
    assert!(!name_unknown(
        br#"{"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#
    ));
    assert!(!name_unknown(br#"{"errors":[]}"#));
    assert!(!name_unknown(b"NAME_UNKNOWN"));
    assert!(!name_unknown(b""));
}

#[tokio::test]
async fn a_large_answer_is_refused() {
    let s = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b' '; MAX_LIST_BYTES + 1]))
        .mount(&s)
        .await;
    assert!(client(&s).repositories().await.is_err());
}

#[test]
fn the_registry_url_has_no_path_and_no_user() {
    let pw = || SecretValue::new("p".to_owned());
    for bad in [
        "ftp://r:5000",
        "http://r:5000/v2",
        "http://u:p@r:5000",
        "http://r:5000?x=1",
        "r:5000",
    ] {
        assert!(RegistryImages::new(bad, USER, pw()).is_err(), "{bad}");
    }
    assert!(RegistryImages::new("http://r:5000/", USER, pw()).is_ok());
    assert!(RegistryImages::new("http://r:5000", "", pw()).is_err());
    let c =
        RegistryImages::new("http://r:5000", USER, SecretValue::new(PASSWORD.to_owned())).unwrap();
    assert!(!format!("{c:?}").contains(PASSWORD));
}

/// A push to a real registry as the push user (the e2e test below): a config and a layer blob,
/// then the manifest under `tag`. The status of the manifest PUT.
async fn real_push(
    http: &reqwest::Client,
    url: &str,
    password: &str,
    repo: &str,
    tag: &str,
    payload: &[u8],
) -> (reqwest::StatusCode, OciDigest) {
    let config = format!(
        r#"{{"architecture":"arm64","os":"linux","ruum":"{}"}}"#,
        hex::encode(payload)
    );
    let mut descs = Vec::new();
    for body in [config.as_bytes().to_vec(), payload.to_vec()] {
        let digest = OciDigest::of(&body);
        let r = http
            .post(format!("{url}/v2/{repo}/blobs/uploads/"))
            .basic_auth("ruum-push", Some(password))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202, "upload start");
        let loc = r.headers()["location"].to_str().unwrap().to_owned();
        let loc = if loc.starts_with('/') {
            format!("{url}{loc}")
        } else {
            loc
        };
        let sep = if loc.contains('?') { '&' } else { '?' };
        let r = http
            .put(format!("{loc}{sep}digest={digest}"))
            .basic_auth("ruum-push", Some(password))
            .header("content-type", "application/octet-stream")
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201, "upload end");
        descs.push((digest, body.len()));
    }
    let m = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json",
                    "digest": descs[0].0.as_str(), "size": descs[0].1 },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar",
                     "digest": descs[1].0.as_str(), "size": descs[1].1 }],
    });
    let body = serde_json::to_vec(&m).unwrap();
    let digest = OciDigest::of(&body);
    let r = http
        .put(format!("{url}/v2/{repo}/manifests/{tag}"))
        .basic_auth("ruum-push", Some(password))
        .header("content-type", OCI_MANIFEST)
        .body(body)
        .send()
        .await
        .unwrap();
    (r.status(), digest)
}

struct RealFixture {
    http: reqwest::Client,
    url: String,
    push: String,
    client: RegistryImages,
}

#[async_trait]
impl ImagesFixture for RealFixture {
    fn registry(&self) -> &dyn ImageRegistry {
        &self.client
    }

    async fn push(&self, repo: ImageRepo, deployment: Uuid, payload: &[u8]) -> OciDigest {
        let (status, digest) = real_push(
            &self.http,
            &self.url,
            &self.push,
            &repo.name(),
            &image_tag(deployment),
            payload,
        )
        .await;
        assert_eq!(status, 201, "manifest push");
        digest
    }
}

/// The client, the sweep check (card SWEEP-FIX) and the access rules against a real zot with
/// the staging chart's config (card REG-CAP; `deploy/staging/tests/registry-e2e.sh` starts one
/// and sets the variables). Skipped without
/// `RUUM_IMAGES_E2E_URL`.
#[tokio::test]
async fn a_real_registry_passes_the_images_suite_and_keeps_its_rules() {
    let Ok(url) = std::env::var("RUUM_IMAGES_E2E_URL") else {
        return;
    };
    let push = std::env::var("RUUM_IMAGES_E2E_PUSH_PASSWORD").expect("push password");
    let sweep = std::env::var("RUUM_IMAGES_E2E_SWEEP_PASSWORD").expect("sweep password");
    let http = reqwest::Client::new();
    // Pages of two: zot's paging (its Link header) is part of the test.
    let client = RegistryImages::new(&url, "ruum-sweep", SecretValue::new(sweep.clone()))
        .unwrap()
        .with_page(2);
    let fixture = RealFixture {
        http: http.clone(),
        url: url.clone(),
        push: push.clone(),
        client,
    };
    run_images(&fixture).await;
    // The sweep's plan and deletes on a test repository (card SWEEP-FIX): the unneeded image
    // goes, the needed one stays, a recorded digest of a repository that does not exist is
    // not an error.
    ruum_core::apps::image_gc::run_image_sweep_check(&fixture).await;
    // A base image: the sweep user can neither list, read nor delete it.
    let (status, base) = real_push(&http, &url, &push, "ruum-base/e2e", "v1", b"base").await;
    assert_eq!(status, 201);
    let names = fixture
        .client
        .list(
            "catalog",
            "/v2/_catalog",
            "repositories",
            Cursor::Repository,
        )
        .await;
    assert!(
        !names
            .unwrap()
            .unwrap_or_default()
            .iter()
            .any(|n| n == "ruum-base/e2e"),
        "the sweep user sees a base image"
    );
    let del = |user: &'static str, pw: String, repo: String, d: OciDigest| {
        let http = http.clone();
        let url = url.clone();
        async move {
            http.delete(format!("{url}/v2/{repo}/manifests/{d}"))
                .basic_auth(user, Some(pw))
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(
        del(
            "ruum-sweep",
            sweep.clone(),
            "ruum-base/e2e".into(),
            base.clone()
        )
        .await,
        403,
        "the sweep user deleted a base image"
    );
    // An app image: the push user cannot delete it or move its tag; the sweep user deletes it.
    let r = repo();
    let tag = image_tag(Uuid::now_v7());
    let (status, app) = real_push(&http, &url, &push, &r.name(), &tag, b"app").await;
    assert_eq!(status, 201);
    assert_eq!(
        del("ruum-push", push.clone(), r.name(), app.clone()).await,
        403,
        "the push user deleted an image"
    );
    let (status, _) = real_push(&http, &url, &push, &r.name(), &tag, b"other").await;
    assert!(
        status.is_client_error(),
        "the push user moved a tag: {status}"
    );
    assert_eq!(fixture.client.tagged(r).await.unwrap()[0].digest, app);
    assert!(fixture.client.delete(r, &app).await.unwrap());
    assert!(fixture.client.tagged(r).await.unwrap().is_empty());
    // Without a password nothing is listed.
    let anon = http
        .get(format!("{url}/v2/_catalog"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(anon, 401);
}
