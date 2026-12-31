//! DELETE, MOVE and COPY. They map one to one to node operations, so a folder is trashed, moved
//! or copied as one node: one journal entry, one item in the trash, shared chunks for a copy.
//! (`dav-server` would walk the tree and change each node on its own.)

use crate::cond::{At, Conditions, Held, Hold, single};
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
    let (cond, depth) = match (Conditions::parse(headers), single(headers, "depth")) {
        (Ok(c), Ok(d)) => (c, d),
        _ => return Ok(status(StatusCode::BAD_REQUEST)),
    };
    if is_root(path) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let node = resolve(s, ctx, path).await?;
    require(s, ctx, &node, Permission::Manage).await?;
    // A folder goes with all that is in it (RFC 4918, section 9.6.1). For a file the depth says
    // nothing.
    if node.kind == NodeKind::Folder && !depth.is_none_or(|d| d.eq_ignore_ascii_case("infinity")) {
        return Ok(status(StatusCode::BAD_REQUEST));
    }
    let target = At {
        path,
        node: Some(&node),
    };
    if cond.check(target, None).is_none() {
        return Ok(status(StatusCode::PRECONDITION_FAILED));
    }
    // The trash compares the revision, so the conditions still hold when the node goes.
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
    let headers = (
        Conditions::parse(headers),
        single(headers, "overwrite"),
        single(headers, "depth"),
    );
    let (Ok(cond), Ok(overwrite), Ok(depth)) = headers else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    // `T` or `F` (RFC 4918, section 10.6). Another value is refused: it may mean "do not overwrite".
    let overwrite = match overwrite {
        None => true,
        Some(v) if v.eq_ignore_ascii_case("t") => true,
        Some(v) if v.eq_ignore_ascii_case("f") => false,
        Some(_) => return Ok(status(StatusCode::BAD_REQUEST)),
    };
    let depth_zero = match depth {
        None => false,
        Some(d) if d.eq_ignore_ascii_case("infinity") => false,
        Some("0") if !is_move => true,
        Some(_) => return Ok(status(StatusCode::BAD_REQUEST)),
    };
    if is_root(path) && is_move {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    if is_root(&dest) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let node = resolve(s, ctx, path).await?;
    let (parent, name) = match resolve_parent(s, ctx, &dest).await {
        Ok(v) => v,
        // The parent of the destination does not exist (RFC 4918: 409).
        Err(e) if not_found(&e) => return Ok(status(StatusCode::CONFLICT)),
        Err(e) => return Err(e),
    };
    let existing = match resolve(s, ctx, &dest).await {
        Ok(n) => Some(n),
        Err(e) if not_found(&e) => None,
        Err(e) => return Err(e),
    };
    // Onto itself (RFC 4918, sections 9.8.5 and 9.9.4). Names are unique without regard to case, so
    // a MOVE of `a.txt` to `A.txt` finds the node itself too: that is a rename.
    if existing.as_ref().is_some_and(|n| n.id == node.id) {
        let same = name == node.name || validate_name(&name).is_ok_and(|n| n == node.name);
        if same || !is_move {
            return Ok(status(StatusCode::FORBIDDEN));
        }
    }
    let existing = existing.filter(|n| n.id != node.id);
    // Not into itself or its own subtree (checked before anything changes).
    if node.id == parent.id || s.nodes.ancestors(ctx, parent.id).await?.contains(&node.id) {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let target = At {
        path,
        node: Some(&node),
    };
    let destination = At {
        path: &dest,
        node: existing.as_ref(),
    };
    let Some(needs) = cond.check(target, Some(destination)) else {
        return Ok(status(StatusCode::PRECONDITION_FAILED));
    };
    if existing.is_some() && !overwrite {
        return Ok(status(StatusCode::PRECONDITION_FAILED));
    }

    if let Some(old) = existing
        .as_ref()
        .filter(|o| o.kind == NodeKind::File && node.kind == NodeKind::File)
    {
        let old = old.clone();
        return file_over_file(s, ctx, spool_dir, spool, &node, old, is_move, needs).await;
    }

    // Check every right and every precondition before the trash, so a refused request changes
    // nothing.
    check_rights(s, ctx, &node, &parent, is_move).await?;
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
        // MOVE always compares the revision of the source, and COPY when a condition needs it.
        source: needs.target.then_some(node.revision),
    };
    let result = run(s, ctx, &node, to, is_move, depth_zero).await;
    if let Err(e) = result {
        if let Some(old) = trashed {
            // A failed overwrite deletes nothing.
            put_back(s, ctx, &old).await;
        }
        // Somebody else made the destination meanwhile.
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
    /// The revision of the source that a COPY must copy.
    source: Option<i64>,
}

/// Takes a node that this request trashed out of the trash again.
async fn put_back(s: &Services, ctx: &Context, old: &Node) {
    let req = RestoreRequest {
        parent_id: None,
        on_conflict: OnConflict::Fail,
        if_revision: Some(old.revision),
    };
    if let Err(e) = s.nodes.restore(ctx, old.id, req).await {
        tracing::error!(error = %e, node = %old.id, "webdav: cannot restore a node of a failed request");
    }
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
        source,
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
        // Nothing of the source is copied, so no revision of it has to be compared.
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
                source,
            )
            .await?;
    }
    Ok(())
}

/// MOVE or COPY of the file `node` onto the existing file `old`: the content of `node` becomes
/// a new head version of `old`; MOVE then trashes `node`.
///
/// With a condition on the source, MOVE trashes it first, because only the trash compares its
/// revision in the step that changes something, and takes it out again when the save fails. Without
/// one, the save comes first: a server that stops in between leaves two files, and not one in the
/// trash.
#[allow(clippy::too_many_arguments)]
async fn file_over_file(
    s: &Services,
    ctx: &Context,
    spool_dir: Option<PathBuf>,
    spool: Arc<SpoolBudget>,
    node: &Node,
    old: Node,
    is_move: bool,
    needs: Held,
) -> ruum_core::Result<Response<Body>> {
    // `view` on the source is checked by `resolve`.
    require(s, ctx, &old, Permission::Edit).await?;
    if is_move {
        require(s, ctx, node, Permission::Manage).await?;
    }
    let limits = upload_limits(s, ctx).await;
    let size = node.size_bytes.max(0) as u64;
    let old_size = old.size_bytes.max(0) as u64;
    let hold = Hold {
        revision: needs.destination.then_some(old.revision),
        ..Hold::default()
    };
    let refused = |e| {
        let failed = hold.failed().then_some(StatusCode::PRECONDITION_FAILED);
        Ok(status(failed.unwrap_or_else(|| fs_status(e))))
    };
    let read = match limits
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
                hold: hold.clone(),
            };
            copy_content(s, ctx, node, old, opts).await
        }
        Err(e) => Err(e),
    };
    let mut content = match read {
        Ok(w) => w,
        Err(e) => return refused(e),
    };
    // A save can change the content of a version (design 5.3), so what was read is the content of
    // `node` only when its revision is still the same.
    if (is_move || needs.target) && s.nodes.get(ctx, node.id).await?.revision != node.revision {
        return Ok(status(StatusCode::PRECONDITION_FAILED));
    }
    let trashed = if is_move && needs.target {
        Some(
            s.nodes
                .trash(ctx, node.id, Some(node.revision))
                .await?
                .value,
        )
    } else {
        None
    };
    if let Err(e) = content.commit().await {
        if let Some(node) = trashed {
            put_back(s, ctx, &node).await;
        }
        return refused(e);
    }
    if is_move && trashed.is_none() {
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
