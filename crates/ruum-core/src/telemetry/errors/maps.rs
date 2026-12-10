//! Version 3 source maps from the deployment's private, content-addressed archive.
//! Only the generated coordinates and source names survive parsing. No sourcesContent,
//! remote references, embedded data URLs, or source file contents enter telemetry.

use super::*;
use crate::apps::{archive, deployments::Glob, plan::AppPlanLimits, store::DeploymentRow};
use crate::blobs::{Hash, Manifest, ManifestFormat};
use serde::Deserialize;

const MAX_MAP_BYTES: usize = 2 * 1024 * 1024;
const MAX_SEGMENTS: usize = 64_000;

#[derive(Default)]
pub(super) struct Maps {
    files: HashMap<String, Map>,
}

#[derive(Deserialize)]
struct Document {
    version: u32,
    file: Option<String>,
    sources: Vec<String>,
    #[serde(rename = "sourceRoot", default)]
    root: Option<String>,
    #[serde(default)]
    names: Vec<String>,
    mappings: String,
}

struct Segment {
    line: u32,
    col: u32,
    original: Option<(usize, u32, u32, Option<usize>)>,
}

struct Map {
    sources: Vec<String>,
    names: Vec<String>,
    segments: Vec<Segment>,
}

fn vlq(bytes: &mut std::str::Bytes<'_>) -> Option<i64> {
    let mut value = 0i64;
    for shift in (0..35).step_by(5) {
        let c = bytes.next()?;
        let digit = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        value |= i64::from(digit & 31) << shift;
        if digit < 32 {
            return Some(if value & 1 == 0 {
                value >> 1
            } else {
                -(value >> 1)
            });
        }
    }
    None
}

impl Map {
    fn parse(mut doc: Document, budget: usize) -> Option<Self> {
        if doc.version != 3
            || doc.root.as_ref().is_some_and(|s| s.len() > 300)
            || doc.sources.len() > 8192
            || doc.names.len() > MAX_SEGMENTS
        {
            return None;
        }
        // Resolve paths lexically. A map's source strings never name local files to open.
        let mut remaining = MAX_MAP_BYTES;
        for source in &mut doc.sources {
            let path = match &doc.root {
                Some(root) if !source.contains("://") && !source.starts_with('/') => {
                    format!("{}/{}", root.trim_end_matches('/'), source)
                }
                _ => std::mem::take(source),
            };
            let mut parts = Vec::new();
            for component in path
                .trim_start_matches("webpack://")
                .trim_start_matches("file://")
                .split('/')
            {
                match component {
                    "." | "" => {}
                    ".." => {
                        parts.pop();
                    }
                    part => parts.push(part),
                }
            }
            *source = parts.join("/");
            remaining = remaining.checked_sub(source.len())?;
        }
        let mut segments = Vec::new();
        let (mut source, mut line, mut col, mut name) = (0i64, 0i64, 0i64, 0i64);
        for (generated_line, encoded) in doc.mappings.split(';').enumerate() {
            let mut generated_col = 0i64;
            for seg in encoded.split(',').filter(|s| !s.is_empty()) {
                if segments.len() >= budget {
                    return None;
                }
                let mut bytes = seg.bytes();
                let delta = vlq(&mut bytes)?;
                if delta < 0 {
                    return None;
                }
                generated_col += delta;
                let original = if bytes.len() == 0 {
                    None
                } else {
                    source += vlq(&mut bytes)?;
                    line += vlq(&mut bytes)?;
                    col += vlq(&mut bytes)?;
                    let index = usize::try_from(source).ok()?;
                    doc.sources.get(index)?;
                    let function = if bytes.len() == 0 {
                        None
                    } else {
                        name += vlq(&mut bytes)?;
                        let index = usize::try_from(name).ok()?;
                        doc.names.get(index)?;
                        Some(index)
                    };
                    if bytes.len() != 0 {
                        return None;
                    }
                    Some((
                        index,
                        u32::try_from(line).ok()?.checked_add(1)?,
                        u32::try_from(col).ok()?.checked_add(1)?,
                        function,
                    ))
                };
                segments.push(Segment {
                    line: generated_line as u32 + 1,
                    col: u32::try_from(generated_col).ok()?.checked_add(1)?,
                    original,
                });
            }
        }
        Some(Self {
            sources: doc.sources,
            names: doc.names,
            segments,
        })
    }
}

impl Maps {
    pub(super) async fn load(
        s: &crate::Services,
        dep: &DeploymentRow,
        slots: Arc<tokio::sync::Semaphore>,
    ) -> Result<Self> {
        let Some(manifest) = &dep.manifest else {
            return Ok(Self::default());
        };
        let Some(pattern) = manifest
            .pointer("/telemetry/source_maps")
            .and_then(Value::as_str)
        else {
            return Ok(Self::default());
        };
        let glob = Glob::new(pattern);
        let root = manifest
            .pointer("/static/root")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_matches('/')
            .trim_start_matches("./")
            .to_owned();
        let limits = archive::Limits::of(&AppPlanLimits::of(crate::tenants::Plan::Team));
        let m = Manifest::decode(ManifestFormat::ChunksV1, &dep.archive.chunks)?;
        if m.size > limits.max_total_bytes
            || m.size != dep.archive.size as u64
            || m.content_hash.0 != dep.archive.content_hash
        {
            return Err(crate::Error::Internal(
                "invalid private deployment archive".into(),
            ));
        }
        let slot = slots
            .acquire_owned()
            .await
            .map_err(|_| crate::Error::Internal("source map reader stopped".into()))?;
        let mut data = Vec::new();
        for c in m.chunks {
            let b = s.blobs.get_chunk(dep.tenant_id, c.hash).await?;
            if data.len().saturating_add(b.len()) > m.size as usize || Hash::of(&b) != c.hash {
                return Err(crate::Error::Internal(
                    "invalid private archive chunk".into(),
                ));
            }
            data.extend_from_slice(&b);
        }
        tokio::task::spawn_blocking(move || {
            // Cancellation of the request must not release the archive budget while inflating.
            let _slot = slot;
            if data.len() as u64 != m.size || Hash::of(&data) != m.content_hash {
                return Err(crate::Error::Internal(
                    "invalid private deployment archive".into(),
                ));
            }
            let unpacked = archive::unpack(&data, &limits).map_err(|e| e.into_error())?;
            let mut maps = Maps::default();
            let mut bytes = MAX_MAP_BYTES;
            let mut budget = MAX_SEGMENTS;
            let mut source_bytes = MAX_MAP_BYTES;
            for entry in unpacked.entries.iter().filter(|e| glob.matches(&e.name)) {
                if entry.data.len() > bytes {
                    continue;
                }
                bytes -= entry.data.len();
                let Ok(doc) = serde_json::from_slice::<Document>(&entry.data) else {
                    continue;
                };
                let relative = entry
                    .name
                    .strip_prefix(&format!("{root}/"))
                    .unwrap_or(&entry.name);
                let file = match &doc.file {
                    Some(f) if !f.contains('/') => relative
                        .rsplit_once('/')
                        .map_or_else(|| f.clone(), |(dir, _)| format!("{dir}/{f}")),
                    Some(f) => f.trim_start_matches("./").to_owned(),
                    None => relative.strip_suffix(".map").unwrap_or(relative).to_owned(),
                };
                if let Some(map) = Map::parse(doc, budget) {
                    let size: usize = map.sources.iter().map(String::len).sum();
                    if size > source_bytes {
                        continue;
                    }
                    source_bytes -= size;
                    budget -= map.segments.len();
                    maps.files.insert(file, map);
                }
            }
            Ok(maps)
        })
        .await
        .map_err(|_| crate::Error::Internal("source map reader stopped".into()))?
    }

    pub(super) fn resolve(&self, frame: &Frame) -> Option<Frame> {
        let map = self.files.get(frame.file.trim_start_matches('/'))?;
        let at = (frame.line, frame.column);
        let i = map.segments.partition_point(|s| (s.line, s.col) <= at);
        let seg = map.segments.get(i.checked_sub(1)?)?;
        if seg.line != frame.line {
            return None;
        }
        let (src, line, column, name) = seg.original?;
        Some(Frame {
            file: clean_file(&map.sources[src])?,
            line,
            column,
            function: name
                .and_then(|n| clean_function(&map.names[n]))
                .or_else(|| frame.function.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v3_coordinates_and_unmapped_ranges() {
        let doc = serde_json::from_str(include_str!("fixture.map")).unwrap();
        let maps = Maps {
            files: HashMap::from([("bundle.js".into(), Map::parse(doc, 20).unwrap())]),
        };
        let mut f = parse_frame(
            "at a (https://example.test/bundle.js?:1:7)",
            Some("example.test"),
        )
        .unwrap();
        let m = maps.resolve(&f).unwrap();
        assert_eq!(
            (m.file.as_str(), m.line, m.column, m.function.as_deref()),
            ("src/orders.ts", 42, 3, Some("save"))
        );
        f.column = 11;
        assert!(maps.resolve(&f).is_none());
    }
}
