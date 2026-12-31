//! DELETE, MOVE and COPY. They map one to one to node operations, so a folder is trashed, moved
//! or copied as one node: one journal entry, one item in the trash, shared chunks for a copy.
//! (`dav-server` would walk the tree and change each node on its own.)

use crate::cond::{CondError, Conditions};
use crate::error::{response, status};
use crate::file::{SpoolBudget, WriteOpts, copy_content, upload_limits};
use crate::fs::{resolve, resolve_parent};
use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use dav_server::davpath::DavPath;
use dav_server::fs::FsError;
use ruum_core::Services;
use ruum_core::actor::Context;
use ruum_core::authz::{self, Permission};
use ruum_core::error::{Error, ErrorCode};
use ruum_core::nodes::large::Admission;
use ruum_core::nodes::{
    CopyRequest, LargeWork, MoveRequest, NewNode, Node, NodeKind, OnConflict, RestoreRequest,
    validate_name,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

/// Handles DELETE, MOVE or COPY on `uri`.
pub(crate) async fn handle(
    s: &Services,
    ctx: &Context,
    spool_dir: Option<PathBuf>,
    spool: Arc<SpoolBudget>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response<Body> {
    let Some(path) = dav_path(uri.path()) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let result = match method.as_str() {
        "DELETE" => delete(s, ctx, &path, headers).await,
        "MOVE" => copy_or_move(s, ctx, spool_dir, spool, &path, headers, true).await,
        _ => copy_or_move(s, ctx, spool_dir, spool, &path, headers, false).await,
    };
    result.unwrap_or_else(|e| response(&e))
}

/// The decoded path of a URL path on the WebDAV host, for example `/Projects/a b.txt`.
pub(crate) fn dav_path(url_path: &str) -> Option<String> {
    if !url_path.starts_with('/') {
        return None;
    }
    let p = DavPath::new(url_path).ok()?;
    String::from_utf8(p.as_bytes().to_vec()).ok()
}

/// The decoded path of a `Destination` header (an absolute URL or a path).
fn destination(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("destination")?.to_str().ok()?;
    let uri: Uri = raw.parse().ok()?;
    dav_path(uri.path())
}

fn is_root(path: &str) -> bool {
    crate::fs::names(path).is_empty()
}

fn not_found(e: &Error) -> bool {
    matches!(e, Error::Api(api) if api.code == ErrorCode::NotFound)
}

async fn require(s: &Services, ctx: &Context, node: &Node, p: Permission) -> ruum_core::Result<()> {
    authz::require(&*s.authz, &*s.nodes, ctx, node.id, p).await
}

/// DELETE: moves the node and its subtree to the trash. Needs `manage` (as `trashNode`).
async fn delete(
    s: &Services,
    ctx: &Context,
    path: &str,
    headers: &HeaderMap,
) -> ruum_core::Result<Response<Body>> {
    // RFC 4918 section 9.6.1: DELETE accepts only `Depth: infinity` (or no Depth header).
    if let Some(d) = headers.get("depth")
        && !d
            .to_str()
            .ok()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("infinity"))
    {
        return Ok(status(StatusCode::BAD_REQUEST));
    }
    let cond = match Conditions::parse(headers) {
        Ok(c) => c,
        Err(code) => return Ok(status(code)),
    };
    if is_root(path) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let node = resolve(s, ctx, path).await?;
    require(s, ctx, &node, Permission::Manage).await?;
    if let Err(err) = cond.evaluate(s, ctx, path, Some(&node)).await {
        return match err {
            CondError::Status(code) => Ok(status(code)),
            CondError::Core(e) => Err(e),
        };
    }
    s.nodes.trash(ctx, node.id, Some(node.revision)).await?;
    Ok(status(StatusCode::NO_CONTENT))
}

/// MOVE and COPY (RFC 4918, sections 9.8 and 9.9).
///
/// - MOVE in the same folder is a rename (`edit` on the node); to another folder it is a move
///   (`manage` on the node and `edit` on the new parent), with a new name if it changes.
/// - COPY needs `view` on the node and `edit` on the new parent. `Depth: 0` on a folder makes an
///   empty folder.
/// - A file onto an existing file (when `Overwrite` is not `F`): the content becomes a new head
///   version of the destination (`edit` on it), which keeps its node ID, versions, grants and
///   tags. MOVE then trashes the source (`manage` on it). This is how editors save: they write
///   a temporary file and move it over the original.
/// - Any other existing destination (a folder, or a file and a folder) is moved to the trash
///   first (`manage` on it), and restored if the operation then fails. A large operation without a
///   place (`ruum_core::nodes::large`) is refused before that.
/// - With `Overwrite: F` an existing destination gives `412`.
async fn copy_or_move(
    s: &Services,
    ctx: &Context,
    spool_dir: Option<PathBuf>,
    spool: Arc<SpoolBudget>,
    path: &str,
    headers: &HeaderMap,
    is_move: bool,
) -> ruum_core::Result<Response<Body>> {
    let Some(dest) = destination(headers) else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    // RFC 4918 section 10.6: Overwrite accepts only `T` or `F` (default `T`).
    let overwrite = match headers.get("overwrite") {
        None => true,
        Some(v) => match v.to_str().ok().map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("t") => true,
            Some(s) if s.eq_ignore_ascii_case("f") => false,
            _ => return Ok(status(StatusCode::BAD_REQUEST)),
        },
    };
    let depth_zero = match headers.get("depth") {
        None => false,
        Some(v) => match v.to_str().ok().map(str::trim) {
            Some(d) if d.eq_ignore_ascii_case("infinity") => false,
            Some("0") if !is_move => true,
            _ => return Ok(status(StatusCode::BAD_REQUEST)),
        },
    };
    let cond = match Conditions::parse(headers) {
        Ok(c) => c,
        Err(code) => return Ok(status(code)),
    };
    if is_root(path) && is_move {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    if is_root(&dest) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let node = resolve(s, ctx, path).await?;
    let (parent, raw_name) = match resolve_parent(s, ctx, &dest).await {
        Ok(v) => v,
        // The parent of the destination does not exist (RFC 4918: 409).
        Err(e) if not_found(&e) => return Ok(status(StatusCode::CONFLICT)),
        Err(e) => return Err(e),
    };
    let name = validate_name(&raw_name)?;
    let existing = match resolve(s, ctx, &dest).await {
        Ok(n) => Some(n),
        Err(e) if not_found(&e) => None,
        Err(e) => return Err(e),
    };
    // RFC 4918 sections 9.8.5 and 9.9.4: refuse COPY onto itself and exact-name MOVE onto itself.
    // A case-only rename (`a.txt` -> `A.txt`) keeps `existing.id == node.id` with a different name.
    if existing.as_ref().is_some_and(|n| n.id == node.id) && (!is_move || name == node.name) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let existing = existing.filter(|n| n.id != node.id);
    // Not into itself or its own subtree (checked before anything changes).
    if node.id == parent.id || s.nodes.ancestors(ctx, parent.id).await?.contains(&node.id) {
        return Ok(status(StatusCode::FORBIDDEN));
    }

    if let Some(old) = existing
        .as_ref()
        .filter(|o| o.kind == NodeKind::File && node.kind == NodeKind::File)
    {
        require(s, ctx, old, Permission::Edit).await?;
        if is_move {
            require(s, ctx, &node, Permission::Manage).await?;
        }
        if let Err(err) = cond.evaluate(s, ctx, path, Some(&node)).await {
            return match err {
                CondError::Status(code) => Ok(status(code)),
                CondError::Core(e) => Err(e),
            };
        }
        if !overwrite {
            return Ok(status(StatusCode::PRECONDITION_FAILED));
        }
        let if_dest_rev = cond
            .requires_unchanged_revision(path, &dest)
            .then_some(old.revision);
        let if_src_rev = (is_move || cond.requires_unchanged_revision(path, path))
            .then_some(node.revision);
        return file_over_file(
            s,
            ctx,
            spool_dir,
            spool,
            &node,
            old.clone(),
            is_move,
            if_src_rev,
            if_dest_rev,
        )
        .await;
    }

    // Check every right and every precondition before the trash, so a refused request changes
    // nothing.
    check_rights(s, ctx, &node, &parent, is_move).await?;
    if let Err(err) = cond.evaluate(s, ctx, path, Some(&node)).await {
        return match err {
            CondError::Status(code) => Ok(status(code)),
            CondError::Core(e) => Err(e),
        };
    }
    if existing.is_some() && !overwrite {
        return Ok(status(StatusCode::PRECONDITION_FAILED));
    }
    let if_src_rev = cond
        .requires_unchanged_revision(path, path)
        .then_some(node.revision);
    let mut trashed = None;
    let mut held = None;
    if let Some(old) = &existing {
        require(s, ctx, old, Permission::Manage).await?;
        // The old destination must not hold the source (MOVE /a/b/c onto /a/b).
        if s.nodes.ancestors(ctx, node.id).await?.contains(&old.id) {
            return Ok(status(StatusCode::FORBIDDEN));
        }
        // The place of a large move or copy, before the trash and until the end, so the limit
        // refuses it before anything changes.
        let work = match is_move {
            true if node.parent_id == Some(parent.id) => None,
            true => Some(LargeWork::Move),
            false if depth_zero && node.kind == NodeKind::Folder => None,
            false => Some(LargeWork::Copy),
        };
        if let Some(work) = work {
            held = Some(s.nodes.admit(ctx, node.id, work).await?);
        }
        trashed = Some(s.nodes.trash(ctx, old.id, Some(old.revision)).await?.value);
    }
    let to = Target {
        parent: &parent,
        name,
        held: held.as_ref(),
        if_src_rev,
    };
    let result = run(s, ctx, &node, to, is_move, depth_zero).await;
    if let Err(e) = result {
        if let Some(old) = trashed {
            // Put the old destination back, so a failed overwrite deletes nothing.
            let back = s
                .nodes
                .restore(
                    ctx,
                    old.id,
                    RestoreRequest {
                        parent_id: None,
                        on_conflict: OnConflict::Fail,
                        if_revision: Some(old.revision),
                    },
                )
                .await;
            if let Err(r) = back {
                tracing::error!(error = %r, node = %old.id, "webdav: cannot restore an overwritten node");
            }
        }
        if !overwrite && matches!(&e, Error::Api(api) if api.code == ErrorCode::NameTaken) {
            return Ok(status(StatusCode::PRECONDITION_FAILED));
        }
        return Err(e);
    }
    Ok(status(if existing.is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    }))
}

/// Where MOVE or COPY puts the node, and the place that it holds when it freed the destination.
struct Target<'a> {
    parent: &'a Node,
    name: String,
    held: Option<&'a Admission>,
    if_src_rev: Option<i64>,
}

/// The node operation of MOVE or COPY, once the destination is free.
async fn run(
    s: &Services,
    ctx: &Context,
    node: &Node,
    to: Target<'_>,
    is_move: bool,
    depth_zero: bool,
) -> ruum_core::Result<()> {
    let Target {
        parent,
        name,
        held,
        if_src_rev,
    } = to;
    let new_name = (name != node.name).then_some(name.clone());
    if is_move {
        if node.parent_id == Some(parent.id) {
            if new_name.is_some() {
                s.nodes
                    .rename(ctx, node.id, name, OnConflict::Fail, Some(node.revision))
                    .await?;
            }
        } else {
            s.nodes
                .move_admitted(
                    ctx,
                    node.id,
                    MoveRequest {
                        parent_id: parent.id,
                        name: new_name,
                        on_conflict: OnConflict::Fail,
                        if_revision: Some(node.revision),
                    },
                    held,
                )
                .await?;
        }
    } else if depth_zero && node.kind == NodeKind::Folder {
        if let Some(rev) = if_src_rev {
            let cur = s.nodes.get(ctx, node.id).await?;
            if cur.revision != rev {
                return Err(Error::Api(ruum_core::ApiError::new(
                    ErrorCode::PreconditionFailed,
                    "the source folder changed",
                )));
            }
        }
        s.nodes
            .create(
                ctx,
                NewNode {
                    parent_id: parent.id,
                    name,
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await?;
    } else {
        s.nodes
            .copy_admitted_if_revision(
                ctx,
                node.id,
                CopyRequest {
                    parent_id: parent.id,
                    name: Some(name),
                    on_conflict: OnConflict::Fail,
                },
                held,
                if_src_rev,
            )
            .await?;
    }
    Ok(())
}

/// MOVE or COPY of the file `node` onto the existing file `old`: the content of `node` becomes
/// a new head version of `old`; MOVE then trashes `node`.
#[allow(clippy::too_many_arguments)]
async fn file_over_file(
    s: &Services,
    ctx: &Context,
    spool_dir: Option<PathBuf>,
    spool: Arc<SpoolBudget>,
    node: &Node,
    old: Node,
    is_move: bool,
    if_src_rev: Option<i64>,
    if_dest_rev: Option<i64>,
) -> ruum_core::Result<Response<Body>> {
    let limits = upload_limits(s, ctx).await;
    let size = node.size_bytes.max(0) as u64;
    let old_size = old.size_bytes.max(0) as u64;
    let override_status = Arc::new(AtomicU16::new(0));
    let checked = match limits
        .check(size, old_size)
        .and_then(|()| spool.acquire(ctx.tenant, Some(size)))
    {
        Ok(guard) => {
            let opts = WriteOpts {
                expected: Some(size),
                max_file: limits.max_file,
                max_quota: limits.quota_cap(old_size),
                spool_dir,
                spool_guard: Some(guard),
                if_revision: if_dest_rev,
                require_exists: if_dest_rev.is_some(),
                require_absent: false,
                override_status: Some(Arc::clone(&override_status)),
            };
            copy_content(s, ctx, node, old, opts, if_src_rev).await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = checked {
        let code = override_status.load(Ordering::Acquire);
        if code != 0
            && let Ok(st) = StatusCode::from_u16(code)
        {
            return Ok(status(st));
        }
        return Ok(status(fs_status(e)));
    }
    if is_move {
        s.nodes.trash(ctx, node.id, Some(node.revision)).await?;
    }
    Ok(status(StatusCode::NO_CONTENT))
}

/// The HTTP status of a file system error (as `dav-server` answers it).
fn fs_status(e: FsError) -> StatusCode {
    match e {
        FsError::NotFound => StatusCode::NOT_FOUND,
        FsError::Forbidden => StatusCode::FORBIDDEN,
        FsError::Exists => StatusCode::CONFLICT,
        FsError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        FsError::InsufficientStorage => StatusCode::INSUFFICIENT_STORAGE,
        FsError::NotImplemented => StatusCode::NOT_IMPLEMENTED,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn check_rights(
    s: &Services,
    ctx: &Context,
    node: &Node,
    parent: &Node,
    is_move: bool,
) -> ruum_core::Result<()> {
    if !is_move {
        return require(s, ctx, parent, Permission::Edit).await;
    }
    if node.parent_id == Some(parent.id) {
        require(s, ctx, node, Permission::Edit).await
    } else {
        require(s, ctx, node, Permission::Manage).await?;
        require(s, ctx, parent, Permission::Edit).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_paths_and_destinations() {
        assert_eq!(dav_path("/").as_deref(), Some("/"));
        assert_eq!(dav_path("/a%20b/c.txt").as_deref(), Some("/a b/c.txt"));
        // The old platform prefix is an ordinary folder name on the WebDAV host.
        assert_eq!(dav_path("/dav/y").as_deref(), Some("/dav/y"));
        assert_eq!(dav_path("x"), None);
        let mut h = HeaderMap::new();
        h.insert(
            "destination",
            "https://dav.ruum.localhost/New%20Folder/x.txt"
                .parse()
                .unwrap(),
        );
        assert_eq!(destination(&h).as_deref(), Some("/New Folder/x.txt"));
        h.insert("destination", "/y".parse().unwrap());
        assert_eq!(destination(&h).as_deref(), Some("/y"));
    }
}
