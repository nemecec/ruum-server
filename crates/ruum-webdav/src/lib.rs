//! WebDAV face of the node tree (decision 12), built on `dav-server`. It maps WebDAV paths to
//! nodes of one tenant and uses the same core services as the REST API, so permissions, versions
//! and the journal work the same way. It runs on its own host (`https://dav.<domain>/`, its
//! own listener `RUUM_DAV_BIND`) at the root path `/`, never on the platform origin (decision
//! 0002-3): this router has only WebDAV routes, and the platform router has none.
//!
//! - Sign-in ([`auth`]): HTTP Basic with the user's email and an app password (actor = the
//!   user), or a Bearer agent access token (actor = the agent, on behalf of its owner, within
//!   its scope). Both are bound to one tenant; `/` is the root folder of that tenant. Cookies
//!   are never read and never set, so the session of the web UI never reaches this host.
//! - Every operation checks the permission with `authz::require` before it acts: `view` to read
//!   and list, `edit` on the parent to create (PUT, MKCOL, the destination of COPY and MOVE),
//!   `edit` on a file to write a new version, `edit` to rename, `manage` to move to another
//!   folder and to delete (DELETE moves to the trash, as `trashNode`).
//! - PROPFIND, GET and HEAD (with ranges), PUT (each PUT is one new version through the upload
//!   flow), MKCOL, LOCK and UNLOCK go through `dav-server`; DELETE, MOVE and COPY are mapped to
//!   one node operation each ([`ops`]).
//! - Locks are fake (`FakeLs`): the server answers LOCK so macOS Finder and Windows mount the
//!   share read-write, but it does not keep locks. Versions protect against lost work. LOCK on
//!   a name that does not exist yet makes an empty file (RFC 4918, section 9.10.4).
//! - MOVE or COPY of a file onto an existing file (the safe-save of Office, LibreOffice, vim and
//!   macOS) writes the content as a new version of the destination, so it keeps its node ID,
//!   versions, grants and tags; MOVE then trashes the source.
//! - PUT bodies are spooled to a temporary file (in `RUUM_DAV_SPOOL_DIR`, else the system
//!   temporary folder) and limited while written by the plan's `max_file_bytes`, the tenant's
//!   remaining storage quota, and the per-tenant and global spool budgets ([`SpoolLimits`]); a
//!   known size over those limits is refused before the body is read.
//! - The root `/` is the tenant root folder. Guests and agents scoped to a subtree cannot
//!   see it (`403`); they mount the folder they can see by its URL, for example
//!   `/Projects/Garden/`.
//! - User content never runs as a page (design section 15). The WebDAV host is apart from the
//!   platform origin, and as defence in depth every answer carries the content CSP (`sandbox`)
//!   and `X-Content-Type-Options: nosniff`, and `GET` and `HEAD` of a file also carry
//!   `Content-Disposition: attachment` and send active types (HTML, SVG, XML, scripts) as
//!   `application/octet-stream` ([`content_safety`]). So no script runs on the sibling host
//!   (it could otherwise set cookies for the parent domain).
//! - Not supported in step 1: partial PUT (`Content-Range`) and PATCH, PROPPATCH of dead
//!   properties, links and typed nodes (they are not listed).

mod auth;
mod cond;
mod error;
mod file;
mod fs;
mod ops;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::any;
use dav_server::fakels::FakeLs;
use dav_server::{DavHandler, DavMethod, DavMethodSet};
use ruum_core::Services;
use ruum_core::authz::Permission;
use ruum_core::blobs::Disposition;
use ruum_core::blobs::signed::{CONTENT_CSP, disposition_header, passive_content_type};
use ruum_core::error::ErrorCode;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub use auth::REALM;
pub use file::{
    DEFAULT_MAX_GLOBAL_SPOOL_BYTES, DEFAULT_MAX_TENANT_CONCURRENT_PUTS,
    DEFAULT_MAX_TENANT_SPOOL_BYTES, SpoolLimits,
};
pub use fs::{Creds, RuumFs};

/// The environment variable of the spool folder of PUT bodies.
pub const SPOOL_DIR_ENV: &str = "RUUM_DAV_SPOOL_DIR";

/// The options of the WebDAV endpoint.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Where PUT bodies are spooled before they are stored. `None`: the system temporary folder.
    pub spool_dir: Option<PathBuf>,
    /// Limits on concurrent and total in-flight spool bytes.
    pub spool_limits: SpoolLimits,
}

impl Options {
    /// The options from the environment: [`SPOOL_DIR_ENV`].
    pub fn from_env() -> Self {
        Options {
            spool_dir: std::env::var_os(SPOOL_DIR_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            spool_limits: SpoolLimits::default(),
        }
    }
}

struct DavState {
    services: Services,
    dav: DavHandler<Creds>,
    spool_dir: Option<PathBuf>,
    spool: Arc<file::SpoolBudget>,
}

/// The WebDAV router, for the listener of the WebDAV host, with the options from the
/// environment. It serves every path from `/`; do not merge it into the platform router.
pub fn router(services: Services) -> Router {
    router_with(services, Options::from_env())
}

/// The WebDAV router with these options.
pub fn router_with(services: Services, options: Options) -> Router {
    let mut methods = DavMethodSet::WEBDAV_RW;
    // Partial updates and dead properties are not supported (see the module comment).
    methods.remove(DavMethod::Patch);
    methods.remove(DavMethod::PropPatch);
    let spool = Arc::new(file::SpoolBudget::new(options.spool_limits));
    let dav = DavHandler::<Creds>::builder()
        .filesystem(Box::new(RuumFs {
            s: services.clone(),
            spool_dir: options.spool_dir.clone(),
            spool: Arc::clone(&spool),
        }))
        .locksystem(FakeLs::new())
        .methods(methods)
        .autoindex(false)
        .build_handler();
    let state = Arc::new(DavState {
        services,
        dav,
        spool_dir: options.spool_dir,
        spool,
    });
    Router::new()
        .route("/", any(handle))
        .route("/{*path}", any(handle))
        .with_state(state)
}

async fn handle(State(st): State<Arc<DavState>>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    // Each request reads at least as fresh as its tenant's newest relationship write
    // (decision 0002-4).
    let mut res = ruum_core::authz::with_request_freshness(dispatch(&st, req)).await;
    content_safety(&method, &path, &mut res);
    // This host never sets cookies (decision 0002-3).
    res.headers_mut().remove(header::SET_COOKIE);
    res
}

/// Makes an answer safe to open in a browser (design section 15), as defence in depth next to
/// the separate host: the
/// content CSP (`sandbox`) and `nosniff` on every answer; on a successful `GET` or `HEAD` also
/// `Content-Disposition: attachment` with the file name, and a passive content type
/// (`blobs::signed::passive_content_type`).
fn content_safety(method: &Method, path: &str, res: &mut Response) {
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if (method != Method::GET && method != Method::HEAD)
        || !(res.status().is_success() || res.status() == StatusCode::NOT_MODIFIED)
    {
        return;
    }
    let h = res.headers_mut();
    let ct = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    // Multi-range 206 responses carry a boundary in `multipart/byteranges`; keep it intact so
    // clients can parse the parts while CSP, nosniff and attachment still protect browsers.
    let keep_byteranges = res.status() == StatusCode::PARTIAL_CONTENT
        && ct
            .split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("multipart/byteranges"));
    if !keep_byteranges {
        let safe = passive_content_type(&ct);
        if safe != ct
            && let Ok(v) = HeaderValue::from_str(safe)
        {
            h.insert(header::CONTENT_TYPE, v);
        }
    }
    let name = ops::dav_path(path)
        .and_then(|p| fs::names(&p).last().map(|n| n.to_string()))
        .unwrap_or_else(|| "download".to_string());
    if let Ok(v) = HeaderValue::from_str(&disposition_header(Disposition::Attachment, &name)) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
}

async fn dispatch(st: &DavState, req: Request) -> Response {
    let ctx = match auth::context(&st.services, req.headers()).await {
        Ok(ctx) => ctx,
        Err(res) => return *res,
    };
    let method = req.method().clone();
    match method.as_str() {
        "DELETE" | "MOVE" | "COPY" => {
            let spool_dir = st.spool_dir.clone();
            let spool = Arc::clone(&st.spool);
            ops::handle(
                &st.services,
                &ctx,
                spool_dir,
                spool,
                &method,
                req.uri(),
                req.headers(),
            )
            .await
        }
        _ => {
            // Partial PUT (`Content-Range`) is not supported: refuse before `dav-server` can
            // open or create any file.
            if method == Method::PUT && req.headers().contains_key(header::CONTENT_RANGE) {
                return error::status(StatusCode::NOT_IMPLEMENTED);
            }
            // RFC 4918 section 9.3.1: MKCOL with an unsupported request body fails with 415 and
            // creates nothing.
            let req = if method.as_str() == "MKCOL" {
                let (parts, body) = req.into_parts();
                match axum::body::to_bytes(body, 1).await {
                    Ok(b) if b.is_empty() => Request::from_parts(parts, Body::empty()),
                    _ => return error::status(StatusCode::UNSUPPORTED_MEDIA_TYPE),
                }
            } else {
                req
            };
            let mut creds = Creds::new(ctx.clone());
            if matches!(method.as_str(), "PUT" | "MKCOL" | "LOCK") {
                let cond = match cond::Conditions::parse(req.headers()) {
                    Ok(c) => c,
                    Err(code) => return error::status(code),
                };
                if !cond.is_empty() {
                    let Some(path) = ops::dav_path(req.uri().path()) else {
                        return error::status(StatusCode::BAD_REQUEST);
                    };
                    let target = match fs::resolve(&st.services, &ctx, &path).await {
                        Ok(n) => Some(n),
                        Err(ruum_core::Error::Api(e)) if e.code == ErrorCode::NotFound => None,
                        Err(e) => return error::response(&e),
                    };
                    if let Some(ref node) = target {
                        if let Err(e) = ruum_core::authz::require(
                            &*st.services.authz,
                            &*st.services.nodes,
                            &ctx,
                            node.id,
                            Permission::Edit,
                        )
                        .await
                        {
                            return error::response(&e);
                        }
                    } else if let Ok((parent, _)) =
                        fs::resolve_parent(&st.services, &ctx, &path).await
                        && let Err(e) = ruum_core::authz::require(
                            &*st.services.authz,
                            &*st.services.nodes,
                            &ctx,
                            parent.id,
                            Permission::Edit,
                        )
                        .await
                    {
                        return error::response(&e);
                    }
                    if let Err(err) = cond
                        .evaluate(&st.services, &ctx, &path, target.as_ref())
                        .await
                    {
                        return match err {
                            cond::CondError::Status(code) => error::status(code),
                            cond::CondError::Core(e) => error::response(&e),
                        };
                    }
                    if let Some(ref node) = target
                        && cond.requires_unchanged_revision(&path, &path)
                    {
                        creds.if_revision = Some(node.revision);
                    }
                    creds.require_exists = cond.requires_exists();
                    creds.require_absent = cond.requires_absent();
                }
            }
            let override_status = Arc::clone(&creds.override_status);
            let principal = ctx.actor.actor.id.0.to_string();
            let res = st
                .dav
                .handle_guarded(req, principal, creds)
                .await
                .map(Body::new);
            let code = override_status.load(Ordering::Acquire);
            if code != 0
                && let Ok(status) = StatusCode::from_u16(code)
            {
                return error::status(status);
            }
            res
        }
    }
}
