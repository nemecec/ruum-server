//! WebDAV tests: sign-in, the operations, versions, permissions, scopes and tenant isolation.
//! They run the WebDAV router (the router of the WebDAV host, at `/`) in memory on the fixture world of `ruum-testkit` (two team
//! tenants with every principal), on the real in-memory stores (`Services::in_memory`).

mod support;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use base64::Engine;
use http_body_util::BodyExt;
use ruum_core::Result;
use ruum_core::actor::{Actor, Context, PrincipalKind};
use ruum_core::blobs::{
    ByteRange, Content, ContentClaims, Disposition, Hash, NewUpload, Transfers, Upload,
};
use ruum_core::ids::{NodeId, UploadId, VersionId};
use ruum_core::journal::{EventType, Written};
use ruum_core::nodes::Node;
use ruum_core::versions::Version;
use ruum_testkit::fixtures::{Credentials, TenantFixture, Who, World, seed};
use support::{Harness, harness};
use tower::ServiceExt;

struct T {
    h: Harness,
    w: World,
    app: axum::Router,
}

async fn setup() -> T {
    let h = harness();
    let w = seed(&support::app_state(&h.services)).await;
    assert!(w.seeded, "the fixture world must be seeded");
    let app = ruum_webdav::router(h.services.clone());
    T { h, w, app }
}

#[derive(Clone)]
enum Auth {
    None,
    Basic(String, String),
    Bearer(String),
}

fn member_basic(t: &TenantFixture) -> Auth {
    Auth::Basic(
        t.principal(Who::Member).email.clone().unwrap(),
        t.app_password_secret.clone(),
    )
}

fn bearer(t: &TenantFixture, who: Who) -> Auth {
    match &t.principal(who).credentials {
        Credentials::Bearer(tok) => Auth::Bearer(tok.clone()),
        _ => panic!("{} has no bearer token", who.name()),
    }
}

/// Makes an app password for a user of the fixture and returns the Basic credentials.
async fn app_password(h: &Harness, t: &TenantFixture, who: Who) -> Auth {
    let ctx = Context {
        tenant: t.id,
        actor: Actor::user(t.user_id(who)),
        scope: None,
        idempotency_key: None,
    };
    let (_, secret) = h
        .services
        .identity
        .create_app_password(&ctx, "test".into(), None)
        .await
        .unwrap();
    Auth::Basic(t.principal(who).email.clone().unwrap(), secret)
}

struct Res {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Res {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, name: &str) -> String {
        self.headers
            .get_all(name)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

async fn send(
    app: &axum::Router,
    method: &str,
    path: &str,
    auth: &Auth,
    headers: &[(&str, &str)],
    body: Body,
) -> Res {
    let mut req = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).unwrap())
        .uri(path);
    match auth {
        Auth::None => {}
        Auth::Basic(u, p) => {
            let v = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
            req = req.header("authorization", format!("Basic {v}"));
        }
        Auth::Bearer(tok) => req = req.header("authorization", format!("Bearer {tok}")),
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Res {
        status,
        headers,
        body,
    }
}

async fn get(app: &axum::Router, path: &str, auth: &Auth) -> Res {
    send(app, "GET", path, auth, &[], Body::empty()).await
}

async fn put(app: &axum::Router, path: &str, auth: &Auth, data: &[u8]) -> Res {
    send(
        app,
        "PUT",
        path,
        auth,
        &[("content-length", &data.len().to_string())],
        Body::from(data.to_vec()),
    )
    .await
}

async fn propfind(app: &axum::Router, path: &str, auth: &Auth, depth: &str) -> Res {
    send(
        app,
        "PROPFIND",
        path,
        auth,
        &[("depth", depth)],
        Body::empty(),
    )
    .await
}

async fn mkcol(app: &axum::Router, path: &str, auth: &Auth) -> Res {
    send(app, "MKCOL", path, auth, &[], Body::empty()).await
}

async fn mv(app: &axum::Router, method: &str, from: &str, to: &str, auth: &Auth) -> Res {
    let dest = format!("https://dav.ruum.localhost{to}");
    send(
        app,
        method,
        from,
        auth,
        &[("destination", &dest)],
        Body::empty(),
    )
    .await
}

// ------------------------------------------------------------------------------- sign-in

#[tokio::test]
async fn unauthenticated_requests_get_both_challenges() {
    let t = setup().await;
    let r = propfind(&t.app, "/", &Auth::None, "1").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let challenge = r.header("www-authenticate");
    assert!(challenge.contains("Basic realm=\"Ruum\""), "{challenge}");
    assert!(challenge.contains("Bearer"), "{challenge}");
    assert!(r.text().contains("unauthenticated"));
}

#[tokio::test]
async fn other_credentials_are_refused() {
    let t = setup().await;
    let a = &t.w.a;
    let email = a.principal(Who::Member).email.clone().unwrap();
    let cases = [
        // A wrong app password.
        Auth::Basic(email.clone(), "ruum_app_wrong".into()),
        // The right password with another user's email.
        Auth::Basic(
            a.principal(Who::Admin).email.clone().unwrap(),
            a.app_password_secret.clone(),
        ),
        // A password that is not an app password.
        Auth::Basic(email, "hunter2".into()),
        // A user access token: WebDAV takes only agent tokens.
        bearer(a, Who::Owner),
        // A share-link token.
        bearer(a, Who::ShareLink),
        // An API key is never a bearer token.
        Auth::Bearer(a.agent_key_secret.clone()),
        Auth::Bearer("garbage".into()),
    ];
    for auth in cases {
        let r = propfind(&t.app, "/", &auth, "0").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
        assert!(r.header("www-authenticate").contains("Basic"));
    }
}

#[tokio::test]
async fn options_advertise_class_2_for_finder_and_windows() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    let r = send(&t.app, "OPTIONS", "/", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::OK);
    let dav = r.header("dav");
    assert!(dav.split(',').any(|c| c.trim() == "2"), "DAV: {dav}");
    assert_eq!(r.header("ms-author-via"), "DAV");
    let allow = r.header("allow");
    for m in ["PROPFIND", "LOCK", "UNLOCK", "COPY"] {
        assert!(allow.contains(m), "Allow: {allow}");
    }
    // On a file; PATCH (partial update) is not offered.
    let path = format!("/Projects/{}", t.w.a.plan_name);
    let r = send(&t.app, "OPTIONS", &path, &auth, &[], Body::empty()).await;
    let allow = r.header("allow");
    for m in ["GET", "PUT", "MOVE", "DELETE", "LOCK"] {
        assert!(allow.contains(m), "Allow: {allow}");
    }
    assert!(!allow.contains("PATCH"), "Allow: {allow}");
    // On a free name.
    let r = send(&t.app, "OPTIONS", "/new", &auth, &[], Body::empty()).await;
    assert!(r.header("allow").contains("MKCOL"));
    // The root of the host works too.
    let r = send(&t.app, "OPTIONS", "/", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn lock_and_unlock_answer_for_finder() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    let path = format!("/Projects/{}", t.w.a.plan_name);
    let body = r#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope>
<D:locktype><D:write/></D:locktype><D:owner><D:href>finder</D:href></D:owner></D:lockinfo>"#;
    let r = send(
        &t.app,
        "LOCK",
        &path,
        &auth,
        &[("timeout", "Second-600"), ("content-type", "text/xml")],
        Body::from(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let token = r.header("lock-token");
    assert!(token.starts_with('<'), "Lock-Token: {token}");
    let r = send(
        &t.app,
        "UNLOCK",
        &path,
        &auth,
        &[("lock-token", &token)],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

// ------------------------------------------------------------------------------- operations

#[tokio::test]
async fn a_member_works_through_dav_and_every_write_is_the_user() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let member = a.user_id(Who::Member);
    let before = t.h.journal.entries(a.id).len();

    // PROPFIND of the tenant root.
    let r = propfind(&t.app, "/", &auth, "1").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    let xml = r.text();
    assert!(xml.contains("/Projects/"), "{xml}");
    assert!(xml.contains("/Private/"), "{xml}");
    assert!(xml.contains("collection"), "{xml}");

    // MKCOL, and again (the name is taken).
    assert_eq!(
        mkcol(&t.app, "/Docs", &auth).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        mkcol(&t.app, "/Docs", &auth).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    // MKCOL without a parent.
    assert_eq!(
        mkcol(&t.app, "/Nope/Inner", &auth).await.status,
        StatusCode::CONFLICT
    );

    // PUT a new file: a new node with one version.
    let r = put(&t.app, "/Docs/hello.txt", &auth, b"hello world").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let docs = t.h.tree.child(a.root, "Docs").unwrap();
    let file = t.h.tree.child(docs.id, "hello.txt").unwrap();
    let v1 = file.head_version.unwrap();
    let tag1 = format!("\"{v1}-{}\"", file.revision);
    assert_eq!(r.header("etag"), tag1);
    assert_eq!(file.node_type.as_deref(), Some("text/plain"));

    // GET, HEAD and ranges.
    let r = get(&t.app, "/Docs/hello.txt", &auth).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, b"hello world");
    assert_eq!(r.header("etag"), tag1);
    assert!(r.header("content-type").starts_with("text/plain"));
    let r = send(
        &t.app,
        "GET",
        "/Docs/hello.txt",
        &auth,
        &[("range", "bytes=6-10")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.body, b"world");
    assert_eq!(r.header("content-range"), "bytes 6-10/11");
    let r = send(
        &t.app,
        "GET",
        "/Docs/hello.txt",
        &auth,
        &[("range", "bytes=-5")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.body, b"world");
    let r = send(&t.app, "HEAD", "/Docs/hello.txt", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-length"), "11");
    let r = send(
        &t.app,
        "GET",
        "/Docs/hello.txt",
        &auth,
        &[("if-none-match", &tag1)],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);

    // PUT again: new content of the same node. Saves by the same user within the coalescing
    // window merge into the head version (design 5.3); the ETag still changes.
    let r = put(&t.app, "/Docs/hello.txt", &auth, b"hello again!").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let versions = t.h.tree.versions_of(file.id);
    assert_eq!(versions.len(), 1);
    assert_ne!(
        get(&t.app, "/Docs/hello.txt", &auth).await.header("etag"),
        tag1
    );
    assert_eq!(
        get(&t.app, "/Docs/hello.txt", &auth).await.body,
        b"hello again!"
    );
    // A PUT with a stale If-Match is refused.
    let r = send(
        &t.app,
        "PUT",
        "/Docs/hello.txt",
        &auth,
        &[("if-match", &tag1), ("content-length", "1")],
        Body::from("x"),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(t.h.tree.versions_of(file.id).len(), 1);

    // PROPFIND of the file.
    let r = propfind(&t.app, "/Docs/hello.txt", &auth, "0").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert!(
        r.text()
            .contains("<D:getcontentlength>12</D:getcontentlength>"),
        "{}",
        r.text()
    );

    // MOVE in the same folder is a rename; to another folder a move.
    let r = mv(
        &t.app,
        "MOVE",
        "/Docs/hello.txt",
        "/Docs/renamed.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Docs/hello.txt", &auth).await.status,
        StatusCode::NOT_FOUND
    );
    let r = mv(
        &t.app,
        "MOVE",
        "/Docs/renamed.txt",
        "/Projects/renamed.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let moved = t.h.tree.node(file.id).unwrap();
    assert_eq!(moved.parent_id, Some(a.projects));
    assert_eq!(moved.name, "renamed.txt");
    // A case-only rename finds the node itself.
    let r = mv(
        &t.app,
        "MOVE",
        "/Projects/renamed.txt",
        "/Projects/Renamed.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(t.h.tree.node(file.id).unwrap().name, "Renamed.txt");

    // COPY a file and a folder.
    let r = mv(
        &t.app,
        "COPY",
        "/Projects/Renamed.txt",
        "/Docs/copy.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Docs/copy.txt", &auth).await.body,
        b"hello again!"
    );
    let r = mv(&t.app, "COPY", "/Docs", "/Docs2", &auth).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Docs2/copy.txt", &auth).await.body,
        b"hello again!"
    );
    // Overwrite: F onto an existing node.
    let r = send(
        &t.app,
        "COPY",
        "/Docs/copy.txt",
        &auth,
        &[("destination", "/Projects/Renamed.txt"), ("overwrite", "F")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    // Overwrite (default T) of a file by a file: a new version of the same node, also for the same
    // user within the coalescing window (card FILES-SAFE, FILES-5).
    let r = mv(
        &t.app,
        "COPY",
        "/Docs/copy.txt",
        "/Projects/Renamed.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert!(t.h.tree.node(file.id).unwrap().trashed_at.is_none());
    assert_eq!(t.h.tree.versions_of(file.id).len(), 2);
    assert_eq!(
        get(&t.app, "/Projects/Renamed.txt", &auth).await.body,
        b"hello again!"
    );
    // Overwrite of a folder: the old folder goes to the trash.
    let docs2 = t.h.tree.child(a.root, "Docs2").unwrap();
    let r = mv(&t.app, "COPY", "/Docs", "/Docs2", &auth).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert!(t.h.tree.node(docs2.id).unwrap().trashed_at.is_some());

    // DELETE a folder: one node to the trash.
    let r = send(&t.app, "DELETE", "/Docs2", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(
        propfind(&t.app, "/Docs2", &auth, "0").await.status,
        StatusCode::NOT_FOUND
    );
    let entries = t.h.journal.entries(a.id);
    let trashed: Vec<_> = entries[before..]
        .iter()
        .filter(|e| e.event == EventType::NodeTrashed)
        .collect();
    assert_eq!(
        trashed.len(),
        2,
        "one for the overwrite, one for the folder"
    );
    // The root cannot be deleted or moved.
    let r = send(&t.app, "DELETE", "/", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Every write through the app password is the member (decision 0001-7).
    let new = &entries[before..];
    assert!(new.len() >= 10, "{} entries", new.len());
    for e in new {
        assert_eq!(e.actor.actor.kind, PrincipalKind::User, "{:?}", e.event);
        assert_eq!(e.actor.actor.id.0, member.0);
        assert_eq!(e.actor.on_behalf_of, None);
    }
}

#[tokio::test]
async fn large_files_are_chunked_and_read_in_ranges() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    // 6 MiB of varied bytes: the default chunking cuts it into a few chunks.
    let data: Vec<u8> = (0..6 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    let r = put(&t.app, "/Projects/big.bin", &auth, &data).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = get(&t.app, "/Projects/big.bin", &auth).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.len(), data.len());
    assert!(r.body == data);
    let r = send(
        &t.app,
        "GET",
        "/Projects/big.bin",
        &auth,
        &[("range", "bytes=3000000-3000099")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.body, &data[3_000_000..3_000_100]);
    // The same content again shares every chunk: the second version uploads nothing new.
    let r = put(&t.app, "/Projects/big.bin", &auth, &data).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn finder_style_puts_work() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    // Finder first makes an empty file, then sends the content chunked, without a length.
    let r = put(&t.app, "/Projects/f.txt", &auth, b"").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(get(&t.app, "/Projects/f.txt", &auth).await.body, b"");
    let parts: Vec<Result<bytes::Bytes, std::io::Error>> = vec![
        Ok(bytes::Bytes::from_static(b"from ")),
        Ok(bytes::Bytes::from_static(b"finder")),
    ];
    let r = send(
        &t.app,
        "PUT",
        "/Projects/f.txt",
        &auth,
        &[("x-expected-entity-length", "11")],
        Body::from_stream(futures::stream::iter(parts)),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Projects/f.txt", &auth).await.body,
        b"from finder"
    );
    // A body shorter than its length stores nothing.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/f.txt",
        &auth,
        &[("x-expected-entity-length", "100")],
        Body::from("short"),
    )
    .await;
    assert!(r.status.is_client_error() || r.status.is_server_error());
    assert_eq!(
        get(&t.app, "/Projects/f.txt", &auth).await.body,
        b"from finder"
    );
    // Names with spaces and non-ASCII letters.
    let r = put(&t.app, "/Projects/%C3%A4%20b.txt", &auth, b"x").await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = propfind(&t.app, "/Projects/", &auth, "1").await;
    assert!(
        r.text().contains("/Projects/%C3%A4%20b.txt"),
        "{}",
        r.text()
    );
    // If-None-Match: * on an existing file is refused.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/f.txt",
        &auth,
        &[("if-none-match", "*"), ("content-length", "1")],
        Body::from("y"),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    // Partial PUT is not supported.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/f.txt",
        &auth,
        &[("content-range", "bytes 0-0/11"), ("content-length", "1")],
        Body::from("y"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        get(&t.app, "/Projects/f.txt", &auth).await.body,
        b"from finder"
    );
}

#[tokio::test]
async fn safe_save_by_move_keeps_the_node_and_its_versions() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let r = put(&t.app, "/Projects/a.txt", &auth, b"first").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let file = t.h.tree.child(a.projects, "a.txt").unwrap();
    // The editor writes a temporary file and moves it over the original.
    let r = put(&t.app, "/Projects/.a.txt.tmp", &auth, b"second").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let tmp = t.h.tree.child(a.projects, ".a.txt.tmp").unwrap();
    let r = mv(
        &t.app,
        "MOVE",
        "/Projects/.a.txt.tmp",
        "/Projects/a.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let now = t.h.tree.child(a.projects, "a.txt").unwrap();
    assert_eq!(now.id, file.id, "a.txt keeps its node ID");
    // A version of its own, also within the coalescing window: the old content stays in the
    // history (card FILES-SAFE, FILES-5).
    assert_eq!(t.h.tree.versions_of(file.id).len(), 2);
    assert_eq!(get(&t.app, "/Projects/a.txt", &auth).await.body, b"second");
    assert!(t.h.tree.node(tmp.id).unwrap().trashed_at.is_some());
    assert_eq!(
        get(&t.app, "/Projects/.a.txt.tmp", &auth).await.status,
        StatusCode::NOT_FOUND
    );
    // A guest with edit may write a version but not trash the source: nothing changes.
    let guest = app_password(&t.h, a, Who::GuestEdit).await;
    let r = put(&t.app, "/Projects/g.tmp", &guest, b"guest").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = mv(&t.app, "MOVE", "/Projects/g.tmp", "/Projects/a.txt", &guest).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(t.h.tree.versions_of(file.id).len(), 2);
    assert_eq!(get(&t.app, "/Projects/a.txt", &auth).await.body, b"second");
}

/// Card FILES-SAFE, FILES-5: a save by the same user during a long PUT is not lost. The body of the
/// PUT waits until the other save is done.
#[tokio::test]
async fn a_save_during_a_put_stays_in_the_history() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let r = put(&t.app, "/Projects/l.txt", &auth, b"first").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let file = t.h.tree.child(a.projects, "l.txt").unwrap();
    let (app, other) = (t.app.clone(), auth.clone());
    let parts = futures::StreamExt::then(futures::stream::iter(0..2), move |part| {
        let (app, other) = (app.clone(), other.clone());
        async move {
            if part == 0 {
                return Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"long "));
            }
            let r = put(&app, "/Projects/l.txt", &other, b"meanwhile").await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
            Ok(bytes::Bytes::from_static(b"put"))
        }
    });
    let r = send(
        &t.app,
        "PUT",
        "/Projects/l.txt",
        &auth,
        &[("x-expected-entity-length", "8")],
        Body::from_stream(parts),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Projects/l.txt", &auth).await.body,
        b"long put"
    );
    let sizes: Vec<i64> =
        t.h.tree
            .versions_of(file.id)
            .iter()
            .map(|v| v.size_bytes)
            .collect();
    // "meanwhile" joined "first"; the long PUT did not join "meanwhile".
    assert_eq!(sizes, [9, 8]);
}

/// The transfers of a test: before the first `open_content` the same user saves the file again
/// (`save`), before the first `create_upload` another file (`at_upload`), and before the first
/// `complete_upload_checked` too (`at_commit`). With a `gate`, that last call waits.
struct SaveBeforeOpen {
    inner: std::sync::Arc<dyn Transfers>,
    save: std::sync::Mutex<Option<&'static [u8]>>,
    at_upload: std::sync::Mutex<Option<(NodeId, &'static [u8])>>,
    at_commit: std::sync::Mutex<Option<(NodeId, &'static [u8])>>,
    gate: Option<std::sync::Arc<Gate>>,
}

impl SaveBeforeOpen {
    fn new(inner: &std::sync::Arc<dyn Transfers>) -> Self {
        SaveBeforeOpen {
            inner: inner.clone(),
            save: Default::default(),
            at_upload: Default::default(),
            at_commit: Default::default(),
            gate: None,
        }
    }
    /// Another save of the same user. It may fail: the file can be in the trash by now.
    async fn save_other(&self, ctx: &Context, save: Option<(NodeId, &'static [u8])>) {
        if let Some((node, data)) = save {
            let data = bytes::Bytes::from_static(data);
            let _ = self.inner.put_content(ctx, node, data, None, None).await;
        }
    }
}

/// Holds a commit until the test lets it go.
#[derive(Default)]
struct Gate {
    reached: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl Transfers for SaveBeforeOpen {
    async fn open_content(
        &self,
        ctx: &Context,
        node: NodeId,
        version: Option<VersionId>,
        range: Option<ByteRange>,
    ) -> Result<Content> {
        let save = self.save.lock().unwrap().take();
        if let Some(data) = save {
            let data = bytes::Bytes::from_static(data);
            let saved = self.inner.put_content(ctx, node, data, None, None).await?;
            assert_eq!(Some(saved.value.1.id), version, "it joins the version");
        }
        self.inner.open_content(ctx, node, version, range).await
    }
    async fn create_upload(&self, ctx: &Context, req: NewUpload) -> Result<Upload> {
        let save = self.at_upload.lock().unwrap().take();
        self.save_other(ctx, save).await;
        self.inner.create_upload(ctx, req).await
    }
    async fn get_upload(&self, ctx: &Context, id: UploadId) -> Result<Upload> {
        self.inner.get_upload(ctx, id).await
    }
    async fn put_chunk(
        &self,
        ctx: &Context,
        id: UploadId,
        hash: Hash,
        data: bytes::Bytes,
    ) -> Result<()> {
        self.inner.put_chunk(ctx, id, hash, data).await
    }
    async fn complete_upload_checked(
        &self,
        ctx: &Context,
        id: UploadId,
        seen: Option<i64>,
        if_revision: Option<i64>,
    ) -> Result<Written<(Node, Version)>> {
        if let Some(gate) = &self.gate {
            gate.reached.notify_one();
            gate.open.notified().await;
        }
        let save = self.at_commit.lock().unwrap().take();
        self.save_other(ctx, save).await;
        self.inner
            .complete_upload_checked(ctx, id, seen, if_revision)
            .await
    }
    async fn abort_upload(&self, ctx: &Context, id: UploadId) -> Result<()> {
        self.inner.abort_upload(ctx, id).await
    }
    async fn put_content_with(
        &self,
        ctx: &Context,
        node: NodeId,
        data: bytes::Bytes,
        content_type: Option<String>,
        if_version: Option<VersionId>,
        coalesce: bool,
    ) -> Result<Written<(Node, Version)>> {
        self.inner
            .put_content_with(ctx, node, data, content_type, if_version, coalesce)
            .await
    }
    async fn content_grant(
        &self,
        ctx: &Context,
        node: NodeId,
        version: Option<VersionId>,
        disposition: Disposition,
    ) -> Result<(String, ContentClaims)> {
        self.inner
            .content_grant(ctx, node, version, disposition)
            .await
    }
    async fn open_granted(
        &self,
        token: &str,
        range: Option<ByteRange>,
    ) -> Result<(Content, ContentClaims)> {
        self.inner.open_granted(token, range).await
    }
}

/// Backlog T-571: a GET never gives the bytes of a later save under the size and the entity tag of
/// the file that it selected. The answer breaks off, and the next GET gives the new content.
/// The rule stands on the node's revision, which every save grows in both stores (the conformance
/// suite of `ruum_core::blobs`).
#[tokio::test]
async fn a_get_never_mixes_two_saves() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    // As long as the first content, shorter, longer.
    for (i, later) in [&b"second"[..], b"2nd", b"second and more"]
        .into_iter()
        .enumerate()
    {
        let path = format!("/Projects/mixed-{i}.txt");
        let r = put(&t.app, &path, &auth, b"first.").await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let mut services = t.h.services.clone();
        services.transfers = std::sync::Arc::new(SaveBeforeOpen {
            save: std::sync::Mutex::new(Some(later)),
            ..SaveBeforeOpen::new(&services.transfers)
        });
        let app = ruum_webdav::router(services);
        let Auth::Basic(user, password) = &auth else {
            panic!("the member signs in with an app password");
        };
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        let req = Request::builder()
            .uri(&path)
            .header("authorization", format!("Basic {basic}"))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        // Either no success at all, or a body that breaks off.
        let ok = res.status().is_success();
        let body = res.into_body().collect().await;
        assert!(!ok || body.is_err(), "{:?}", body.map(|b| b.to_bytes()));
        assert_eq!(get(&app, &path, &auth).await.body, later);
    }
}

/// Card FILES-SAFE, FILES-11: macOS software sends names in decomposed form.
#[tokio::test]
async fn a_decomposed_name_is_stored_composed() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    let r = put(&t.app, "/Projects/o%CC%83un.txt", &auth, b"apple").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert!(t.h.tree.child(t.w.a.projects, "\u{f5}un.txt").is_some());
    for path in ["/Projects/o%CC%83un.txt", "/Projects/%C3%B5un.txt"] {
        assert_eq!(get(&t.app, path, &auth).await.body, b"apple");
    }
}

#[tokio::test]
async fn a_failed_overwrite_restores_the_old_destination() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    // The seed trashes a node too: count only the trashes of this test.
    let trashed_before = trashed_count(&t, a.id);
    assert_eq!(
        mkcol(&t.app, "/Projects/D", &auth).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        mkcol(&t.app, "/Projects/D/In", &auth).await.status,
        StatusCode::CREATED
    );
    // MOVE a folder over a node that holds it: refused before anything changes.
    let r = mv(&t.app, "MOVE", "/Projects/D/In", "/Projects/D", &auth).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        propfind(&t.app, "/Projects/D/In", &auth, "0").await.status,
        StatusCode::MULTI_STATUS
    );
    // MOVE a folder into its own subtree, over an existing node there.
    assert_eq!(
        mkcol(&t.app, "/Projects/D/In/X", &auth).await.status,
        StatusCode::CREATED
    );
    let r = mv(&t.app, "MOVE", "/Projects/D", "/Projects/D/In/X", &auth).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        propfind(&t.app, "/Projects/D/In/X", &auth, "0")
            .await
            .status,
        StatusCode::MULTI_STATUS
    );
    assert_eq!(trashed_count(&t, a.id), trashed_before);
}

/// An overwrite by a large MOVE or COPY that has no place is refused before the old destination is
/// touched: it keeps its revision and its publication.
#[tokio::test]
async fn a_large_overwrite_without_a_place_changes_nothing() {
    use ruum_core::nodes::{LinkKind, LinkSpec, NewNode, NodeKind, OnConflict};
    use ruum_core::publication::{Audience, ItemKind, PublicationItem, UpdatePublicationRequest};
    let t = setup().await;
    let a = &t.w.a;
    let s = &t.h.services;
    let auth = member_basic(a);
    let user = |who| Context {
        tenant: a.id,
        actor: Actor::user(a.user_id(who)),
        scope: None,
        idempotency_key: None,
    };
    let (member, owner) = (user(Who::Member), user(Who::Owner));
    let approval = ruum_core::apps::store::ApprovalChange {
        public_apps: Some(true),
        custom_domains: None,
        by: "admin@ruum.test".into(),
    };
    s.apps.set_tenant_approval(a.id, approval).await.unwrap();
    let node = |parent_id, name: String, kind, link| NewNode {
        parent_id,
        name,
        kind,
        node_type: None,
        link,
        on_conflict: OnConflict::Fail,
    };
    let make = async |n: NewNode| s.nodes.create(&member, n).await.unwrap().value.id;
    let targets = make(node(a.projects, "Targets".into(), NodeKind::Folder, None)).await;
    let from = make(node(a.projects, "From".into(), NodeKind::Folder, None)).await;
    let many = make(node(from, "Many".into(), NodeKind::Folder, None)).await;
    for i in 0..3 {
        let target = make(node(targets, format!("t{i}"), NodeKind::File, None)).await;
        let link = LinkSpec {
            target,
            kind: LinkKind::Member,
        };
        make(node(many, format!("l{i}"), NodeKind::Link, Some(link))).await;
    }
    let turns = t.h.tree.large_turns();
    turns.set_from(2);
    for method in ["COPY", "MOVE"] {
        // A published folder with an app is at the destination.
        let name = format!("Site {method}");
        let old = make(node(a.projects, name.clone(), NodeKind::Folder, None)).await;
        let app = ruum_core::apps::CreateApp {
            reuse_retired_address: false,
            parent_id: old,
            name: format!("shop {method}").to_lowercase(),
            settings: None,
            on_conflict: OnConflict::Fail,
        };
        let app = s.apps.create(&owner, app).await.unwrap().value.node.id;
        let publish = UpdatePublicationRequest {
            audience: Audience::Public,
            items: vec![PublicationItem {
                node_id: app,
                kind: ItemKind::App,
                public_schema: None,
            }],
        };
        s.publications
            .update(&owner, old, publish, None)
            .await
            .unwrap();
        let published = s.publications.get(&owner, old).await.unwrap();
        assert_eq!(published.0.items.len(), 1);
        let to = format!("/Projects/Site%20{method}");

        let running = turns.take(&member, 3).unwrap();
        assert!(running.is_some());
        let entries = t.h.journal.entries(a.id).len();
        let r = mv(&t.app, method, "/Projects/From/Many", &to, &auth).await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{method}");
        assert!(!r.header("retry-after").is_empty());
        assert_eq!(t.h.journal.entries(a.id).len(), entries, "{method}");
        assert_eq!(t.h.tree.child(a.projects, &name).unwrap().id, old);
        assert_eq!(s.publications.get(&owner, old).await.unwrap(), published);

        // With a free place the overwrite takes one, not two, and gives it back.
        drop(running);
        let r = mv(&t.app, method, "/Projects/From/Many", &to, &auth).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{method}");
        assert!(t.h.tree.node(old).unwrap().trashed_at.is_some());
        let new = t.h.tree.child(a.projects, &name).unwrap().id;
        assert_eq!(new == many, method == "MOVE");
        assert!(turns.take(&member, 3).unwrap().is_some());
    }
}

fn trashed_count(t: &T, tenant: ruum_core::ids::TenantId) -> usize {
    t.h.journal
        .entries(tenant)
        .iter()
        .filter(|e| e.event == EventType::NodeTrashed)
        .count()
}

#[tokio::test]
async fn lock_on_a_new_name_makes_the_file() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let body = r#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope>
<D:locktype><D:write/></D:locktype><D:owner><D:href>office</D:href></D:owner></D:lockinfo>"#;
    let r = send(
        &t.app,
        "LOCK",
        "/Projects/new.docx",
        &auth,
        &[("timeout", "Second-600"), ("content-type", "text/xml")],
        Body::from(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let token = r.header("lock-token");
    let file = t.h.tree.child(a.projects, "new.docx").unwrap();
    assert_eq!(file.size_bytes, 0);
    let r = send(
        &t.app,
        "PUT",
        "/Projects/new.docx",
        &auth,
        &[("if", &format!("({token})")), ("content-length", "7")],
        Body::from("content"),
    )
    .await;
    assert!(
        r.status == StatusCode::NO_CONTENT || r.status == StatusCode::CREATED,
        "{} {}",
        r.status,
        r.text()
    );
    let now = t.h.tree.child(a.projects, "new.docx").unwrap();
    assert_eq!(now.id, file.id, "one file");
    assert_eq!(
        get(&t.app, "/Projects/new.docx", &auth).await.body,
        b"content"
    );
    // A guest with view cannot lock a new name into existence.
    let guest = app_password(&t.h, a, Who::GuestView).await;
    let r = send(
        &t.app,
        "LOCK",
        "/Projects/g.docx",
        &guest,
        &[("timeout", "Second-600"), ("content-type", "text/xml")],
        Body::from(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(t.h.tree.child(a.projects, "g.docx").is_none());
}

#[tokio::test]
async fn bodies_over_the_plan_limit_are_refused() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    // A declared size over the largest file of the plan: refused before the body is read.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/huge.bin",
        &auth,
        &[("content-length", "1099511627776")],
        Body::from("x"),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text());
    // A lying X-Expected-Entity-Length over the free storage.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/huge.bin",
        &auth,
        &[("x-expected-entity-length", "1099511627776")],
        Body::from("x"),
    )
    .await;
    assert!(
        r.status == StatusCode::PAYLOAD_TOO_LARGE || r.status == StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        r.status
    );
    assert!(t.h.tree.child(t.w.a.projects, "huge.bin").is_none());
}

#[tokio::test]
async fn chunked_put_works_and_obeys_spool_limits() {
    use futures::SinkExt as _;

    let t = setup().await;
    let app = ruum_webdav::router_with(
        t.h.services.clone(),
        ruum_webdav::Options {
            spool_dir: None,
            spool_limits: ruum_webdav::SpoolLimits {
                max_global_bytes: 120,
                max_tenant_bytes: 64,
                max_tenant_concurrent: 1,
            },
        },
    );
    let auth_a = member_basic(&t.w.a);
    let auth_b = member_basic(&t.w.b);

    // An unsized (chunked) PUT within the spool budget succeeds.
    let body = Body::from_stream(futures::stream::iter([
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"hello ")),
        Ok(bytes::Bytes::from_static(b"webdav")),
    ]));
    let r = send(&app, "PUT", "/Projects/chunked.txt", &auth_a, &[], body).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        get(&app, "/Projects/chunked.txt", &auth_a).await.body,
        b"hello webdav"
    );

    // An unsized PUT that exceeds the per-tenant spool byte limit fails with 507.
    let over = Body::from_stream(futures::stream::iter([
        Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'x'; 40])),
        Ok(bytes::Bytes::from(vec![b'y'; 40])),
    ]));
    let r = send(&app, "PUT", "/Projects/over-spool.bin", &auth_a, &[], over).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert!(t.h.tree.child(t.w.a.projects, "over-spool.bin").is_none());

    // While one unsized PUT for tenant A is in flight, a second concurrent PUT for tenant A
    // is refused by the per-tenant concurrency limit, while tenant B still succeeds.
    let (mut tx, rx) = futures::channel::mpsc::channel::<std::io::Result<bytes::Bytes>>(0);
    let app_first = app.clone();
    let auth_first = auth_a.clone();
    let first = tokio::spawn(async move {
        send(
            &app_first,
            "PUT",
            "/Projects/inflight.txt",
            &auth_first,
            &[],
            Body::from_stream(rx),
        )
        .await
    });
    tx.send(Ok(bytes::Bytes::from_static(b"part1-")))
        .await
        .unwrap();
    // Sending the second chunk returns once the PUT handler has consumed the first chunk and
    // therefore holds its spool slot.
    tx.send(Ok(bytes::Bytes::from_static(b"part2")))
        .await
        .unwrap();

    let second = send(
        &app,
        "PUT",
        "/Projects/second.txt",
        &auth_a,
        &[],
        Body::from_stream(futures::stream::iter([Ok::<_, std::io::Error>(
            bytes::Bytes::from_static(b"blocked"),
        )])),
    )
    .await;
    assert_eq!(
        second.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        second.text()
    );

    let other_tenant = send(
        &app,
        "PUT",
        "/Projects/other.txt",
        &auth_b,
        &[],
        Body::from_stream(futures::stream::iter([Ok::<_, std::io::Error>(
            bytes::Bytes::from_static(b"ok"),
        )])),
    )
    .await;
    assert_eq!(
        other_tenant.status,
        StatusCode::CREATED,
        "{}",
        other_tenant.text()
    );

    drop(tx);
    let first_res = first.await.unwrap();
    assert_eq!(
        first_res.status,
        StatusCode::CREATED,
        "{}",
        first_res.text()
    );
    assert_eq!(
        get(&app, "/Projects/inflight.txt", &auth_a).await.body,
        b"part1-part2"
    );
}

/// In a tenant with little free storage, a member and a guest get `507` for a body that does not
/// fit, with and without a declared length, and no file stays. A body that fits is stored.
/// Needs DATABASE_URL: only the Postgres store counts the bytes of files.
#[tokio::test]
async fn a_nearly_full_tenant_refuses_what_does_not_fit() {
    let backend = ruum_testkit::backend::Backend::postgres().await;
    let (state, db) = backend.world().await;
    let db = db.expect("the Postgres backend has a database");
    let w = seed(&state).await;
    assert!(w.seeded, "the fixture world must be seeded");
    let (s, a) = (&state.services, &w.a);
    let app = ruum_webdav::router(s.clone());
    let owner = Context {
        tenant: a.id,
        actor: Actor::user(a.user_id(Who::Owner)),
        scope: None,
        idempotency_key: None,
    };
    let auth = member_basic(a);
    assert_eq!(
        put(&app, "/Projects/full.bin", &auth, b"x").await.status,
        StatusCode::CREATED
    );
    let plan = s.tenants.get(&owner).await.unwrap().plan;
    let usage = s.tenants.usage(&owner).await.unwrap();
    let limit = ruum_core::tenants::limits::tenant_limits(plan, usage.members).storage_bytes;
    // 1000 bytes stay free.
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let done = sqlx::query(
        "update nodes set size_bytes = size_bytes + $3 where tenant_id = $1 and parent_id = $2 \
         and name = 'full.bin'",
    )
    .bind(a.id.0)
    .bind(a.projects.0)
    .bind(limit - usage.storage_bytes - 1000)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(done.rows_affected(), 1);
    tx.commit().await.unwrap();

    let chunked = |n: usize| {
        Body::from_stream(futures::stream::iter(
            (0..n).map(|_| Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'z'; 300]))),
        ))
    };
    let guest = Auth::Basic(
        a.principal(Who::GuestEdit).email.clone().unwrap(),
        s.identity
            .create_app_password(
                &Context {
                    actor: Actor::user(a.user_id(Who::GuestEdit)),
                    ..owner.clone()
                },
                "test".into(),
                None,
            )
            .await
            .unwrap()
            .1,
    );
    for (who, auth) in [("member", &auth), ("guest", &guest)] {
        let path = format!("/Projects/{who}.bin");
        let r = send(&app, "PUT", &path, auth, &[], chunked(4)).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{who}");
        let r = put(&app, &path, auth, &[b'z'; 1200]).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{who}");
        assert_eq!(
            get(&app, &path, auth).await.status,
            StatusCode::NOT_FOUND,
            "{who}"
        );
        let r = send(&app, "PUT", &path, auth, &[], chunked(1)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{who}");
    }
    db.finish().await;
    backend.finish().await;
}

// ------------------------------------------------------------------------------- permissions

#[tokio::test]
async fn guest_with_view_reads_but_does_not_write() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = app_password(&t.h, a, Who::GuestView).await;
    let plan = format!("/Projects/{}", a.plan_name);
    assert_eq!(
        propfind(&t.app, "/Projects", &auth, "1").await.status,
        StatusCode::MULTI_STATUS
    );
    let r = get(&t.app, &plan, &auth).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        put(&t.app, "/Projects/x.txt", &auth, b"x").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        put(&t.app, &plan, &auth, b"x").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        mkcol(&t.app, "/Projects/D", &auth).await.status,
        StatusCode::FORBIDDEN
    );
    let r = send(&t.app, "DELETE", &plan, &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = mv(&t.app, "MOVE", &plan, "/Projects/other.txt", &auth).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // What the guest cannot see does not exist.
    assert_eq!(
        propfind(&t.app, "/Private", &auth, "0").await.status,
        StatusCode::NOT_FOUND
    );
    // The root is not secret but not readable: a guest mounts the shared folder's URL.
    assert_eq!(
        propfind(&t.app, "/", &auth, "0").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        mv(&t.app, "COPY", &plan, "/Private/x.txt", &auth)
            .await
            .status,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn guest_with_edit_writes_but_does_not_delete_or_move_out() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = app_password(&t.h, a, Who::GuestEdit).await;
    assert_eq!(
        put(&t.app, "/Projects/e.txt", &auth, b"e").await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        put(&t.app, "/Projects/e.txt", &auth, b"e2").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        mkcol(&t.app, "/Projects/E", &auth).await.status,
        StatusCode::CREATED
    );
    // Rename needs edit; a move to another folder and delete need manage.
    let r = mv(&t.app, "MOVE", "/Projects/e.txt", "/Projects/f.txt", &auth).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = mv(
        &t.app,
        "MOVE",
        "/Projects/f.txt",
        "/Projects/E/f.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &t.app,
        "DELETE",
        "/Projects/f.txt",
        &auth,
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Copy needs view on the node and edit on the new parent.
    let r = mv(
        &t.app,
        "COPY",
        "/Projects/f.txt",
        "/Projects/E/f.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    // A guest with manage deletes.
    let m = app_password(&t.h, a, Who::GuestManage).await;
    let r = send(&t.app, "DELETE", "/Projects/f.txt", &m, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn agents_act_within_their_scope() {
    let t = setup().await;
    let a = &t.w.a;
    let plan = format!("/Projects/{}", a.plan_name);

    // The narrow agent: scope Projects, max role view.
    let narrow = bearer(a, Who::Agent);
    let before = t.h.journal.entries(a.id).len();
    assert_eq!(
        propfind(&t.app, "/Projects", &narrow, "1").await.status,
        StatusCode::MULTI_STATUS
    );
    assert_eq!(get(&t.app, &plan, &narrow).await.status, StatusCode::OK);
    assert_eq!(
        put(&t.app, &plan, &narrow, b"x").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        put(&t.app, "/Projects/n.txt", &narrow, b"x").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        propfind(&t.app, "/Private", &narrow, "0").await.status,
        StatusCode::NOT_FOUND
    );
    // A scoped agent mounts its scope by URL; the root answers 403, as `NodeStore::root`.
    assert_eq!(
        propfind(&t.app, "/", &narrow, "0").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(t.h.journal.entries(a.id).len(), before);

    // The agent with scope Private and max role manage writes there, for the member.
    let out = bearer(a, Who::AgentOut);
    let r = put(&t.app, "/Private/a.txt", &out, b"agent").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        propfind(&t.app, "/Projects", &out, "0").await.status,
        StatusCode::NOT_FOUND
    );
    let r = mv(&t.app, "COPY", "/Private/a.txt", "/Projects/a.txt", &out).await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "the destination is outside the scope"
    );
    let entries = t.h.journal.entries(a.id);
    let last = entries.last().unwrap();
    assert_eq!(last.actor.actor.kind, PrincipalKind::Agent);
    assert_eq!(last.actor.actor.id.0, a.agent_id(Who::AgentOut).0);
    assert_eq!(last.actor.on_behalf_of, Some(a.user_id(Who::Member)));

    // The agent of guest_view never gets more than view.
    let g = bearer(a, Who::AgentOfGuestView);
    assert_eq!(get(&t.app, &plan, &g).await.status, StatusCode::OK);
    assert_eq!(
        put(&t.app, "/Projects/g.txt", &g, b"x").await.status,
        StatusCode::FORBIDDEN
    );
}

// ------------------------------------------------------------------------------- isolation

#[tokio::test]
async fn each_credential_sees_only_its_tenant() {
    let t = setup().await;
    let (a, b) = (&t.w.a, &t.w.b);
    let auth_b = member_basic(b);
    // B's member sees B's tree, with nothing of A in it.
    // Depth infinity is refused (propfind-finite-depth); clients walk the tree.
    let r = propfind(&t.app, "/Projects", &auth_b, "infinity").await;
    assert_eq!(r.status, StatusCode::NOT_IMPLEMENTED);
    let r = propfind(&t.app, "/Projects", &auth_b, "1").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    let xml = r.text();
    assert!(xml.contains(&b.plan_name), "{xml}");
    assert!(!xml.contains(a.prefix), "{xml}");
    let a_plan = format!("/Projects/{}", a.plan_name);
    assert_eq!(
        get(&t.app, &a_plan, &auth_b).await.status,
        StatusCode::NOT_FOUND
    );
    // A tenant header does not move a credential to another tenant.
    let r = send(
        &t.app,
        "PROPFIND",
        "/Projects",
        &auth_b,
        &[("depth", "1"), ("ruum-tenant", &a.id.to_string())],
        Body::empty(),
    )
    .await;
    assert!(!r.text().contains(a.prefix));
    // B's agent token sees nothing of A.
    let r = propfind(&t.app, "/Private", &bearer(b, Who::AgentOut), "1").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert!(!r.text().contains(a.prefix));
    // A PUT to the same path makes a file in B, not a version in A.
    assert_eq!(
        put(&t.app, &a_plan, &auth_b, b"x").await.status,
        StatusCode::CREATED
    );
    assert_eq!(t.h.tree.versions_of(a.plan).len(), 2);
}

#[tokio::test]
async fn a_removed_member_loses_dav_and_the_rest_api_refuses_app_passwords() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    assert_eq!(
        propfind(&t.app, "/", &auth, "0").await.status,
        StatusCode::MULTI_STATUS
    );

    // The REST API refuses the app password, as Bearer and as Basic.
    let api = ruum_api::router(support::app_state(&t.h.services));
    let r = send(
        &api,
        "GET",
        "/v1/me",
        &Auth::Bearer(a.app_password_secret.clone()),
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(&api, "GET", "/v1/me", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // An admin removes the member: the app password stops at once.
    let admin = Context {
        tenant: a.id,
        actor: Actor::user(a.user_id(Who::Admin)),
        scope: None,
        idempotency_key: None,
    };
    t.h.services
        .tenants
        .remove_member(&admin, a.user_id(Who::Member))
        .await
        .unwrap();
    let r = propfind(&t.app, "/", &auth, "0").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn propfind_gives_the_properties_finder_asks_for() {
    let t = setup().await;
    let a = &t.w.a;
    let body = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:getlastmodified/><D:getcontentlength/>
<D:creationdate/><D:resourcetype/><D:getetag/><D:quota-available-bytes/>
<D:quota-used-bytes/></D:prop></D:propfind>"#;
    let r = send(
        &t.app,
        "PROPFIND",
        "/",
        &member_basic(a),
        &[("depth", "1"), ("content-type", "text/xml")],
        Body::from(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    let xml = r.text();
    for p in [
        "getlastmodified",
        "creationdate",
        "<D:collection",
        "getetag",
        "quota-available-bytes",
        "quota-used-bytes",
    ] {
        assert!(xml.contains(p), "{p} in {xml}");
    }
    // Guests may not read the tenant usage: the quota is left out, the listing still works.
    let g = app_password(&t.h, a, Who::GuestView).await;
    let r = send(
        &t.app,
        "PROPFIND",
        "/Projects/",
        &g,
        &[("depth", "1"), ("content-type", "text/xml")],
        Body::from(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert!(r.text().contains(&a.plan_name));
}

/// The WebDAV host serves only WebDAV (decision 0002-3): the REST API and MCP are not there.
/// A path such as `/v1/me` is a path in the tenant's tree, and nothing is there (`404`).
#[tokio::test]
async fn the_dav_host_serves_only_webdav() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let r = send(&t.app, "GET", "/v1/me", &auth, &[], Body::empty()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert!(!r.text().contains("\"actor\""), "{}", r.text());
    let r = send(
        &t.app,
        "POST",
        "/mcp",
        &bearer(a, Who::AgentOut),
        &[
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
        ],
        Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
    )
    .await;
    // POST is not a WebDAV method: `dav-server` answers `501`, never an MCP answer.
    assert_eq!(r.status, StatusCode::NOT_IMPLEMENTED, "{}", r.text());
    assert!(!r.text().contains("jsonrpc"), "{}", r.text());
    let r = propfind(&t.app, "/", &auth, "0").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
}

/// The WebDAV host never reads or sets cookies (decision 0002-3): the session cookie of the web
/// UI is not a credential there, and no answer sets a cookie.
#[tokio::test]
async fn the_dav_host_ignores_and_never_sets_cookies() {
    let t = setup().await;
    let a = &t.w.a;
    let Credentials::Session { session, csrf } = &a.principal(Who::Member).credentials else {
        panic!("the member has a web session in the fixture");
    };
    let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
    for method in ["PROPFIND", "GET", "PUT"] {
        let r = send(
            &t.app,
            method,
            "/Projects/",
            &Auth::None,
            &[("cookie", &cookie), ("ruum-csrf", csrf), ("depth", "0")],
            Body::empty(),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{method}: {}", r.text());
        assert!(r.headers.get("set-cookie").is_none(), "{method}");
        assert!(r.header("content-security-policy").starts_with("sandbox"));
    }
    let r = propfind(&t.app, "/Projects/", &member_basic(a), "1").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert!(r.headers.get("set-cookie").is_none());
}

// ------------------------------------------------------------------------- content safety

/// A file opened on the WebDAV host in a browser must never run as a page (design section 15;
/// security finding of 2026-11-06: an uploaded `.html` or `.svg` with a script was served as
/// active content without CSP, `nosniff` or `attachment`). The host is apart from the platform
/// origin since decision 0002-3; the headers stay as defence in depth, because a script on a
/// sibling host could still set cookies for the parent domain.
#[tokio::test]
async fn files_are_served_as_sandboxed_attachments() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let html = b"<html><script>fetch('/v1/me/app-passwords',{method:'POST'})</script></html>";
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    for (name, body) in [
        ("evil.html", &html[..]),
        ("evil.svg", &svg[..]),
        ("evil.xhtml", &html[..]),
        ("evil.xml", &svg[..]),
        ("evil.js", &b"alert(1)"[..]),
    ] {
        let path = format!("/Projects/{name}");
        assert_eq!(
            put(&t.app, &path, &auth, body).await.status,
            StatusCode::CREATED,
            "{name}"
        );
        for method in ["GET", "HEAD"] {
            let r = send(&t.app, method, &path, &auth, &[], Body::empty()).await;
            assert_eq!(r.status, StatusCode::OK, "{method} {name}");
            let csp = r.header("content-security-policy");
            assert!(csp.starts_with("sandbox"), "{method} {name}: CSP {csp:?}");
            assert_eq!(csp, ruum_core::blobs::signed::CONTENT_CSP);
            assert_eq!(r.header("x-content-type-options"), "nosniff", "{name}");
            let disposition = r.header("content-disposition");
            assert!(
                disposition.starts_with("attachment;") && disposition.contains(name),
                "{method} {name}: {disposition:?}"
            );
            assert_eq!(
                r.header("content-type"),
                "application/octet-stream",
                "{method} {name}"
            );
        }
        // A range read is a GET too.
        let r = send(
            &t.app,
            "GET",
            &path,
            &auth,
            &[("range", "bytes=0-3")],
            Body::empty(),
        )
        .await;
        assert_eq!(r.status, StatusCode::PARTIAL_CONTENT, "{name}");
        assert!(r.header("content-disposition").starts_with("attachment;"));
        assert_eq!(r.header("content-type"), "application/octet-stream");
    }
    // Passive types keep their type, still as sandboxed attachments; the name is encoded.
    let path = "/Projects/n%C3%A4me%20one.txt";
    assert_eq!(
        put(&t.app, path, &auth, b"plain").await.status,
        StatusCode::CREATED
    );
    let r = get(&t.app, path, &auth).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-type").starts_with("text/plain"));
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert!(
        r.header("content-security-policy").starts_with("sandbox"),
        "{:?}",
        r.headers
    );
    assert!(
        r.header("content-disposition")
            .contains("filename*=UTF-8''n%C3%A4me%20one.txt"),
        "{}",
        r.header("content-disposition")
    );
    // PROPFIND answers carry the CSP and nosniff too (they are XML).
    let r = propfind(&t.app, "/Projects/", &auth, "1").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert!(r.header("content-security-policy").starts_with("sandbox"));
    assert_eq!(r.header("x-content-type-options"), "nosniff");
}

// ------------------------------------------------------------ conditions, self-ops, partial PUT

/// Rule: conditional headers (`If`, `If-Match`, `If-None-Match`, `If-Unmodified-Since`) hold on
/// DELETE, MOVE and COPY, with strong comparison for `If-Match` and `If`.
#[tokio::test]
async fn conditional_headers_hold_on_delete_move_and_copy() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    let r = put(&t.app, "/Projects/cond.txt", &auth, b"original").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let etag = r.header("etag");
    let weak = format!("W/{etag}");

    let failing = [
        ("if", "([\"wrong-etag\"])"),
        ("if", "(<DAV:no-lock>)"),
        ("if", &format!("([{weak}])")),
        ("if-unmodified-since", "Thu, 01 Jan 1970 00:00:00 GMT"),
        ("if-none-match", "*"),
        ("if-none-match", &etag),
        ("if-match", &weak),
    ];

    for (hdr, val) in failing {
        let r = send(
            &t.app,
            "DELETE",
            "/Projects/cond.txt",
            &auth,
            &[(hdr, val)],
            Body::empty(),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "DELETE with {hdr}: {val}"
        );

        let r = send(
            &t.app,
            "MOVE",
            "/Projects/cond.txt",
            &auth,
            &[("destination", "/Projects/cond-moved.txt"), (hdr, val)],
            Body::empty(),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "MOVE with {hdr}: {val}"
        );

        let r = send(
            &t.app,
            "COPY",
            "/Projects/cond.txt",
            &auth,
            &[("destination", "/Projects/cond-copied.txt"), (hdr, val)],
            Body::empty(),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "COPY with {hdr}: {val}"
        );
    }

    // Malformed `If` header returns 400 and changes nothing.
    let r = send(
        &t.app,
        "DELETE",
        "/Projects/cond.txt",
        &auth,
        &[("if", "not-valid-if")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        get(&t.app, "/Projects/cond.txt", &auth).await.body,
        b"original"
    );
    assert_eq!(
        get(&t.app, "/Projects/cond-moved.txt", &auth).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&t.app, "/Projects/cond-copied.txt", &auth).await.status,
        StatusCode::NOT_FOUND
    );

    // Matching strong `If-Match` and `If` succeed.
    let r = send(
        &t.app,
        "COPY",
        "/Projects/cond.txt",
        &auth,
        &[
            ("destination", "/Projects/cond-copied.txt"),
            ("if-match", &etag),
        ],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());

    let r = send(
        &t.app,
        "DELETE",
        "/Projects/cond-copied.txt",
        &auth,
        &[("if", "(Not <DAV:no-lock>)")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());

    let r = send(
        &t.app,
        "DELETE",
        "/Projects/cond.txt",
        &auth,
        &[("if", &format!("([{etag}])"))],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
}

/// Rule: conditional headers also hold on MKCOL and LOCK (which can create an empty file).
#[tokio::test]
async fn conditional_headers_hold_on_mkcol_and_lock() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    let lock_body = r#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope>
<D:locktype><D:write/></D:locktype><D:owner><D:href>client</D:href></D:owner></D:lockinfo>"#;

    for (hdr, val) in [("if-match", "*"), ("if", "(<DAV:no-lock>)")] {
        let r = send(
            &t.app,
            "MKCOL",
            "/Projects/CondDir",
            &auth,
            &[(hdr, val)],
            Body::empty(),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "MKCOL with {hdr}: {val}"
        );
        assert!(t.h.tree.child(a.projects, "CondDir").is_none());

        let r = send(
            &t.app,
            "LOCK",
            "/Projects/cond-lock.docx",
            &auth,
            &[
                ("timeout", "Second-600"),
                ("content-type", "text/xml"),
                (hdr, val),
            ],
            Body::from(lock_body),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::PRECONDITION_FAILED,
            "LOCK with {hdr}: {val}"
        );
        assert!(t.h.tree.child(a.projects, "cond-lock.docx").is_none());
    }
}

/// Rule: conditional `PUT` checks its precondition in the same step as the commit, so a concurrent
/// save (even a coalesced one by the same user) causes `412` and is not overwritten.
#[tokio::test]
async fn put_if_match_is_checked_atomically_at_commit() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    let r = put(&t.app, "/Projects/race.txt", &auth, b"first").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let etag1 = r.header("etag");

    // Weak ETag and `<DAV:no-lock>` are refused on PUT.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/race.txt",
        &auth,
        &[("if-match", &format!("W/{etag1}")), ("content-length", "3")],
        Body::from("bad"),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);

    let r = send(
        &t.app,
        "PUT",
        "/Projects/race.txt",
        &auth,
        &[("if", "(<DAV:no-lock>)"), ("content-length", "3")],
        Body::from("bad"),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);

    // Interleave a second PUT while an `If-Match` PUT is streaming its body.
    let (app, other) = (t.app.clone(), auth.clone());
    let parts = futures::StreamExt::then(futures::stream::iter(0..2), move |part| {
        let (app, other) = (app.clone(), other.clone());
        async move {
            if part == 0 {
                return Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"slow "));
            }
            let r = put(&app, "/Projects/race.txt", &other, b"meanwhile").await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
            Ok(bytes::Bytes::from_static(b"put"))
        }
    });
    let r = send(
        &t.app,
        "PUT",
        "/Projects/race.txt",
        &auth,
        &[("if-match", &etag1), ("x-expected-entity-length", "8")],
        Body::from_stream(parts),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Projects/race.txt", &auth).await.body,
        b"meanwhile"
    );

    // Interleave file creation while a `PUT` with `If-None-Match: *` is streaming its body.
    let (app, other) = (t.app.clone(), auth.clone());
    let parts = futures::StreamExt::then(futures::stream::iter(0..2), move |part| {
        let (app, other) = (app.clone(), other.clone());
        async move {
            if part == 0 {
                return Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"late "));
            }
            let r = put(&app, "/Projects/new-race.txt", &other, b"winner").await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
            Ok(bytes::Bytes::from_static(b"put"))
        }
    });
    let r = send(
        &t.app,
        "PUT",
        "/Projects/new-race.txt",
        &auth,
        &[("if-none-match", "*"), ("x-expected-entity-length", "8")],
        Body::from_stream(parts),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(
        get(&t.app, "/Projects/new-race.txt", &auth).await.body,
        b"winner"
    );
}

/// Rule: unsupported WebDAV requests are refused and change nothing.
#[tokio::test]
async fn unsupported_requests_are_refused_and_change_nothing() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);

    // Partial PUT (`Content-Range`) on a missing path returns 501 and creates no file.
    let r = send(
        &t.app,
        "PUT",
        "/Projects/new-partial.txt",
        &auth,
        &[("content-range", "bytes 0-4/10"), ("content-length", "5")],
        Body::from("hello"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_IMPLEMENTED, "{}", r.text());
    assert!(t.h.tree.child(a.projects, "new-partial.txt").is_none());

    // Extended MKCOL with a body returns 415 and creates no folder.
    let r = send(
        &t.app,
        "MKCOL",
        "/Projects/BodyDir",
        &auth,
        &[("content-type", "application/xml")],
        Body::from("<D:mkcol xmlns:D=\"DAV:\"/>"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.text());
    assert!(t.h.tree.child(a.projects, "BodyDir").is_none());

    // Invalid `Overwrite` values return 400 and do not overwrite an existing destination.
    assert_eq!(
        put(&t.app, "/Projects/src.txt", &auth, b"src").await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        put(&t.app, "/Projects/dst.txt", &auth, b"dst").await.status,
        StatusCode::CREATED
    );
    for bad in ["false", "0", "yes", ""] {
        for method in ["COPY", "MOVE"] {
            let r = send(
                &t.app,
                method,
                "/Projects/src.txt",
                &auth,
                &[("destination", "/Projects/dst.txt"), ("overwrite", bad)],
                Body::empty(),
            )
            .await;
            assert_eq!(
                r.status,
                StatusCode::BAD_REQUEST,
                "{method} Overwrite: {bad:?}"
            );
        }
    }
    assert_eq!(get(&t.app, "/Projects/dst.txt", &auth).await.body, b"dst");
    assert_eq!(get(&t.app, "/Projects/src.txt", &auth).await.body, b"src");

    // DELETE of a folder without what is in it.
    assert_eq!(
        mkcol(&t.app, "/Projects/Full", &auth).await.status,
        StatusCode::CREATED
    );
    let depth = |path, depth| {
        let headers = [("depth", depth)];
        let (app, auth) = (t.app.clone(), auth.clone());
        async move { send(&app, "DELETE", path, &auth, &headers, Body::empty()).await }
    };
    for d in ["0", "1"] {
        let r = depth("/Projects/Full", d).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{d}");
        assert!(t.h.tree.child(a.projects, "Full").is_some());
    }
    let r = depth("/Projects/Full", "infinity").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    // For a file the depth says nothing.
    let r = depth("/Projects/dst.txt", "0").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

/// The conditions of a MOVE hold in the step that changes something: a save that comes while the
/// content is stored cannot change the source any more, and one of the destination refuses the
/// request, which then changes nothing.
#[tokio::test]
async fn a_conditional_move_changes_nothing_when_the_source_changed() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    for (case, save_source) in [("source", true), ("destination", false)] {
        let (src, dst) = (
            format!("/Projects/{case}.tmp"),
            format!("/Projects/{case}.txt"),
        );
        let old = put(&t.app, &dst, &auth, b"old").await;
        let new = put(&t.app, &src, &auth, b"new").await;
        assert_eq!(new.status, StatusCode::CREATED, "{}", new.text());
        let source = t.h.tree.child(a.projects, &format!("{case}.tmp")).unwrap();
        let target = t.h.tree.child(a.projects, &format!("{case}.txt")).unwrap();
        let mut services = t.h.services.clone();
        let saved = if save_source { source.id } else { target.id };
        services.transfers = std::sync::Arc::new(SaveBeforeOpen {
            at_commit: std::sync::Mutex::new(Some((saved, b"meanwhile"))),
            ..SaveBeforeOpen::new(&services.transfers)
        });
        let app = ruum_webdav::router(services);
        let condition = if save_source {
            format!("([{}])", new.header("etag"))
        } else {
            format!("<{dst}> ([{}])", old.header("etag"))
        };
        let headers = [("destination", dst.as_str()), ("if", &condition)];
        let r = send(&app, "MOVE", &src, &auth, &headers, Body::empty()).await;
        if save_source {
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
            assert_eq!(get(&t.app, &dst, &auth).await.body, b"new");
            assert!(t.h.tree.node(source.id).unwrap().trashed_at.is_some());
        } else {
            assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
            assert_eq!(get(&t.app, &dst, &auth).await.body, b"meanwhile");
            assert_eq!(get(&t.app, &src, &auth).await.body, b"new");
        }
    }
    // Both conditions at once: the source goes first, and comes back when the save is refused.
    let old = put(&t.app, "/Projects/both.txt", &auth, b"old").await;
    let new = put(&t.app, "/Projects/both.tmp", &auth, b"new").await;
    let target = t.h.tree.child(a.projects, "both.txt").unwrap();
    let mut services = t.h.services.clone();
    services.transfers = std::sync::Arc::new(SaveBeforeOpen {
        at_commit: std::sync::Mutex::new(Some((target.id, b"meanwhile"))),
        ..SaveBeforeOpen::new(&services.transfers)
    });
    let headers = [
        ("destination", "/Projects/both.txt"),
        ("if-match", &new.header("etag")),
        (
            "if",
            &format!("</Projects/both.txt> ([{}])", old.header("etag")),
        ),
    ];
    let app = ruum_webdav::router(services);
    let r = send(
        &app,
        "MOVE",
        "/Projects/both.tmp",
        &auth,
        &headers,
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    let kept = get(&t.app, "/Projects/both.txt", &auth).await;
    assert_eq!(kept.body, b"meanwhile");
    let kept = get(&t.app, "/Projects/both.tmp", &auth).await;
    assert_eq!(kept.body, b"new");
}

/// A MOVE whose source changes while its content is stored changes nothing, with a condition and
/// without one.
#[tokio::test]
async fn a_move_of_a_source_that_changes_meanwhile_is_refused() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    for (case, conditional) in [("with", true), ("without", false)] {
        let (src, dst) = (
            format!("/Projects/{case}.tmp"),
            format!("/Projects/{case}.txt"),
        );
        put(&t.app, &dst, &auth, b"old").await;
        let new = put(&t.app, &src, &auth, b"new").await;
        assert_eq!(new.status, StatusCode::CREATED, "{}", new.text());
        let source = t.h.tree.child(a.projects, &format!("{case}.tmp")).unwrap();
        let mut services = t.h.services.clone();
        services.transfers = std::sync::Arc::new(SaveBeforeOpen {
            at_upload: std::sync::Mutex::new(Some((source.id, b"meanwhile"))),
            ..SaveBeforeOpen::new(&services.transfers)
        });
        let tag = new.header("etag");
        let mut headers = vec![("destination", dst.as_str())];
        if conditional {
            headers.push(("if-match", &tag));
        }
        let app = ruum_webdav::router(services);
        let r = send(&app, "MOVE", &src, &auth, &headers, Body::empty()).await;
        assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{case}");
        assert_eq!(get(&t.app, &dst, &auth).await.body, b"old", "{case}");
        assert_eq!(get(&t.app, &src, &auth).await.body, b"meanwhile", "{case}");
    }
}

/// Rule: a MOVE whose request ends early (a timeout of the server, a client that goes away) while the
/// source is in the trash still goes on to its end: the save is made, or the source comes back.
#[tokio::test]
async fn a_move_that_loses_its_request_never_leaves_the_source_in_the_trash_alone() {
    let t = setup().await;
    let a = &t.w.a;
    let auth = member_basic(a);
    for (case, fails) in [("saved", false), ("refused", true)] {
        let (src, dst) = (
            format!("/Projects/{case}.tmp"),
            format!("/Projects/{case}.txt"),
        );
        let old = put(&t.app, &dst, &auth, b"old").await;
        let new = put(&t.app, &src, &auth, b"new").await;
        assert_eq!(new.status, StatusCode::CREATED, "{}", new.text());
        let source = t.h.tree.child(a.projects, &format!("{case}.tmp")).unwrap();
        let target = t.h.tree.child(a.projects, &format!("{case}.txt")).unwrap();
        let gate = std::sync::Arc::new(Gate::default());
        let mut services = t.h.services.clone();
        services.transfers = std::sync::Arc::new(SaveBeforeOpen {
            at_commit: std::sync::Mutex::new(fails.then_some((target.id, b"meanwhile"))),
            gate: Some(gate.clone()),
            ..SaveBeforeOpen::new(&services.transfers)
        });
        let app = ruum_webdav::router(services);
        let (path, to, user) = (src.clone(), dst.clone(), auth.clone());
        let (source_tag, target_tag) = (new.header("etag"), old.header("etag"));
        let request = tokio::spawn(async move {
            let both = format!("<{to}> ([{target_tag}])");
            let headers = [
                ("destination", to.as_str()),
                ("if-match", &source_tag),
                ("if", &both),
            ];
            send(&app, "MOVE", &path, &user, &headers, Body::empty()).await
        });
        gate.reached.notified().await;
        assert!(t.h.tree.node(source.id).unwrap().trashed_at.is_some());
        request.abort();
        assert!(request.await.is_err_and(|e| e.is_cancelled()));
        gate.open.notify_one();

        let done = async || {
            let trashed = t.h.tree.node(source.id).unwrap().trashed_at.is_some();
            let content = get(&t.app, &dst, &auth).await.body;
            match fails {
                false => trashed && content == b"new",
                true => !trashed && content == b"meanwhile",
            }
        };
        let wait = async {
            while !done().await {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), wait)
            .await
            .unwrap_or_else(|_| panic!("{case}: the MOVE stopped halfway"));
    }
}

/// Requests as common clients send them go on working: lock tokens in `If` (Finder, Windows,
/// davfs2, LibreOffice), a tagged list of the resource and its parent, `Overwrite` in both forms, an
/// entity tag that is not the one of the file in `If-None-Match`.
#[tokio::test]
async fn requests_of_common_clients_go_on_working() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    let ok = |r: Res| assert!(r.status.is_success(), "{}: {}", r.status, r.text());
    ok(put(&t.app, "/Projects/c.txt", &auth, b"1").await);
    let token = "(<opaquetoken:1/I/E>)";
    let tagged = "<http://dav.ruum.test/Projects/c.txt> (<urn:uuid:1>)";
    let parents = "<http://dav.ruum.test/Projects/> (<urn:x>) \
                   <http://dav.ruum.test/Projects/c.txt> (<urn:y>)";
    let etag = get(&t.app, "/Projects/c.txt", &auth).await.header("etag");
    let with_tag = format!("(<urn:uuid:1> [{etag}])");
    for headers in [
        vec![("if", with_tag.as_str())],
        vec![("if", token)],
        vec![("if", tagged)],
        vec![("if", parents)],
        vec![("if-none-match", "\"another\"")],
        vec![("if-match", "*")],
        vec![("if-unmodified-since", "Fri, 01 Jan 2100 00:00:00 GMT")],
    ] {
        let mut all = headers.clone();
        all.push(("content-length", "1"));
        ok(send(
            &t.app,
            "PUT",
            "/Projects/c.txt",
            &auth,
            &all,
            Body::from("2"),
        )
        .await);
    }
    let r = send(
        &t.app,
        "PUT",
        "/Projects/c-new.txt",
        &auth,
        &[("if-none-match", "*"), ("content-length", "1")],
        Body::from("3"),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    // A viewer may refresh a lock: that changes nothing.
    let guest = app_password(&t.h, &t.w.a, Who::GuestView).await;
    for who in [&auth, &guest] {
        let headers = [("if", token), ("timeout", "Second-600")];
        let path = "/Projects/c.txt";
        ok(send(&t.app, "LOCK", path, who, &headers, Body::empty()).await);
    }
    for (method, overwrite, status) in [
        ("COPY", "F", StatusCode::PRECONDITION_FAILED),
        ("MOVE", "f", StatusCode::PRECONDITION_FAILED),
        ("COPY", "T", StatusCode::NO_CONTENT),
        ("MOVE", "t", StatusCode::NO_CONTENT),
    ] {
        let headers = [
            ("destination", "http://dav.ruum.test/Projects/c.txt"),
            ("overwrite", overwrite),
            ("if", tagged),
        ];
        let path = "/Projects/c-new.txt";
        let r = send(&t.app, method, path, &auth, &headers, Body::empty()).await;
        assert_eq!(r.status, status, "{method} {overwrite}: {}", r.text());
    }
    // The other case of a name is a rename.
    let r = mv(&t.app, "MOVE", "/Projects/c.txt", "/Projects/C.txt", &auth).await;
    assert!(r.status.is_success(), "{}", r.status);
    assert!(t.h.tree.child(t.w.a.projects, "C.txt").is_some());
    let headers = [("if", token)];
    ok(send(
        &t.app,
        "DELETE",
        "/Projects/C.txt",
        &auth,
        &headers,
        Body::empty(),
    )
    .await);
}

/// Rule: a move or copy onto itself is refused with 403 Forbidden (case-only rename still works).
#[tokio::test]
async fn self_move_and_self_copy_are_refused() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    assert_eq!(
        put(&t.app, "/Projects/self.txt", &auth, b"keep")
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        mkcol(&t.app, "/Projects/SelfDir", &auth).await.status,
        StatusCode::CREATED
    );

    // Exact self-MOVE (with default Overwrite and Overwrite: F) -> 403.
    let r = mv(
        &t.app,
        "MOVE",
        "/Projects/self.txt",
        "/Projects/self.txt",
        &auth,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = send(
        &t.app,
        "MOVE",
        "/Projects/self.txt",
        &auth,
        &[("destination", "/Projects/self.txt"), ("overwrite", "F")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

    // Self-COPY (exact and case-folded) -> 403.
    for dest in ["/Projects/self.txt", "/Projects/SELF.TXT"] {
        let r = mv(&t.app, "COPY", "/Projects/self.txt", dest, &auth).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "COPY -> {dest}");
    }

    // Folder self-MOVE and self-COPY -> 403.
    for method in ["MOVE", "COPY"] {
        let r = mv(
            &t.app,
            method,
            "/Projects/SelfDir",
            "/Projects/SelfDir",
            &auth,
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{method} SelfDir");
    }
    assert_eq!(get(&t.app, "/Projects/self.txt", &auth).await.body, b"keep");
}

/// Multi-range `206 Partial Content` keeps its `multipart/byteranges; boundary=...` content type
/// while preserving `sandbox`, `nosniff` and `attachment`.
#[tokio::test]
async fn multi_range_get_preserves_multipart_byteranges_content_type() {
    let t = setup().await;
    let auth = member_basic(&t.w.a);
    assert_eq!(
        put(&t.app, "/Projects/ranges.txt", &auth, b"0123456789")
            .await
            .status,
        StatusCode::CREATED
    );
    let r = send(
        &t.app,
        "GET",
        "/Projects/ranges.txt",
        &auth,
        &[("range", "bytes=0-1, 3-4")],
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT, "{}", r.text());
    let ct = r.header("content-type");
    assert!(
        ct.to_ascii_lowercase()
            .starts_with("multipart/byteranges; boundary="),
        "expected multipart/byteranges with boundary, got {ct:?}"
    );
    assert!(r.header("content-security-policy").starts_with("sandbox"));
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert!(r.header("content-disposition").starts_with("attachment;"));
}
