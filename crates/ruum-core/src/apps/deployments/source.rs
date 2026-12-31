//! Reading the source of a deployment: a file node version (an archive) or a folder that the
//! platform packs (decision 0006-2, review RC-1).
//!
//! A source the caller cannot view, outside an agent's scope or in another tenant fails exactly
//! like a missing node ([`source_not_found`]); a version that is not a version of the file
//! fails exactly like a missing version ([`version_not_found`]). Both errors carry no name and
//! no ID.

use super::super::AppService;
use super::super::archive::{self, Limits};
use super::super::store::{DeploymentSource, SourceFile};
use super::{Packed, SourceRequest};
use crate::actor::Context;
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::NodeId;
use crate::nodes::{ChildOrder, Node, NodeKind, NodeStore};
use crate::paging::PageRequest;
use futures::StreamExt;
use futures::stream::FuturesUnordered;

/// The deepest folder nesting a folder source packs.
const MAX_FOLDER_DEPTH: usize = 32;

/// The most subfolders of a source folder (provisional): a site of 10,000 files has room for a
/// subfolder per ten files. Each subfolder is a read of its own, so 2,000 took over 30 seconds.
pub(crate) const MAX_VISITED_FOLDERS: usize = 1_000;

/// The items that a source folder may hold over the plan's number of files (provisional): room
/// for [`MAX_VISITED_FOLDERS`] subfolders and 4,000 links, apps and empty files.
pub(crate) const EXTRA_VISITED_ITEMS: usize = 5_000;

/// The longest time for reading the tree of one source folder (provisional): so long can one
/// deployment hold a place that others wait for. Measured (`source_times_tests`): 10,000 files in
/// 500 subfolders take 10 to 14 seconds, and up to 25 when all places read such a folder.
pub(crate) const MAX_WALK_TIME: std::time::Duration = std::time::Duration::from_secs(30);

/// The children read at once.
const PAGE: usize = 200;

/// The pages of one source folder that are read at once: most of the time of a read is waits for
/// the permission store. Eight were hardly faster than four, and other requests waited longer.
const PAGES_AT_ONCE: usize = 4;

/// What reading the tree of one source folder may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FolderWalkLimits {
    pub(crate) max_folders: usize,
    pub(crate) max_items: usize,
    pub(crate) max_time: std::time::Duration,
    /// The pages of children read at once.
    pub(crate) pages_at_once: usize,
}

impl FolderWalkLimits {
    pub(crate) fn for_archive(limits: &Limits) -> Self {
        Self {
            max_folders: MAX_VISITED_FOLDERS,
            max_items: usize::try_from(limits.max_files)
                .unwrap_or(usize::MAX)
                .saturating_add(EXTRA_VISITED_ITEMS),
            max_time: MAX_WALK_TIME,
            pages_at_once: PAGES_AT_ONCE,
        }
    }

    /// The most pages of children: one per folder and one per full page of items. A page counts
    /// also when the caller may see none of its items.
    fn max_pages(&self) -> usize {
        (self.max_items / PAGE)
            .saturating_add(self.max_folders)
            .saturating_add(1)
    }
}

/// `422` for a source folder that is over a bound, with the bound in the hint.
fn over_bound(message: String, hint: String) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message).with_hint(hint))
}

/// `503` for a source folder whose tree was not read in time.
fn too_slow() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Unavailable,
            "reading the source folder took too long",
        )
        .with_hint(
            "try again in a moment; for a large folder, pack an archive file and deploy that",
        )
        .with_retry_after(10),
    )
}

/// The bound of pages: it also counts pages whose items the caller may not see, so the answer
/// names no number.
fn too_large_tree() -> Error {
    over_bound(
        "the folder tree is too large to read".into(),
        "deploy a smaller folder, or pack an archive file".into(),
    )
}

fn too_many_items(max: usize) -> Error {
    over_bound(
        format!("the folder has more than {max} items"),
        format!(
            "deploy a folder with at most {max} items (folders, files, links and apps), or pack an archive file"
        ),
    )
}

/// One file of a source folder, before its bytes are read.
pub(super) struct ScannedFile {
    path: String,
    node_id: NodeId,
    head_version: crate::ids::VersionId,
}

/// A checked source whose bytes are not read yet.
pub(super) enum PreparedSource {
    File {
        node_id: NodeId,
        version_id: Option<crate::ids::VersionId>,
    },
    Folder {
        folder_id: NodeId,
        files: Vec<ScannedFile>,
    },
}

/// The answer for a source that the caller cannot use: the same for a missing node, a node of
/// another tenant, a node outside an agent's scope and a node the caller cannot view.
pub fn source_not_found() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::NotFound, "the source node was not found")
            .with_hint("check source.node_id; the caller needs view on the source"),
    )
}

/// The answer for a version that is not a version of the source file.
pub fn version_not_found() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::NotFound, "the source version was not found")
            .with_hint("leave out source.version_id to deploy the head version"),
    )
}

fn too_large(what: &'static str, limit: u64) -> Error {
    archive::Refusal::Limit { what, limit }.into_error()
}

fn wrong_kind(kind: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            format!("the source is not a {kind}"),
        )
        .with_hint("/source/kind")
        .with_details(serde_json::json!({ "pointer": "/source/kind" })),
    )
}

impl AppService {
    /// The source node, with `view` checked; every refusal is [`source_not_found`].
    async fn source_node(&self, ctx: &Context, id: NodeId) -> Result<Node> {
        let d = &self.deps;
        let node = d.nodes.get(ctx, id).await.map_err(|e| match e {
            Error::Api(_) => source_not_found(),
            other => other,
        })?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::View)
            .await
            .map_err(|e| match e {
                Error::Api(_) => source_not_found(),
                other => other,
            })?;
        if node.trashed_at.is_some() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the source is in the trash")
                    .with_hint("restore it first (restoreNode)"),
            ));
        }
        Ok(node)
    }

    /// Reads one file version into memory, at most `max` bytes. `None` for `version` is the
    /// head version. Returns the bytes and the version that was read.
    async fn read_file(
        &self,
        ctx: &Context,
        node: NodeId,
        version: Option<crate::ids::VersionId>,
        max: u64,
    ) -> Result<(Vec<u8>, crate::ids::VersionId)> {
        let content = self
            .deps
            .transfers
            .open_content(ctx, node, version, None)
            .await
            .map_err(|e| match e {
                Error::Api(_) if version.is_some() => version_not_found(),
                Error::Api(_) => source_not_found(),
                other => other,
            })?;
        if content.total_size > max {
            return Err(too_large("archive bytes", max));
        }
        let mut out = Vec::with_capacity(content.total_size as usize);
        let mut body = content.body;
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            if (out.len() + chunk.len()) as u64 > max {
                return Err(too_large("archive bytes", max));
            }
            out.extend_from_slice(&chunk);
        }
        Ok((out, content.version_id))
    }

    /// Checks the source of a request; for a folder, reads its tree in a place for that
    /// ([`DeploySlots::take_folder_scan`](super::DeploySlots::take_folder_scan)). Reads no bytes.
    pub(super) async fn prepare_source(
        &self,
        ctx: &Context,
        req: &SourceRequest,
        limits: &Limits,
        slot: &mut super::TenantDeploySlot,
    ) -> Result<PreparedSource> {
        let node = self.source_node(ctx, req.node_id).await?;
        match req.source_kind() {
            "file" => {
                if node.kind != NodeKind::File {
                    return Err(wrong_kind("file (an archive)"));
                }
                Ok(PreparedSource::File {
                    node_id: node.id,
                    version_id: req.version_id,
                })
            }
            _ => {
                if node.kind != NodeKind::Folder {
                    return Err(wrong_kind("folder"));
                }
                let _place = self.deploy_slots.take_folder_scan(slot).await?;
                let files = scan_folder(
                    &*self.deps.nodes,
                    ctx,
                    &node,
                    limits,
                    FolderWalkLimits::for_archive(limits),
                )
                .await?;
                Ok(PreparedSource::Folder {
                    folder_id: node.id,
                    files,
                })
            }
        }
    }

    /// The archive bytes and the recorded source of a request (with a slot of the process held).
    pub(super) async fn read_prepared_source(
        &self,
        ctx: &Context,
        prepared: PreparedSource,
        limits: &Limits,
    ) -> Result<Packed> {
        match prepared {
            PreparedSource::File {
                node_id,
                version_id,
            } => {
                let (bytes, version) = self
                    .read_file(ctx, node_id, version_id, limits.max_total_bytes)
                    .await?;
                Ok(Packed {
                    source: DeploymentSource {
                        kind: "file".into(),
                        node_id: Some(node_id),
                        version_id: Some(version),
                        files: None,
                    },
                    bytes,
                })
            }
            PreparedSource::Folder { folder_id, files } => {
                self.pack_scanned_folder(ctx, folder_id, &files, limits)
                    .await
            }
        }
    }

    /// Packs the head versions of the files of a folder into a ustar archive, under the limits of
    /// the plan.
    async fn pack_scanned_folder(
        &self,
        ctx: &Context,
        folder_id: NodeId,
        found: &[ScannedFile],
        limits: &Limits,
    ) -> Result<Packed> {
        let mut contents: Vec<(String, Vec<u8>)> = Vec::with_capacity(found.len());
        let mut files = Vec::with_capacity(found.len());
        let mut total: u64 = 0;
        for entry in found {
            let left = limits.max_total_bytes.saturating_sub(total);
            let (bytes, version) = self
                .read_file(
                    ctx,
                    entry.node_id,
                    Some(entry.head_version),
                    left.min(limits.max_entry_bytes),
                )
                .await
                .map_err(|e| match e {
                    // A file that went away between the listing and the read.
                    Error::Api(a) if a.code == ErrorCode::NotFound => Error::Api(
                        ApiError::new(
                            ErrorCode::Conflict,
                            "a file of the folder changed while it was packed",
                        )
                        .with_hint("deploy again"),
                    ),
                    other => other,
                })?;
            total += bytes.len() as u64;
            files.push(SourceFile {
                node_id: entry.node_id,
                version_id: version,
                path: entry.path.clone(),
            });
            contents.push((entry.path.clone(), bytes));
        }
        let refs: Vec<(String, &[u8])> = contents
            .iter()
            .map(|(p, b)| (p.clone(), b.as_slice()))
            .collect();
        let bytes = archive::pack_tar(&refs)?;
        Ok(Packed {
            source: DeploymentSource {
                kind: "folder".into(),
                node_id: Some(folder_id),
                version_id: None,
                files: Some(files),
            },
            bytes,
        })
    }
}

impl SourceRequest {
    fn source_kind(&self) -> &str {
        &self.kind
    }
}

/// The files of a folder and its subfolders, sorted by path. Everything in the tree counts
/// against the bounds of `walk`, also what is not packed; the files that are packed count
/// against `limits` too.
pub(super) async fn scan_folder(
    nodes: &dyn NodeStore,
    ctx: &Context,
    folder: &Node,
    limits: &Limits,
    walk: FolderWalkLimits,
) -> Result<Vec<ScannedFile>> {
    // The walk looks at its time before each read; the timeout ends a read that hangs.
    tokio::time::timeout(walk.max_time, walk_folder(nodes, ctx, folder, limits, walk))
        .await
        .map_err(|_| too_slow())?
}

/// One page of children to read: the folder, its path in the source and where the page starts.
struct FolderPage {
    id: NodeId,
    prefix: String,
    depth: usize,
    cursor: Option<crate::paging::Cursor>,
}

async fn walk_folder(
    nodes: &dyn NodeStore,
    ctx: &Context,
    folder: &Node,
    limits: &Limits,
    walk: FolderWalkLimits,
) -> Result<Vec<ScannedFile>> {
    let mut found: Vec<ScannedFile> = Vec::new();
    let mut waiting: Vec<FolderPage> = vec![FolderPage {
        id: folder.id,
        prefix: String::new(),
        depth: 0,
        cursor: None,
    }];
    let mut declared: u64 = 0;
    let mut visited_folders: usize = 0;
    let mut visited_items: usize = 0;
    let mut pages: usize = 0;
    let started = tokio::time::Instant::now();
    let mut reads = FuturesUnordered::new();
    loop {
        while reads.len() < walk.pages_at_once {
            let Some(mut next) = waiting.pop() else {
                break;
            };
            if started.elapsed() >= walk.max_time {
                return Err(too_slow());
            }
            pages += 1;
            if pages > walk.max_pages() {
                return Err(too_large_tree());
            }
            let request = PageRequest {
                cursor: next.cursor.take(),
                limit: Some(PAGE as u32),
            };
            reads.push(async move {
                let page = nodes
                    .list_children(ctx, next.id, ChildOrder::Name, request)
                    .await?;
                Ok::<_, Error>((next, page))
            });
        }
        let Some(read) = reads.next().await else {
            break;
        };
        let (mut read_folder, page) = read?;
        let (prefix, depth) = (&read_folder.prefix, read_folder.depth);
        for child in page.items {
            visited_items += 1;
            if visited_items > walk.max_items {
                return Err(too_many_items(walk.max_items));
            }
            if child.trashed_at.is_some() {
                continue;
            }
            let path = format!("{prefix}{}", child.name);
            match child.kind {
                NodeKind::Folder => {
                    if depth + 1 > MAX_FOLDER_DEPTH {
                        return Err(Error::Api(
                            ApiError::new(ErrorCode::ValidationFailed, "the folder nests too deep")
                                .with_hint(format!(
                                    "keep the site within {MAX_FOLDER_DEPTH} folder levels"
                                )),
                        ));
                    }
                    visited_folders += 1;
                    if visited_folders > walk.max_folders {
                        let max = walk.max_folders;
                        return Err(over_bound(
                            format!("the folder has more than {max} subfolders"),
                            format!(
                                "deploy a folder with at most {max} subfolders, or pack an archive file"
                            ),
                        ));
                    }
                    waiting.push(FolderPage {
                        id: child.id,
                        prefix: format!("{path}/"),
                        depth: depth + 1,
                        cursor: None,
                    });
                }
                NodeKind::File => {
                    if let Some(head_version) = child.head_version {
                        declared = declared.saturating_add(child.size_bytes.max(0) as u64);
                        if declared > limits.max_total_bytes {
                            return Err(too_large("unpacked bytes", limits.max_total_bytes));
                        }
                        found.push(ScannedFile {
                            path,
                            node_id: child.id,
                            head_version,
                        });
                        if found.len() as u64 > u64::from(limits.max_files) {
                            return Err(too_large("files", u64::from(limits.max_files)));
                        }
                    }
                }
                // Links, typed nodes and files without content are not packed.
                _ => {}
            }
        }
        if page.next_cursor.is_some() {
            read_folder.cursor = page.next_cursor;
            waiting.push(read_folder);
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}
