//! Rules and helpers that the in-memory and the Postgres content stores share: request checks,
//! errors, content streams, content checks and the data of the journal entries.

use super::{
    BlobStore, ByteRange, ChunkRef, ChunkingParams, Hash, MAX_CHUNK_BYTES, Manifest, NewUpload,
    chunking_by_id, chunking_for, manifest_of,
};
use crate::actor::{Context, PrincipalKind};
use crate::authz::Role;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{TenantId, VersionId};
use crate::tenants::limits::Limits;
use crate::versions::{MAX_LABEL_CHARS, Version};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub fn api(code: ErrorCode, message: impl Into<String>, hint: impl Into<String>) -> Error {
    Error::Api(ApiError::new(code, message).with_hint(hint))
}

/// A refusal before the change is stored that the client repairs, and then sends the same request again
/// ([`ApiError::send_again`]).
pub fn send_again(code: ErrorCode, message: impl Into<String>, hint: impl Into<String>) -> Error {
    Error::Api(
        ApiError::new(code, message)
            .with_hint(hint)
            .with_send_again(),
    )
}

pub fn validation(message: impl Into<String>, hint: impl Into<String>) -> Error {
    api(ErrorCode::ValidationFailed, message, hint)
}

pub fn upload_not_found() -> Error {
    api(
        ErrorCode::NotFound,
        "upload not found",
        "only the actor that started an upload can see it; start a new one with POST /v1/uploads",
    )
}

pub fn upload_not_open(status: super::UploadStatus) -> Error {
    api(
        ErrorCode::Conflict,
        format!(
            "the upload is {}",
            serde_json::to_value(status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default()
        ),
        "start a new upload with POST /v1/uploads",
    )
}

pub fn chunk_missing(n: usize) -> Error {
    send_again(
        ErrorCode::ChunkMissing,
        format!("{n} chunk(s) of the upload are not stored yet"),
        format!(
            "upload the {n} chunk(s) in `missing` (GET /v1/uploads/{{upload_id}}), then complete again"
        ),
    )
}

pub fn version_mismatch() -> Error {
    api(
        ErrorCode::VersionMismatch,
        "the head version is no longer `base_version`",
        "read the node again, merge the changes, and upload again with the new head as base_version",
    )
}

pub fn precondition_failed() -> Error {
    api(
        ErrorCode::PreconditionFailed,
        "the head version is not the one in If-Match",
        "read the node again (head_version), merge the changes, and retry with the new version",
    )
}

pub fn version_not_found() -> Error {
    Error::not_found("version")
}

pub fn not_a_file() -> Error {
    validation(
        "the node is not a file",
        "content and versions exist only for files",
    )
}

/// A write of content or versions on a node that is not a file: `409 conflict` for a typed
/// node, whose content changes only through its provider's operations (decision 0004-6;
/// `contracts/providers/README.md`, "Change"), else [`not_a_file`].
pub fn not_a_file_to_write(kind: crate::nodes::NodeKind) -> Error {
    if kind == crate::nodes::NodeKind::Typed {
        api(
            ErrorCode::Conflict,
            "the node is a typed node; its content changes only through its own operations",
            "for a database: updateDatabaseManifest, queryDatabase or a migration",
        )
    } else {
        not_a_file()
    }
}

/// A new file in a parent that is not a folder: `409 conflict` for a typed node (only its own
/// operations make its children, decision 0004-18), else [`not_a_folder`].
pub fn not_a_folder_for(kind: crate::nodes::NodeKind) -> Error {
    if kind == crate::nodes::NodeKind::Typed {
        api(
            ErrorCode::Conflict,
            "the parent is a typed node, not a folder; nothing goes inside it",
            "pass a folder ID as parent_id",
        )
    } else {
        not_a_folder()
    }
}

pub fn not_a_folder() -> Error {
    validation(
        "the parent is not a folder",
        "a new file goes into a folder; pass a folder ID as parent_id",
    )
}

pub fn payload_too_large(max: i64) -> Error {
    api(
        ErrorCode::PayloadTooLarge,
        format!("the file is larger than {max} bytes, the largest file of the plan"),
        "upload a smaller file, or ask the tenant owner about a larger plan",
    )
}

pub fn quota_exceeded() -> Error {
    api(
        ErrorCode::QuotaExceeded,
        "the tenant has no storage left for this file",
        "delete files (and empty the trash), or ask the tenant owner about a larger plan",
    )
}

pub fn range_not_satisfiable(total: u64) -> Error {
    api(
        ErrorCode::RangeNotSatisfiable,
        format!("the range is outside the content ({total} bytes)"),
        "ask for a range inside the content size, or for the whole content",
    )
}

/// Share-link bearers write only through an `edit` link (contract, "Users only"); a `view` or
/// `comment` link gets `user_required`.
pub fn check_link_may_write(ctx: &Context) -> Result<()> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink
        && ctx.scope.as_ref().is_none_or(|s| s.max_role < Role::Edit)
    {
        return Err(Error::user_required());
    }
    Ok(())
}

/// The longest accepted `content_type` header value, in ASCII bytes.
pub const MAX_CONTENT_TYPE_BYTES: usize = 255;

/// Checks an optional `content_type` value: at most [`MAX_CONTENT_TYPE_BYTES`] bytes of printable
/// ASCII (`0x20`–`0x7E`), with no control characters or NUL.
pub fn check_content_type(content_type: Option<&str>) -> Result<()> {
    let Some(ct) = content_type else {
        return Ok(());
    };
    if ct.len() > MAX_CONTENT_TYPE_BYTES || !ct.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Err(validation(
            format!(
                "content_type must be at most {MAX_CONTENT_TYPE_BYTES} printable ASCII characters"
            ),
            "send a valid MIME type such as text/plain or application/octet-stream",
        ));
    }
    Ok(())
}

/// Checks a new upload and returns its chunking parameters: a valid `content_type`, a published
/// `chunking` allowed for `size`, chunk sizes inside the set's bounds (`min_size..=max_size` for
/// every chunk before the last, `1..=max_size` for the last), consistent sizes for repeated
/// hashes, sizes that add up to `size`, and the hash of the empty content for an empty file.
pub fn check_new_upload(req: &NewUpload) -> Result<ChunkingParams> {
    check_content_type(req.content_type.as_deref())?;
    let params = chunking_by_id(&req.chunking).ok_or_else(|| {
        validation(
            format!("the chunking `{}` is not published", req.chunking),
            "get the parameters from GET /v1/uploads/params and cut the file with them",
        )
    })?;
    if params.id == super::SMALL_CHUNKING.id && req.size > super::SMALL_TEXT_BYTES {
        return Err(validation(
            format!(
                "the chunking `{}` is only for files up to {} bytes",
                params.id,
                super::SMALL_TEXT_BYTES
            ),
            "get the parameters for this file size from GET /v1/uploads/params",
        ));
    }
    let max = params.max_size.min(MAX_CHUNK_BYTES);
    let last = req.chunks.len().saturating_sub(1);
    let mut seen: HashMap<Hash, u32> = HashMap::new();
    let mut total: u64 = 0;
    for (i, c) in req.chunks.iter().enumerate() {
        if c.size == 0 || c.size > max {
            return Err(validation(
                format!("a chunk has {} bytes; chunks have 1 to {max} bytes", c.size),
                "cut the file with the published chunking parameters",
            ));
        }
        if i < last && c.size < params.min_size {
            return Err(validation(
                format!(
                    "a non-final chunk has {} bytes; chunks have {} to {max} bytes",
                    c.size, params.min_size
                ),
                "cut the file with the published chunking parameters",
            ));
        }
        if let Some(&prev) = seen.get(&c.hash)
            && prev != c.size
        {
            return Err(validation(
                format!(
                    "chunk {} is listed with different sizes ({prev} and {} bytes)",
                    c.hash.to_hex(),
                    c.size
                ),
                "send each chunk with its exact byte length",
            ));
        }
        seen.insert(c.hash, c.size);
        total = total.checked_add(u64::from(c.size)).ok_or_else(|| {
            validation(
                "the chunk sizes overflow the file size",
                "send every chunk of the file in order",
            )
        })?;
    }
    if total != req.size {
        return Err(validation(
            format!(
                "the chunk sizes add up to {total} bytes, but `size` is {}",
                req.size
            ),
            "send every chunk of the file in order",
        ));
    }
    if req.chunks.is_empty() && req.content_hash != Hash::of(b"") {
        return Err(validation(
            "an empty file must have the BLAKE3 hash of no bytes",
            "content_hash of an empty file is af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        ));
    }
    Ok(params)
}

/// Checks the limits of the plan for content of `new_size` bytes that replaces `old_size` bytes,
/// when the tenant uses `used` bytes now.
pub fn check_limits(limits: &Limits, used: i64, old_size: i64, new_size: u64) -> Result<()> {
    let new_size = i64::try_from(new_size).unwrap_or(i64::MAX);
    if new_size > limits.max_file_bytes {
        return Err(payload_too_large(limits.max_file_bytes));
    }
    check_storage(limits, used, old_size, new_size.max(0) as u64)
}

/// Checks only the storage quota (`403 quota_exceeded`) for content of `new_size` bytes that
/// replaces `old_size` bytes, when the tenant uses `used` bytes now. The commit of a write runs
/// it again under the limit lock (card PLAN-2, `tenants::hold`).
pub fn check_storage(limits: &Limits, used: i64, old_size: i64, new_size: u64) -> Result<()> {
    let new_size = i64::try_from(new_size).unwrap_or(i64::MAX);
    if used.saturating_sub(old_size).saturating_add(new_size) > limits.storage_bytes {
        return Err(quota_exceeded());
    }
    Ok(())
}

/// The distinct hashes of the chunks, in order of first use.
pub fn distinct(chunks: &[ChunkRef]) -> Vec<Hash> {
    let mut seen = HashSet::new();
    chunks
        .iter()
        .map(|c| c.hash)
        .filter(|h| seen.insert(*h))
        .collect()
}

/// Checks a label: at most [`MAX_LABEL_CHARS`] characters, not empty, and no NUL. Returns it
/// trimmed.
pub fn check_label(label: Option<String>) -> Result<Option<String>> {
    match label {
        None => Ok(None),
        Some(l) => {
            let l = l.trim().to_string();
            if l.is_empty() {
                return Err(validation(
                    format!("a label has 1 to {MAX_LABEL_CHARS} characters"),
                    "send a shorter label, or null to remove it",
                ));
            }
            crate::text::check_free_text(&l, "label", "/label", MAX_LABEL_CHARS)?;
            Ok(Some(l))
        }
    }
}

/// Resolves a range against the content size: a start past the end fails with
/// `range_not_satisfiable`; an end past the end is cut to the last byte. A range over the whole
/// content is `None`.
pub fn resolve_range(range: Option<ByteRange>, total: u64) -> Result<Option<ByteRange>> {
    let Some(r) = range else {
        return Ok(None);
    };
    if r.start > r.end || r.start >= total {
        return Err(range_not_satisfiable(total));
    }
    let end = r.end.min(total - 1);
    if r.start == 0 && end == total - 1 {
        return Ok(None);
    }
    Ok(Some(ByteRange {
        start: r.start,
        end,
    }))
}

/// The bytes of the chunks in the range, as a stream that reads one chunk at a time.
pub fn stream_chunks(
    blobs: Arc<dyn BlobStore>,
    tenant: TenantId,
    chunks: Vec<ChunkRef>,
    range: Option<ByteRange>,
) -> BoxStream<'static, Result<Bytes>> {
    let total: u64 = chunks.iter().map(|c| u64::from(c.size)).sum();
    let (start, end) = match range {
        Some(r) => (r.start, r.end + 1),
        None => (0, total),
    };
    let mut offset = 0u64;
    let mut parts = Vec::new();
    for c in chunks {
        let (a, b) = (offset, offset + u64::from(c.size));
        offset = b;
        if b <= start || a >= end {
            continue;
        }
        let from = start.saturating_sub(a) as usize;
        let to = (end.min(b) - a) as usize;
        parts.push((c, from, to));
    }
    stream::unfold(
        (parts.into_iter(), None::<(Hash, Bytes)>),
        move |(mut iter, mut last)| {
            let blobs = blobs.clone();
            async move {
                let (c, from, to) = iter.next()?;
                let data = match &last {
                    Some((h, d)) if *h == c.hash => d.clone(),
                    _ => match blobs.get_chunk(tenant, c.hash).await {
                        Ok(d) => {
                            last = Some((c.hash, d.clone()));
                            d
                        }
                        Err(e) => return Some((Err(e), (iter, last))),
                    },
                };
                if data.len() != c.size as usize {
                    return Some((
                        Err(Error::Internal(format!(
                            "chunk {} has {} bytes, the manifest says {}",
                            c.hash.to_hex(),
                            data.len(),
                            c.size
                        ))),
                        (iter, last),
                    ));
                }
                Some((Ok(data.slice(from..to)), (iter, last)))
            }
        },
    )
    .boxed()
}

/// Reads all chunks of the manifest and checks each chunk hash, each chunk size, and the hash of
/// the whole content. Missing or damaged stored chunks return their hashes for stale-record
/// cleanup and mark the refusal with `send_again`. A size mismatch on an intact stored chunk is a
/// client validation error and returns no hashes to delete.
// `Error` grew by the boxed `details` of step 3 (card W-2s); this pair is on the slow path only.
#[allow(clippy::result_large_err)]
pub async fn verify_content(
    blobs: &dyn BlobStore,
    tenant: TenantId,
    manifest: &Manifest,
) -> std::result::Result<(), (Error, Vec<Hash>)> {
    let present = blobs
        .has_chunks(tenant, &distinct(&manifest.chunks))
        .await
        .map_err(|e| (e, vec![]))?;
    let missing: Vec<Hash> = distinct(&manifest.chunks)
        .into_iter()
        .zip(present)
        .filter(|(_, p)| !p)
        .map(|(h, _)| h)
        .collect();
    if !missing.is_empty() {
        return Err((chunk_missing(missing.len()), missing));
    }
    let mut hasher = blake3::Hasher::new();
    let mut last: Option<(Hash, Bytes)> = None;
    for c in &manifest.chunks {
        let data = match &last {
            Some((h, d)) if *h == c.hash => d.clone(),
            _ => {
                let data = match blobs.get_chunk(tenant, c.hash).await {
                    Ok(d) => d,
                    Err(Error::Api(e)) if e.code == ErrorCode::NotFound => {
                        return Err((chunk_missing(1), vec![c.hash]));
                    }
                    Err(e) => return Err((e, vec![])),
                };
                if Hash::of(&data) != c.hash {
                    return Err((
                        send_again(
                            ErrorCode::HashMismatch,
                            format!("the stored chunk {} does not match", c.hash.to_hex()),
                            "upload the chunk again",
                        ),
                        vec![c.hash],
                    ));
                }
                last = Some((c.hash, data.clone()));
                data
            }
        };
        if data.len() != c.size as usize {
            return Err((
                validation(
                    format!(
                        "chunk {} has {} bytes, the upload says {}",
                        c.hash.to_hex(),
                        data.len(),
                        c.size
                    ),
                    "send each chunk with its exact byte length",
                ),
                vec![],
            ));
        }
        hasher.update(&data);
    }
    if Hash(*hasher.finalize().as_bytes()) != manifest.content_hash {
        return Err((
            api(
                ErrorCode::HashMismatch,
                "the content does not have the hash `content_hash`",
                "hash the whole file with BLAKE3 and start a new upload",
            ),
            vec![],
        ));
    }
    Ok(())
}

/// Checks one uploaded chunk: it is in the upload's list and has that hash and size.
pub fn check_chunk(chunks: &[ChunkRef], hash: Hash, data: &[u8]) -> Result<()> {
    let Some(c) = chunks.iter().find(|c| c.hash == hash) else {
        return Err(validation(
            "the chunk is not in the upload's list",
            "upload only the hashes in `missing`",
        ));
    };
    if Hash::of(data) != hash {
        return Err(api(
            ErrorCode::HashMismatch,
            "the chunk does not have the hash in the URL",
            "hash the chunk with BLAKE3 and send it again",
        ));
    }
    if data.len() != c.size as usize {
        return Err(validation(
            format!(
                "the chunk has {} bytes, the upload says {}",
                data.len(),
                c.size
            ),
            "send the chunk as it was cut",
        ));
    }
    Ok(())
}

/// The distinct chunks of a manifest, in the order of their hashes: the order in which every
/// writer locks `chunks` rows, so two writers never wait for each other.
pub fn distinct_chunks(chunks: &[ChunkRef]) -> Vec<ChunkRef> {
    let mut out = chunks.to_vec();
    out.sort_by_key(|c| c.hash);
    out.dedup_by_key(|c| c.hash);
    out
}

/// The manifest of `data`, cut as `putContent` does it.
pub fn cut_data(data: &Bytes, content_type: Option<&str>) -> Manifest {
    manifest_of(data, chunking_for(data.len() as u64, content_type))
}

/// [`cut_data`] and [`store_missing`] in one step, without the mark that keeps the garbage
/// collection away ([`super::gc`]): only for callers that nothing collects meanwhile (tests).
/// Returns the manifest and the chunks that were stored now.
pub async fn store_data(
    blobs: &dyn BlobStore,
    tenant: TenantId,
    data: &Bytes,
    content_type: Option<&str>,
) -> Result<(Manifest, Vec<ChunkRef>)> {
    let manifest = cut_data(data, content_type);
    let stored = store_missing(blobs, tenant, data, &manifest).await?;
    Ok((manifest, stored))
}

/// Stores the chunks of `manifest` (cut from `data`) that the tenant does not have, and returns
/// them. The caller marks the chunks that have a record before this call, and records all of them
/// after it ([`super::gc`], "Reuse").
pub async fn store_missing(
    blobs: &dyn BlobStore,
    tenant: TenantId,
    data: &Bytes,
    manifest: &Manifest,
) -> Result<Vec<ChunkRef>> {
    let hashes = distinct(&manifest.chunks);
    let have = blobs.has_chunks(tenant, &hashes).await?;
    let mut offset = 0usize;
    let mut stored = Vec::new();
    let mut done = HashSet::new();
    for c in &manifest.chunks {
        let (a, b) = (offset, offset + c.size as usize);
        offset = b;
        let i = hashes.iter().position(|h| *h == c.hash).unwrap_or(0);
        if have[i] || !done.insert(c.hash) {
            continue;
        }
        blobs.put_chunk(tenant, c.hash, data.slice(a..b)).await?;
        stored.push(*c);
    }
    Ok(stored)
}

/// The data of `version.created`.
pub fn version_created_data(v: &Version, previous: Option<VersionId>, coalesced: bool) -> Value {
    json!({
        "version_id": v.id,
        "previous_version_id": previous,
        "size_bytes": v.size_bytes,
        "content_hash": v.content_hash,
        "content_type": v.content_type,
        "coalesced": coalesced,
    })
}

/// The data of `version.restored`.
pub fn version_restored_data(v: &Version, previous: Option<VersionId>) -> Value {
    json!({
        "version_id": v.id,
        "restored_from": v.restored_from,
        "previous_version_id": previous,
    })
}

/// The data of `version.labeled`.
pub fn version_labeled_data(v: VersionId, old: Option<&str>, new: Option<&str>) -> Value {
    json!({ "version_id": v, "old_label": old, "new_label": new })
}

/// The data of `node.created` for a file made by an upload.
pub fn node_created_data(
    parent: crate::ids::NodeId,
    name: &str,
    content_type: Option<&str>,
) -> Value {
    json!({
        "parent_id": parent,
        "name": name,
        "kind": "file",
        "type": content_type,
        "link_kind": null,
        "link_target": null,
    })
}

/// The cursor of a version page: the position after the last version (`created_at`, `id`).
pub fn version_cursor(v: &Version) -> crate::paging::Cursor {
    use base64::Engine as _;
    crate::paging::Cursor(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
            "v1.{}.{}",
            v.created_at.unix_timestamp_nanos(),
            v.id
        )),
    )
}

/// The position of a version cursor. Fails with `bad_request` for a cursor of another kind.
pub fn decode_version_cursor(
    c: &crate::paging::Cursor,
) -> Result<(time::OffsetDateTime, VersionId)> {
    use base64::Engine as _;
    let bad = || {
        api(
            ErrorCode::BadRequest,
            "the cursor is not valid",
            "pass the next_cursor of the last page, or no cursor to start over",
        )
    };
    let text = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c.0.as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(bad)?;
    let mut parts = text.splitn(3, '.');
    if parts.next() != Some("v1") {
        return Err(bad());
    }
    let nanos: i128 = parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    let id: uuid::Uuid = parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .ok()
        .filter(|at| crate::paging::is_row_time(*at))
        .ok_or_else(bad)?;
    Ok((at, VersionId(id)))
}

/// The file name with ` (n)` before the extension, for `on_conflict: rename`: the rule of the
/// nodes area, which also keeps the longest length of a name.
pub fn numbered_name(name: &str, n: u32) -> String {
    crate::nodes::rules::numbered(name, crate::nodes::NodeKind::File, n)
}

/// Whether a save may join the head version (coalescing). A save that names the version it
/// started from (`If-Match`, `base_version`) never does (card FILES-SAFE, FILES-5): a joined save
/// keeps the version ID, so the next save with the same precondition would pass and replace
/// content that its client never saw.
pub fn may_join_head(coalesce: bool, expected: Option<VersionId>) -> bool {
    coalesce && expected.is_none()
}

/// The trash rule of the nodes area for reads of content and versions: a trashed file has left
/// the tree, so only those who may restore it (`manage`, as `NodeStore::get`) read it; everyone
/// else gets `404`, also with `view` or `edit` (security review of 2026-11-06).
pub async fn require_trashed_read(
    authz: &dyn crate::authz::Authz,
    nodes: &dyn crate::nodes::NodeStore,
    ctx: &Context,
    node: crate::ids::NodeId,
    trashed: bool,
) -> Result<()> {
    if !trashed {
        return Ok(());
    }
    crate::authz::require(authz, nodes, ctx, node, Role::Manage)
        .await
        .map_err(|e| match e {
            Error::Api(_) => crate::nodes::rules::node_not_found(),
            other => other,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Card PROVSAFE: a time that no version can have is a bad cursor and never reaches the store.
    #[test]
    fn a_version_cursor_out_of_range_is_refused() {
        use base64::Engine as _;
        let id = VersionId::new();
        let cursor = |at: time::OffsetDateTime| {
            let text = format!("v1.{}.{id}", at.unix_timestamp_nanos());
            crate::paging::Cursor(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text))
        };
        let good = cursor(crate::now());
        assert_eq!(decode_version_cursor(&good).unwrap().1, id);
        for at in [
            time::OffsetDateTime::UNIX_EPOCH - time::Duration::seconds(1),
            time::PrimitiveDateTime::MIN.assume_utc(),
        ] {
            let e = decode_version_cursor(&cursor(at));
            assert!(matches!(e, Err(Error::Api(a)) if a.code == ErrorCode::BadRequest));
        }
    }

    #[test]
    fn ranges_are_resolved_against_the_size() {
        let r = |s, e| Some(ByteRange { start: s, end: e });
        assert_eq!(resolve_range(r(0, 9), 10).unwrap(), None);
        assert_eq!(resolve_range(r(2, 100), 10).unwrap(), r(2, 9));
        assert!(resolve_range(r(10, 12), 10).is_err());
        assert!(resolve_range(r(0, 0), 0).is_err());
        assert_eq!(resolve_range(None, 0).unwrap(), None);
    }

    #[test]
    fn names_are_numbered_before_the_extension() {
        assert_eq!(numbered_name("plan.txt", 2), "plan (2).txt");
        assert_eq!(numbered_name("README", 3), "README (3)");
        assert_eq!(numbered_name(".env", 2), ".env (2)");
    }

    #[test]
    fn numbered_names_keep_the_longest_length() {
        let long = format!("{}.txt", "x".repeat(251));
        let n = numbered_name(&long, 2);
        assert_eq!(n.chars().count(), 255);
        assert!(n.ends_with(" (2).txt"), "{n}");
    }

    #[test]
    fn distinct_chunks_are_in_hash_order() {
        let c = |b: &[u8]| ChunkRef {
            hash: Hash::of(b),
            size: b.len() as u32,
        };
        let d = distinct_chunks(&[c(b"a"), c(b"b"), c(b"a"), c(b"c")]);
        assert_eq!(d.len(), 3);
        assert!(d.windows(2).all(|w| w[0].hash < w[1].hash));
    }

    fn upload_req(chunking: &str, size: u64, chunks: Vec<ChunkRef>) -> NewUpload {
        NewUpload {
            target: super::super::UploadTarget::NewFile {
                parent_id: crate::ids::NodeId::new(),
                name: "f.bin".into(),
                on_conflict: crate::nodes::OnConflict::Fail,
            },
            content_type: Some("text/plain".into()),
            chunking: chunking.into(),
            size,
            content_hash: Hash::of(b"whole"),
            chunks,
        }
    }

    #[test]
    fn check_new_upload_enforces_chunk_bounds_and_consistency() {
        let small = super::super::SMALL_CHUNKING.id.as_ref();
        let default = super::super::DEFAULT_CHUNKING.id.as_ref();
        let min_small = super::super::SMALL_CHUNKING.min_size;
        let min_default = super::super::DEFAULT_CHUNKING.min_size;
        let h1 = Hash::of(b"one");
        let h2 = Hash::of(b"two");

        // Single short final chunk and [min_size, 1] pass.
        assert!(
            check_new_upload(&upload_req(small, 1, vec![ChunkRef { hash: h1, size: 1 }])).is_ok()
        );
        assert!(
            check_new_upload(&upload_req(
                small,
                u64::from(min_small) + 1,
                vec![
                    ChunkRef {
                        hash: h1,
                        size: min_small,
                    },
                    ChunkRef { hash: h2, size: 1 },
                ],
            ))
            .is_ok()
        );
        // Repeated hash with the same size passes.
        assert!(
            check_new_upload(&upload_req(
                small,
                u64::from(min_small) * 2,
                vec![
                    ChunkRef {
                        hash: h1,
                        size: min_small,
                    },
                    ChunkRef {
                        hash: h1,
                        size: min_small,
                    },
                ],
            ))
            .is_ok()
        );
        // Non-final chunk below min_size is refused for both parameter sets.
        let err = check_new_upload(&upload_req(
            small,
            2,
            vec![
                ChunkRef { hash: h1, size: 1 },
                ChunkRef { hash: h2, size: 1 },
            ],
        ))
        .unwrap_err();
        assert_eq!(err.to_api().code, ErrorCode::ValidationFailed);

        let err = check_new_upload(&upload_req(
            default,
            u64::from(min_default),
            vec![
                ChunkRef {
                    hash: h1,
                    size: min_default - 1,
                },
                ChunkRef { hash: h2, size: 1 },
            ],
        ))
        .unwrap_err();
        assert_eq!(err.to_api().code, ErrorCode::ValidationFailed);

        assert!(
            check_new_upload(&upload_req(
                default,
                u64::from(min_default) + 1,
                vec![
                    ChunkRef {
                        hash: h1,
                        size: min_default,
                    },
                    ChunkRef { hash: h2, size: 1 },
                ],
            ))
            .is_ok()
        );

        // SMALL_CHUNKING is refused above SMALL_TEXT_BYTES.
        let max_small = super::super::SMALL_CHUNKING.max_size;
        let over_count = (super::super::SMALL_TEXT_BYTES / u64::from(max_small)) as usize + 1;
        let over_chunks = vec![
            ChunkRef {
                hash: h1,
                size: max_small,
            };
            over_count
        ];
        let err = check_new_upload(&upload_req(
            small,
            over_count as u64 * u64::from(max_small),
            over_chunks,
        ))
        .unwrap_err();
        assert_eq!(err.to_api().code, ErrorCode::ValidationFailed);

        // Duplicate hash with conflicting sizes is refused.
        let err = check_new_upload(&upload_req(
            small,
            u64::from(min_small) * 2 + 1,
            vec![
                ChunkRef {
                    hash: h1,
                    size: min_small,
                },
                ChunkRef {
                    hash: h1,
                    size: min_small + 1,
                },
            ],
        ))
        .unwrap_err();
        assert_eq!(err.to_api().code, ErrorCode::ValidationFailed);
    }

    /// The command line and WebDAV cut with `StreamCDC` and the server itself with [`cut_data`];
    /// the web page's cutter is tested against the same crate (`web/src/test/upload/vectors.ts`).
    #[test]
    fn what_the_clients_cut_passes_check_new_upload() {
        let random = |n: usize| -> Vec<u8> {
            let mut s = 0x9e37_79b9_u32;
            (0..n)
                .map(|_| {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    s as u8
                })
                .collect()
        };
        for p in [super::super::SMALL_CHUNKING, super::super::DEFAULT_CHUNKING] {
            let (min, max) = (p.min_size as usize, p.max_size as usize);
            for n in [0, 1, min - 1, min, min + 1, max, max + 1, 2 * max + min + 1] {
                for data in [random(n), vec![0; n], b"ab\n".repeat(n / 3 + 1)] {
                    let chunks: Vec<ChunkRef> = fastcdc::v2020::StreamCDC::new(
                        std::io::Cursor::new(&data),
                        min,
                        p.avg_size as usize,
                        max,
                    )
                    .map(|c| c.unwrap())
                    .map(|c| ChunkRef {
                        hash: Hash::of(&c.data),
                        size: c.length as u32,
                    })
                    .collect();
                    let mut req = upload_req(p.id.as_ref(), data.len() as u64, chunks);
                    req.content_hash = Hash::of(&data);
                    check_new_upload(&req)
                        .unwrap_or_else(|e| panic!("{} with {n} bytes: {e:?}", p.id));
                    let m = cut_data(&Bytes::from(data), None);
                    let mut req = upload_req(&m.chunking, m.size, m.chunks);
                    req.content_hash = m.content_hash;
                    check_new_upload(&req).unwrap();
                }
            }
        }
    }

    #[test]
    fn check_label_and_content_type_validate_input() {
        assert_eq!(
            check_label(Some("  v1  ".into())).unwrap().as_deref(),
            Some("v1")
        );
        assert_eq!(check_label(None).unwrap(), None);
        for bad in ["", "   ", "v1\0bad", &"a".repeat(MAX_LABEL_CHARS + 1)] {
            assert_eq!(
                check_label(Some(bad.into())).unwrap_err().to_api().code,
                ErrorCode::ValidationFailed,
                "{bad:?}"
            );
        }

        assert!(check_content_type(None).is_ok());
        assert!(check_content_type(Some("text/plain; charset=utf-8")).is_ok());
        assert!(check_content_type(Some(&"a".repeat(MAX_CONTENT_TYPE_BYTES))).is_ok());
        for bad in [
            "text/plain\0",
            "text/plain\r\nx: 1",
            "text/plain\tbad",
            "text/pläin",
            &"a".repeat(MAX_CONTENT_TYPE_BYTES + 1),
        ] {
            assert_eq!(
                check_content_type(Some(bad)).unwrap_err().to_api().code,
                ErrorCode::ValidationFailed,
                "{bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn verify_content_and_stream_chunks_reuse_consecutive_same_hash() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingBlobs {
            inner: super::super::memory::MemoryBlobStore,
            gets: AtomicUsize,
        }

        #[async_trait::async_trait]
        impl BlobStore for CountingBlobs {
            async fn put_chunk(&self, t: TenantId, h: Hash, d: Bytes) -> Result<()> {
                self.inner.put_chunk(t, h, d).await
            }
            async fn get_chunk(&self, t: TenantId, h: Hash) -> Result<Bytes> {
                self.gets.fetch_add(1, Ordering::SeqCst);
                self.inner.get_chunk(t, h).await
            }
            async fn has_chunks(&self, t: TenantId, hs: &[Hash]) -> Result<Vec<bool>> {
                self.inner.has_chunks(t, hs).await
            }
            async fn delete_chunk(&self, t: TenantId, h: Hash) -> Result<()> {
                self.inner.delete_chunk(t, h).await
            }
        }

        let tenant = TenantId::new();
        let piece = Bytes::from_static(b"repeat");
        let h = Hash::of(&piece);
        let blobs = Arc::new(CountingBlobs {
            inner: super::super::memory::MemoryBlobStore::default(),
            gets: AtomicUsize::new(0),
        });
        blobs.put_chunk(tenant, h, piece.clone()).await.unwrap();
        let mut full = Vec::new();
        for _ in 0..5 {
            full.extend_from_slice(&piece);
        }
        let manifest = Manifest {
            format: super::super::ManifestFormat::ChunksV1,
            chunking: super::super::SMALL_CHUNKING.id.to_string(),
            chunks: vec![
                ChunkRef {
                    hash: h,
                    size: piece.len() as u32,
                };
                5
            ],
            size: full.len() as u64,
            content_hash: Hash::of(&full),
        };
        verify_content(&*blobs, tenant, &manifest).await.unwrap();
        assert_eq!(blobs.gets.load(Ordering::SeqCst), 1);

        blobs.gets.store(0, Ordering::SeqCst);
        let mut s = stream_chunks(blobs.clone(), tenant, manifest.chunks, None);
        let mut out = Vec::new();
        while let Some(chunk) = s.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(out, full);
        assert_eq!(blobs.gets.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn verify_content_separates_damaged_chunks_from_size_mismatch() {
        let tenant = TenantId::new();
        let data = Bytes::from_static(b"hello");
        let h = Hash::of(&data);
        let blobs = super::super::memory::MemoryBlobStore::default();
        blobs.put_chunk(tenant, h, data).await.unwrap();

        // Intact chunk with wrong declared size: 422 validation_failed, send_again=false, no delete.
        let wrong_size = Manifest {
            format: super::super::ManifestFormat::ChunksV1,
            chunking: super::super::SMALL_CHUNKING.id.to_string(),
            chunks: vec![ChunkRef { hash: h, size: 6 }],
            size: 6,
            content_hash: Hash::of(b"hello!"),
        };
        let (err, gone) = verify_content(&blobs, tenant, &wrong_size)
            .await
            .unwrap_err();
        let api = err.to_api();
        assert_eq!(api.code, ErrorCode::ValidationFailed);
        assert!(!api.send_again);
        assert!(gone.is_empty());

        // Damaged stored chunk: HashMismatch, send_again=true, hash returned for cleanup.
        blobs
            .put_chunk(tenant, h, Bytes::from_static(b"jello"))
            .await
            .unwrap();
        let ok_manifest = Manifest {
            format: super::super::ManifestFormat::ChunksV1,
            chunking: super::super::SMALL_CHUNKING.id.to_string(),
            chunks: vec![ChunkRef { hash: h, size: 5 }],
            size: 5,
            content_hash: h,
        };
        let (err, gone) = verify_content(&blobs, tenant, &ok_manifest)
            .await
            .unwrap_err();
        let api = err.to_api();
        assert_eq!(api.code, ErrorCode::HashMismatch);
        assert!(api.send_again);
        assert_eq!(gone, vec![h]);
    }
}
