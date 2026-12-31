//! The chunked upload (`POST /v1/uploads`, design section 5.1): the CLI cuts the file with
//! FastCDC (the parameter set from `GET /v1/uploads/params`), hashes each chunk and the whole
//! content with BLAKE3, creates the upload, sends only the chunks the server does not have
//! (`missing`), and completes it. Files of any size work; equal chunks are sent once.

use crate::client::{Body, Client};
use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// The lowest `min_size` that the CLI accepts. The cutter itself allows less, but smaller chunks
/// only make the list of chunks long.
const MIN_CHUNK_SIZE: usize = 1024;

/// Checks the chunking sizes of the server: in order, even, and inside the limits of the cutter
/// (`fastcdc::v2020`), which accepts no others.
fn check_chunking_bounds(min: usize, avg: usize, max: usize) -> Result<()> {
    use fastcdc::v2020::{AVERAGE_MAX, MAXIMUM_MAX, MINIMUM_MAX};
    let in_limits =
        (MIN_CHUNK_SIZE..=MINIMUM_MAX).contains(&min) && avg <= AVERAGE_MAX && max <= MAXIMUM_MAX;
    let even = [min, avg, max].iter().all(|n| n.is_multiple_of(2));
    if !in_limits || !even || !(min < avg && avg < max) {
        bail!(
            "the server returned unsupported chunking sizes (min={min}, avg={avg}, max={max})\nhint: update the ruum CLI"
        );
    }
    Ok(())
}

/// One chunk of the local file.
struct Chunk {
    offset: u64,
    size: usize,
    hash: String,
}

/// The result of an upload.
pub struct Uploaded {
    /// The `ContentWrite` answer of `completeUpload` (node, version, change).
    pub write: Value,
    pub size: u64,
    pub chunks: usize,
    /// The chunks that were sent (the server had the others).
    pub sent: usize,
}

/// Uploads `local` to `target` (an `UploadTarget` of the contract).
pub async fn upload_file(c: &mut Client, local: &Path, target: Value) -> Result<Uploaded> {
    let meta = std::fs::metadata(local).with_context(|| format!("read {}", local.display()))?;
    if !meta.is_file() {
        bail!("{}: not a file", local.display());
    }
    let size = meta.len();
    let (id, min, avg, max) = chunking_params(c, size).await?;
    let (chunks, content_hash) = cut(local, min, avg, max)?;
    let (upload_id, missing) = start_upload(c, target, id, size, content_hash, &chunks).await?;

    let mut sent = HashSet::new();
    let mut file = std::fs::File::open(local)?;
    for chunk in &chunks {
        if !missing.contains(&chunk.hash) || sent.contains(&chunk.hash) {
            continue;
        }
        let mut buf = vec![0u8; chunk.size];
        file.seek(SeekFrom::Start(chunk.offset))?;
        file.read_exact(&mut buf)?;
        put_chunk_or_abort(c, &upload_id, &chunk.hash, buf).await?;
        sent.insert(chunk.hash.clone());
    }
    complete_upload(c, &upload_id, size, chunks.len(), sent.len()).await
}

/// Uploads `bytes` from memory to `target` (an `UploadTarget` of the contract).
pub async fn upload_bytes(c: &mut Client, bytes: &[u8], target: Value) -> Result<Uploaded> {
    let size = bytes.len() as u64;
    let (id, min, avg, max) = chunking_params(c, size).await?;
    let (chunks, content_hash) = cut_bytes(bytes, min, avg, max)?;
    let (upload_id, missing) = start_upload(c, target, id, size, content_hash, &chunks).await?;

    let mut sent = HashSet::new();
    for chunk in &chunks {
        if !missing.contains(&chunk.hash) || sent.contains(&chunk.hash) {
            continue;
        }
        let start = chunk.offset as usize;
        let end = start + chunk.size;
        let buf = bytes[start..end].to_vec();
        put_chunk_or_abort(c, &upload_id, &chunk.hash, buf).await?;
        sent.insert(chunk.hash.clone());
    }
    complete_upload(c, &upload_id, size, chunks.len(), sent.len()).await
}

async fn chunking_params(c: &mut Client, size: u64) -> Result<(String, usize, usize, usize)> {
    let params = c
        .get("/v1/uploads/params", &[("size", size.to_string())])
        .await?;
    let id = params["id"]
        .as_str()
        .ok_or_else(|| anyhow!("the chunking parameters have no id"))?
        .to_string();
    let algorithm = params["algorithm"].as_str().unwrap_or_default();
    if algorithm != "fastcdc-2020" {
        bail!(
            "the server asks for chunking {algorithm}, which this CLI does not know\nhint: update the ruum CLI"
        );
    }
    let num = |k: &str| -> Result<usize> {
        params[k]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| anyhow!("the chunking parameters have no {k}"))
    };
    let min = num("min_size")?;
    let avg = num("avg_size")?;
    let max = num("max_size")?;
    check_chunking_bounds(min, avg, max)?;
    Ok((id, min, avg, max))
}

async fn start_upload(
    c: &mut Client,
    target: Value,
    chunking_id: String,
    size: u64,
    content_hash: String,
    chunks: &[Chunk],
) -> Result<(String, HashSet<String>)> {
    let mut body = target;
    body["chunking"] = Value::String(chunking_id);
    body["size"] = json!(size);
    body["content_hash"] = Value::String(content_hash);
    body["chunks"] = Value::Array(
        chunks
            .iter()
            .map(|c| json!({"hash": c.hash, "size": c.size}))
            .collect(),
    );
    let upload = c.post("/v1/uploads", body).await?;
    let upload_id = upload["id"]
        .as_str()
        .ok_or_else(|| anyhow!("the upload has no id"))?
        .to_string();
    let missing: HashSet<String> = upload["missing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h.as_str().map(str::to_string))
        .collect();
    Ok((upload_id, missing))
}

async fn put_chunk_or_abort(
    c: &mut Client,
    upload_id: &str,
    hash: &str,
    buf: Vec<u8>,
) -> Result<()> {
    let r = c
        .send(
            Method::PUT,
            &format!("/v1/uploads/{upload_id}/chunks/{hash}"),
            &[],
            Body::Bytes(buf),
            &[],
        )
        .await;
    if let Err(e) = r {
        // Leave no open upload behind.
        let _ = c
            .send(
                Method::DELETE,
                &format!("/v1/uploads/{upload_id}"),
                &[],
                Body::None,
                &[],
            )
            .await;
        return Err(e);
    }
    Ok(())
}

async fn complete_upload(
    c: &mut Client,
    upload_id: &str,
    size: u64,
    chunks: usize,
    sent: usize,
) -> Result<Uploaded> {
    let write = c
        .json(
            Method::POST,
            &format!("/v1/uploads/{upload_id}/complete"),
            &[],
            Body::None,
        )
        .await?;
    Ok(Uploaded {
        write,
        size,
        chunks,
        sent,
    })
}

/// Cuts the file into chunks and hashes them and the whole content.
fn cut(local: &Path, min: usize, avg: usize, max: usize) -> Result<(Vec<Chunk>, String)> {
    let file = std::fs::File::open(local).with_context(|| format!("read {}", local.display()))?;
    cut_reader(file, min, avg, max).map_err(|e| anyhow!("read {}: {e}", local.display()))
}

/// Cuts in-memory bytes into chunks and hashes them and the whole content.
fn cut_bytes(bytes: &[u8], min: usize, avg: usize, max: usize) -> Result<(Vec<Chunk>, String)> {
    cut_reader(std::io::Cursor::new(bytes), min, avg, max)
        .map_err(|e| anyhow!("chunk archive bytes: {e}"))
}

fn cut_reader<R: std::io::Read>(
    reader: R,
    min: usize,
    avg: usize,
    max: usize,
) -> Result<(Vec<Chunk>, String)> {
    check_chunking_bounds(min, avg, max)?;
    let mut whole = blake3::Hasher::new();
    let mut chunks = Vec::new();
    for c in fastcdc::v2020::StreamCDC::new(reader, min, avg, max) {
        let c = c.map_err(|e| anyhow!("{e}"))?;
        whole.update(&c.data);
        chunks.push(Chunk {
            offset: c.offset,
            size: c.length,
            hash: blake3::hash(&c.data).to_hex().to_string(),
        });
    }
    Ok((chunks, whole.finalize().to_hex().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cover_the_file_and_hash_it() {
        let dir = std::env::temp_dir().join(format!("ruum-cli-cut-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("data.bin");
        let data: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        std::fs::write(&p, &data).unwrap();
        let (chunks, hash) = cut(&p, 16 * 1024, 32 * 1024, 64 * 1024).unwrap();
        assert!(chunks.len() > 2);
        assert_eq!(chunks.iter().map(|c| c.size).sum::<usize>(), data.len());
        assert_eq!(hash, blake3::hash(&data).to_hex().to_string());
        let (mem_chunks, mem_hash) = cut_bytes(&data, 16 * 1024, 32 * 1024, 64 * 1024).unwrap();
        assert_eq!(mem_hash, hash);
        assert_eq!(mem_chunks.len(), chunks.len());
        let first = &chunks[0];
        assert_eq!(
            first.hash,
            blake3::hash(&data[..first.size]).to_hex().to_string()
        );
        std::fs::remove_dir_all(&dir).unwrap();
        // An empty file has no chunks.
        let e = dir.with_extension("empty");
        std::fs::write(&e, b"").unwrap();
        let (chunks, hash) = cut(&e, 16 * 1024, 32 * 1024, 64 * 1024).unwrap();
        assert!(chunks.is_empty());
        assert_eq!(hash, blake3::hash(b"").to_hex().to_string());
        std::fs::remove_file(&e).unwrap();
    }

    #[test]
    fn chunking_bounds_refuse_invalid_and_oversized_sizes() {
        check_chunking_bounds(16 * 1024, 32 * 1024, 64 * 1024).unwrap();
        check_chunking_bounds(1024 * 1024, 2 * 1024 * 1024, 4 * 1024 * 1024).unwrap();

        for (min, avg, max) in [
            (0, 32 * 1024, 64 * 1024),
            (64, 256, 512),
            (64 * 1024, 32 * 1024, 16 * 1024),
            (16 * 1024, 16 * 1024, 64 * 1024),
            (16 * 1024, 32 * 1024, 32 * 1024),
            (16 * 1024, 32 * 1024, 128 * 1024 * 1024),
            (2 * 1024 * 1024, 4 * 1024 * 1024, 8 * 1024 * 1024),
            (1024 * 1024, 8 * 1024 * 1024, 16 * 1024 * 1024),
            (16 * 1024 + 1, 32 * 1024, 64 * 1024),
        ] {
            assert!(
                check_chunking_bounds(min, avg, max).is_err(),
                "expected error for ({min}, {avg}, {max})"
            );
            assert!(
                cut_reader(std::io::Cursor::new(b"hello"), min, avg, max).is_err(),
                "cut_reader must refuse ({min}, {avg}, {max})"
            );
        }
    }
}
