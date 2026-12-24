//! The built-in diff plugins of step 1 (`docs/DESIGN.md`, section 5.4): text, JSON, XML, image
//! and the binary fallback. Each one is a small pipeline: normalise (line endings, sorted keys,
//! attribute order and whitespace), then compare in its own model, then report in the one change
//! model ([`DiffResult`]).
//!
//! The WebAssembly plugin runtime (wasmtime, for third-party plugins) comes later: the
//! [`DiffPlugin`] trait is the border it will implement.

use super::diff::{ContentInfo, DiffChange, DiffChangeKind, DiffPlugin, DiffResult, DiffSummary};
use crate::error::{Error, Result};
use serde_json::Value;
use similar::{Algorithm, DiffOp};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// The most changes a plugin reports; after that the result is `truncated`.
pub const MAX_CHANGES: usize = 1000;
/// The longest `old` or `new` text of one change, in characters.
pub const MAX_TEXT: usize = 2000;
/// How long the text, JSON and XML plugins may compare two contents, all parts together (card
/// FILES-SAFE, FILES-2). After it the plugin ends with what it has and `truncated`. Images have no
/// deadline: [`MAX_PIXELS`] bounds them.
const DIFF_DEADLINE: Duration = Duration::from_secs(2);

// The limits below bound the memory and the time of one diff (card FILES-SAFE, FILES-1 and
// FILES-2). Content over a limit goes to the next plugin of the fallback chain. The numbers are
// provisional, but their memory is measured (`tests::the_cost_of_a_diff_at_the_limits`, 2026-12-23,
// build server, unoptimised build), above the two contents: XML with an attribute on each element
// 172 MiB, images 130 MiB, JSON objects 106 MiB, XML elements 95 MiB, JSON keys 78 MiB, lines of
// text 25 MiB, a result that fills its budget (`MAX_RESULT_BYTES`) 22 MiB and 28 MiB with its JSON
// body. The longest took 5.2 s (images, which have no deadline: their pixels bound them).

/// The most bytes of one version that the text, JSON and XML plugins read. Their models need many
/// times the bytes of the content.
pub const MAX_STRUCTURED_BYTES: u64 = 4 * 1024 * 1024;
/// The most bytes of one version that the image plugin reads.
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// The most lines of both texts together.
const MAX_LINES: usize = 400_000;
/// The most bytes of one changed block (both sides) that gets word changes.
const MAX_WORD_BYTES: usize = 256 * 1024;
/// The most objects of one JSON document (each needs at least one map node of some 600 bytes).
const MAX_JSON_OBJECTS: usize = 50_000;
/// The most values of one JSON document, counted roughly (see [`json_fits`]).
const MAX_JSON_VALUES: usize = 500_000;
/// The deepest XML element. The walk and the drop of the tree use the stack once per level, and a
/// stack overflow ends the whole process, so the parser stops before a deep tree exists.
const MAX_XML_DEPTH: usize = 256;
/// The most elements and attributes of one XML document, together.
const MAX_XML_NODES: usize = 200_000;
/// The most attributes of one XML element (the reader compares each name with all before it).
const MAX_XML_ATTRIBUTES: usize = 256;
/// The longest name in a path, in bytes; a longer one is cut. A path is made for every element, so a
/// very long name would be copied for everything below it.
const MAX_STEP: usize = 256;
/// The longest path of a change, in bytes. Every change has its whole path, so what is nested deeper
/// is left out, and the result is `truncated` when something differs there.
const MAX_PATH: usize = 4 * 1024;
/// The most bytes of all changes of a result together, counted as [`change_bytes`] does: as they are in
/// the JSON body. A result lives longer than the slot of its diff (it waits for a slow client), so its
/// size must not depend on the contents. Provisional.
pub const MAX_RESULT_BYTES: usize = 4 * 1024 * 1024;
/// What one change counts besides its texts: its struct in memory; the names of its fields in JSON are
/// shorter.
const CHANGE_BYTES: usize = std::mem::size_of::<DiffChange>();

/// All built-in plugins.
pub fn builtin() -> Vec<Box<dyn DiffPlugin>> {
    vec![
        Box::new(JsonPlugin),
        Box::new(XmlPlugin),
        Box::new(ImagePlugin),
        Box::new(TextPlugin),
        Box::new(BinaryPlugin),
    ]
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_TEXT {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(MAX_TEXT).collect();
        out.push('…');
        out
    }
}

fn change(kind: DiffChangeKind, path: impl Into<String>) -> DiffChange {
    DiffChange {
        kind,
        path: Some(path.into()),
        label: None,
        old: None,
        new: None,
        change: None,
        detail: Vec::new(),
    }
}

/// A name as a step of a path, cut at [`MAX_STEP`].
fn step_name(name: &str) -> Cow<'_, str> {
    if name.len() <= MAX_STEP {
        return Cow::Borrowed(name);
    }
    let end = (0..=MAX_STEP)
        .rev()
        .find(|i| name.is_char_boundary(*i))
        .unwrap_or(0);
    Cow::Owned(format!("{}…", &name[..end]))
}

/// The bytes of a text inside a JSON string: a control character takes up to six.
fn json_bytes(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

/// What a change counts against [`MAX_RESULT_BYTES`]: never less than its JSON.
fn change_bytes(c: &DiffChange) -> usize {
    let texts = [&c.path, &c.label, &c.old, &c.new, &c.change];
    CHANGE_BYTES
        + texts
            .into_iter()
            .flatten()
            .map(|t| json_bytes(t))
            .sum::<usize>()
        + c.detail.iter().map(change_bytes).sum::<usize>()
}

/// The changes that a plugin found, with its stop rules: enough changes, enough bytes, or no time left.
struct Walk {
    changes: Vec<DiffChange>,
    /// The [`change_bytes`] of `changes`, at most [`MAX_RESULT_BYTES`].
    bytes: usize,
    /// A change had no room: nothing more is added.
    full: bool,
    deadline: Instant,
    steps: u32,
    /// The walk stopped, or left something out, because of a limit.
    truncated: bool,
}

impl Walk {
    fn until(deadline: Instant) -> Self {
        Self {
            changes: Vec::new(),
            bytes: 0,
            full: false,
            deadline,
            steps: 0,
            truncated: false,
        }
    }

    /// Whether the result has room for more. It takes one change more than it keeps, so `result` sees
    /// that something is missing.
    fn has_room(&self) -> bool {
        !self.full && self.changes.len() <= MAX_CHANGES
    }

    /// Adds a change, when its path and the budget of the result allow it. A change that does not fit
    /// with its detail is added without it.
    fn push(&mut self, mut c: DiffChange) {
        if self.full || c.path.as_ref().is_some_and(|p| p.len() > MAX_PATH) {
            self.truncated = true;
            return;
        }
        let mut bytes = change_bytes(&c);
        if self.bytes + bytes > MAX_RESULT_BYTES && !c.detail.is_empty() {
            c.detail = Vec::new();
            self.truncated = true;
            bytes = change_bytes(&c);
        }
        if self.bytes + bytes > MAX_RESULT_BYTES {
            self.full = true;
            self.truncated = true;
            return;
        }
        self.bytes += bytes;
        self.changes.push(c);
    }

    /// Counts one step. `false` ends the walk.
    fn go_on(&mut self) -> bool {
        if !self.has_room() {
            return false;
        }
        self.steps = self.steps.wrapping_add(1);
        if self.steps.is_multiple_of(256) && Instant::now() >= self.deadline {
            self.truncated = true;
            // No later step goes on either.
            self.steps = self.steps.wrapping_sub(1);
            return false;
        }
        true
    }

    fn result(self, plugin: &str) -> DiffResult {
        result(plugin, self.changes, self.truncated)
    }
}

/// The result of a plugin for two equal contents: no change, without a comparison.
pub fn equal_result(plugin: &str) -> DiffResult {
    result(plugin, Vec::new(), false)
}

/// Builds a result from the changes: counts the summary and cuts at [`MAX_CHANGES`].
fn result(plugin: &str, mut changes: Vec<DiffChange>, mut truncated: bool) -> DiffResult {
    if changes.len() > MAX_CHANGES {
        changes.truncate(MAX_CHANGES);
        truncated = true;
    }
    let mut summary = DiffSummary::default();
    for c in &changes {
        match c.kind {
            DiffChangeKind::Insert => summary.inserted += 1,
            DiffChangeKind::Delete => summary.deleted += 1,
            DiffChangeKind::Move => summary.moved += 1,
            DiffChangeKind::Modify | DiffChangeKind::Replace | DiffChangeKind::Format => {
                summary.modified += 1
            }
        }
    }
    DiffResult {
        plugin: plugin.to_string(),
        from: None,
        to: None,
        summary,
        changes,
        render: None,
        truncated,
    }
}

fn mime(info: &ContentInfo<'_>) -> String {
    info.content_type
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn extension(info: &ContentInfo<'_>) -> String {
    info.name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------- text

/// Lines and words. Line endings are normalised (`\r\n` is `\n`).
pub struct TextPlugin;

impl TextPlugin {
    pub const ID: &'static str = "text@1.0.0";
}

fn looks_like_text(head: &[u8]) -> bool {
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // The head may end inside a character.
        Err(e) => e.error_len().is_none() && head.len() - e.valid_up_to() < 4,
    }
}

fn lines_path(start: usize, len: usize) -> String {
    if len <= 1 {
        format!("lines/{}", start + 1)
    } else {
        format!("lines/{}-{}", start + 1, start + len)
    }
}

/// Word changes inside one changed line block. `None` when the block is too large or `deadline`
/// has passed: the change then has no detail.
fn word_detail(old: &str, new: &str, deadline: Instant) -> Option<Vec<DiffChange>> {
    if old.len() + new.len() > MAX_WORD_BYTES || Instant::now() >= deadline {
        return None;
    }
    let diff = similar::TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .deadline(deadline)
        .diff_words(old, new);
    let mut out = Vec::new();
    for op in diff.ops() {
        let (tag, o, n) = op.as_tag_tuple();
        let o: String = o.filter_map(|i| diff.old_slice(i)).collect();
        let n: String = n.filter_map(|i| diff.new_slice(i)).collect();
        let kind = match tag {
            similar::DiffTag::Equal => continue,
            similar::DiffTag::Delete => DiffChangeKind::Delete,
            similar::DiffTag::Insert => DiffChangeKind::Insert,
            similar::DiffTag::Replace => DiffChangeKind::Replace,
        };
        out.push(DiffChange {
            kind,
            path: None,
            label: None,
            old: (!o.is_empty()).then(|| clip(&o)),
            new: (!n.is_empty()).then(|| clip(&n)),
            change: None,
            detail: Vec::new(),
        });
        if out.len() >= 50 {
            break;
        }
    }
    Some(out)
}

/// The lines of a text without their line ends.
fn text_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n')
        .map(|l| l.trim_end_matches('\n'))
        .collect()
}

/// The line diff of two texts. One deadline ([`DIFF_DEADLINE`]) holds for the lines and all word
/// changes together.
pub fn text_diff(plugin: &str, old: &str, new: &str) -> DiffResult {
    text_diff_until(plugin, old, new, Instant::now() + DIFF_DEADLINE)
}

/// [`text_diff`] with its deadline.
fn text_diff_until(plugin: &str, old: &str, new: &str, deadline: Instant) -> DiffResult {
    let old = old.replace("\r\n", "\n");
    let new = new.replace("\r\n", "\n");
    // Compare without the line end, so a missing final newline is not a change of the line.
    let ok = text_lines(&old);
    let nk = text_lines(&new);
    let ops = similar::capture_diff_slices_deadline(Algorithm::Myers, &ok, &nk, Some(deadline));
    let join = |v: &[&str]| v.join("\n");
    let mut w = Walk::until(deadline);
    // Out of time, the search ends with a rougher answer.
    w.truncated = Instant::now() >= deadline;
    for op in ops {
        if !w.has_room() {
            break;
        }
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                let mut c = change(DiffChangeKind::Delete, lines_path(old_index, old_len));
                c.old = Some(clip(&join(&ok[old_index..old_index + old_len])));
                w.push(c);
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                let mut c = change(DiffChangeKind::Insert, lines_path(new_index, new_len));
                c.new = Some(clip(&join(&nk[new_index..new_index + new_len])));
                w.push(c);
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let o = join(&ok[old_index..old_index + old_len]);
                let n = join(&nk[new_index..new_index + new_len]);
                let mut c = change(DiffChangeKind::Modify, lines_path(new_index, new_len));
                match word_detail(&o, &n, deadline) {
                    Some(detail) => c.detail = detail,
                    None => w.truncated = true,
                }
                c.old = Some(clip(&o));
                c.new = Some(clip(&n));
                w.push(c);
            }
        }
    }
    w.result(plugin)
}

impl DiffPlugin for TextPlugin {
    fn id(&self) -> &str {
        Self::ID
    }

    fn max_bytes(&self) -> u64 {
        MAX_STRUCTURED_BYTES
    }

    fn matches(&self, info: &ContentInfo<'_>) -> Option<u32> {
        if crate::blobs::is_text(info.content_type) {
            Some(10)
        } else if looks_like_text(info.head) {
            Some(5)
        } else {
            None
        }
    }

    fn diff(&self, old: &[u8], new: &[u8]) -> Result<DiffResult> {
        let o = std::str::from_utf8(old).map_err(|_| Error::Internal("not UTF-8".into()))?;
        let n = std::str::from_utf8(new).map_err(|_| Error::Internal("not UTF-8".into()))?;
        let lines = |b: &[u8]| b.iter().filter(|c| **c == b'\n').count() + 1;
        if lines(old) + lines(new) > MAX_LINES {
            return Err(Error::Internal("too many lines to compare".into()));
        }
        Ok(text_diff(Self::ID, o, n))
    }
}

// ---------------------------------------------------------------------------- JSON

/// JSON values: keys are compared without regard to order, arrays by position. Paths are
/// `$.key[0].other`.
pub struct JsonPlugin;

impl JsonPlugin {
    pub const ID: &'static str = "json@1.0.0";
}

/// Whether the document is small enough to read into memory, from its bytes alone: a `{` for
/// every object, and a `{`, `[` or `,` for every value. Such bytes inside strings count too, so a
/// document near the limit may be refused (it then gets the text diff).
fn json_fits(bytes: &[u8]) -> bool {
    let (mut objects, mut values) = (0usize, 0usize);
    for b in bytes {
        match b {
            b'{' => {
                objects += 1;
                values += 1;
            }
            b'[' | b',' => values += 1,
            _ => {}
        }
    }
    objects <= MAX_JSON_OBJECTS && values <= MAX_JSON_VALUES
}

fn json_key(path: &str, key: &str) -> String {
    let key = step_name(key);
    let simple = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if simple {
        format!("{path}.{key}")
    } else {
        format!("{path}[{}]", Value::String(key.to_string()))
    }
}

fn json_text(v: &Value) -> String {
    clip(&serde_json::to_string(v).unwrap_or_default())
}

fn json_walk(path: &str, old: &Value, new: &Value, w: &mut Walk) {
    if !w.go_on() {
        return;
    }
    if path.len() > MAX_PATH {
        w.truncated |= old != new;
        return;
    }
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: BTreeMap<&String, ()> = a.keys().chain(b.keys()).map(|k| (k, ())).collect();
            for k in keys.keys() {
                if !w.go_on() {
                    return;
                }
                let p = json_key(path, k);
                match (a.get(*k), b.get(*k)) {
                    (Some(x), Some(y)) => json_walk(&p, x, y, w),
                    (Some(x), None) => {
                        let mut c = change(DiffChangeKind::Delete, p);
                        c.old = Some(json_text(x));
                        w.push(c);
                    }
                    (None, Some(y)) => {
                        let mut c = change(DiffChangeKind::Insert, p);
                        c.new = Some(json_text(y));
                        w.push(c);
                    }
                    (None, None) => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                if !w.go_on() {
                    return;
                }
                let p = format!("{path}[{i}]");
                match (a.get(i), b.get(i)) {
                    (Some(x), Some(y)) => json_walk(&p, x, y, w),
                    (Some(x), None) => {
                        let mut c = change(DiffChangeKind::Delete, p);
                        c.old = Some(json_text(x));
                        w.push(c);
                    }
                    (None, Some(y)) => {
                        let mut c = change(DiffChangeKind::Insert, p);
                        c.new = Some(json_text(y));
                        w.push(c);
                    }
                    (None, None) => {}
                }
            }
        }
        (a, b) if a == b => {}
        (a, b) => {
            let mut c = change(DiffChangeKind::Modify, path);
            c.old = Some(json_text(a));
            c.new = Some(json_text(b));
            w.push(c);
        }
    }
}

impl DiffPlugin for JsonPlugin {
    fn id(&self) -> &str {
        Self::ID
    }

    fn max_bytes(&self) -> u64 {
        MAX_STRUCTURED_BYTES
    }

    fn matches(&self, info: &ContentInfo<'_>) -> Option<u32> {
        let m = mime(info);
        if m == "application/json" || m.ends_with("+json") || extension(info) == "json" {
            return Some(20);
        }
        let first = info.head.iter().find(|b| !b.is_ascii_whitespace());
        (matches!(first, Some(b'{') | Some(b'[')) && looks_like_text(info.head)).then_some(8)
    }

    fn diff(&self, old: &[u8], new: &[u8]) -> Result<DiffResult> {
        let parse = |b: &[u8]| -> Result<Value> {
            if b.iter().all(u8::is_ascii_whitespace) {
                return Ok(Value::Null);
            }
            serde_json::from_slice(b).map_err(|e| Error::Internal(format!("not JSON: {e}")))
        };
        if !json_fits(old) || !json_fits(new) {
            return Err(Error::Internal("too many JSON values to compare".into()));
        }
        let (a, b) = (parse(old)?, parse(new)?);
        let mut w = Walk::until(Instant::now() + DIFF_DEADLINE);
        json_walk("$", &a, &b, &mut w);
        Ok(w.result(Self::ID))
    }
}

// ---------------------------------------------------------------------------- XML

/// XML element trees. Normalised: attributes sorted, whitespace-only text dropped, text
/// trimmed, comments and processing instructions ignored. Children are matched by name and
/// position among the children of the same name. Paths are `/root/item[2]/@id`.
pub struct XmlPlugin;

impl XmlPlugin {
    pub const ID: &'static str = "xml@1.0.0";
}

#[derive(Debug, Default, PartialEq)]
struct Element {
    name: String,
    attrs: BTreeMap<String, String>,
    text: String,
    children: Vec<Element>,
}

/// Reads the element tree. Fails over [`MAX_XML_DEPTH`], [`MAX_XML_NODES`] and
/// [`MAX_XML_ATTRIBUTES`] while it reads: the open elements are in a flat list, so an error here
/// drops no deep tree.
fn parse_xml(bytes: &[u8]) -> Result<Element> {
    use quick_xml::events::Event;
    let bad = |e: &dyn std::fmt::Display| Error::Internal(format!("not XML: {e}"));
    let text = std::str::from_utf8(bytes).map_err(|e| bad(&e))?;
    let mut reader = quick_xml::Reader::from_str(text);
    // The document itself, then the open elements.
    let mut stack: Vec<Element> = vec![Element::default()];
    let mut nodes = 0usize;
    let start = |e: &quick_xml::events::BytesStart<'_>| -> Result<Element> {
        let mut el = Element {
            name: e.name().as_ref().to_string(),
            ..Element::default()
        };
        for a in e.attributes() {
            if el.attrs.len() >= MAX_XML_ATTRIBUTES {
                return Err(bad(&"too many attributes"));
            }
            let a = a.map_err(|e| bad(&e))?;
            let v = a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|v| v.into_owned())
                .unwrap_or_else(|_| a.value.to_string());
            el.attrs.insert(a.key.as_ref().to_string(), v);
        }
        Ok(el)
    };
    loop {
        match reader.read_event().map_err(|e| bad(&e))? {
            Event::Start(e) => {
                let el = start(&e)?;
                nodes += 1 + el.attrs.len();
                if stack.len() > MAX_XML_DEPTH {
                    return Err(bad(&"the elements are nested too deep"));
                }
                stack.push(el);
            }
            Event::Empty(e) => {
                let el = start(&e)?;
                nodes += 1 + el.attrs.len();
                stack.last_mut().expect("stack").children.push(el);
            }
            Event::End(_) => {
                let el = stack.pop().expect("stack");
                if stack.is_empty() {
                    return Err(bad(&"unbalanced end tag"));
                }
                stack.last_mut().expect("stack").children.push(el);
            }
            Event::Text(t) => {
                let raw = t.as_ref().to_string();
                let s = quick_xml::escape::unescape(&raw)
                    .map(|s| s.into_owned())
                    .unwrap_or(raw);
                let s = s.trim();
                if !s.is_empty() {
                    let top = stack.last_mut().expect("stack");
                    if !top.text.is_empty() {
                        top.text.push(' ');
                    }
                    top.text.push_str(s);
                }
            }
            Event::CData(t) => {
                let s = t.as_ref().to_string();
                stack.last_mut().expect("stack").text.push_str(s.trim());
            }
            Event::GeneralRef(r) => {
                let name = r.as_ref().to_string();
                let s = quick_xml::escape::unescape(&format!("&{name};"))
                    .map(|s| s.into_owned())
                    .unwrap_or_default();
                stack.last_mut().expect("stack").text.push_str(&s);
            }
            Event::Eof => break,
            _ => {}
        }
        if nodes > MAX_XML_NODES {
            return Err(bad(&"too many elements"));
        }
    }
    if stack.len() != 1 {
        return Err(bad(&"unclosed element"));
    }
    Ok(stack.pop().expect("stack"))
}

fn xml_summary(e: &Element) -> String {
    let mut s = format!("<{}", e.name);
    for (k, v) in &e.attrs {
        s.push_str(&format!(" {k}=\"{v}\""));
    }
    s.push('>');
    if !e.text.is_empty() {
        s.push_str(&e.text);
    }
    if !e.children.is_empty() {
        s.push_str(&format!("…({} children)", e.children.len()));
    }
    clip(&s)
}

/// The path step of each child: `name` or `name[n]` when the name repeats.
fn steps(children: &[Element]) -> Vec<(String, usize)> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    children
        .iter()
        .map(|c| {
            let n = seen.entry(c.name.as_str()).or_insert(0);
            *n += 1;
            (c.name.clone(), *n)
        })
        .collect()
}

/// How many children have each name.
fn name_counts(children: &[Element]) -> HashMap<&str, usize> {
    let mut out = HashMap::new();
    for c in children {
        *out.entry(c.name.as_str()).or_insert(0) += 1;
    }
    out
}

fn xml_walk(path: &str, a: &Element, b: &Element, w: &mut Walk) {
    if !w.go_on() {
        return;
    }
    if path.len() > MAX_PATH {
        w.truncated |= a != b;
        return;
    }
    let keys: BTreeMap<&String, ()> = a
        .attrs
        .keys()
        .chain(b.attrs.keys())
        .map(|k| (k, ()))
        .collect();
    for k in keys.keys() {
        let p = format!("{path}/@{}", step_name(k));
        match (a.attrs.get(*k), b.attrs.get(*k)) {
            (Some(x), Some(y)) if x != y => {
                let mut c = change(DiffChangeKind::Modify, p);
                c.old = Some(clip(x));
                c.new = Some(clip(y));
                w.push(c);
            }
            (Some(x), None) => {
                let mut c = change(DiffChangeKind::Delete, p);
                c.old = Some(clip(x));
                w.push(c);
            }
            (None, Some(y)) => {
                let mut c = change(DiffChangeKind::Insert, p);
                c.new = Some(clip(y));
                w.push(c);
            }
            _ => {}
        }
    }
    if a.text != b.text {
        let mut c = change(DiffChangeKind::Modify, format!("{path}/text()"));
        c.old = Some(clip(&a.text));
        c.new = Some(clip(&b.text));
        if !a.text.is_empty() && !b.text.is_empty() {
            match word_detail(&a.text, &b.text, w.deadline) {
                Some(detail) => c.detail = detail,
                None => w.truncated = true,
            }
        }
        w.push(c);
    }
    let sa = steps(&a.children);
    let sb = steps(&b.children);
    let index_b: BTreeMap<&(String, usize), usize> =
        sb.iter().enumerate().map(|(i, s)| (s, i)).collect();
    let index_a: BTreeMap<&(String, usize), usize> =
        sa.iter().enumerate().map(|(i, s)| (s, i)).collect();
    let step_path = |(name, n): &(String, usize), count: usize| {
        let name = step_name(name);
        if count > 1 || *n > 1 {
            format!("{path}/{name}[{n}]")
        } else {
            format!("{path}/{name}")
        }
    };
    // Counted once per level: a scan for every child is quadratic in the children (FILES-2).
    let (na, nb) = (name_counts(&a.children), name_counts(&b.children));
    let count = |name: &str| {
        let of = |m: &HashMap<&str, usize>| m.get(name).copied().unwrap_or(0);
        of(&na).max(of(&nb))
    };
    for (i, s) in sa.iter().enumerate() {
        if !w.go_on() {
            return;
        }
        let c = count(&s.0);
        match index_b.get(s) {
            Some(j) => xml_walk(&step_path(s, c), &a.children[i], &b.children[*j], w),
            None => {
                let mut ch = change(DiffChangeKind::Delete, step_path(s, c));
                ch.old = Some(xml_summary(&a.children[i]));
                w.push(ch);
            }
        }
    }
    for (j, s) in sb.iter().enumerate() {
        if !w.go_on() {
            return;
        }
        if !index_a.contains_key(s) {
            let c = count(&s.0);
            let mut ch = change(DiffChangeKind::Insert, step_path(s, c));
            ch.new = Some(xml_summary(&b.children[j]));
            w.push(ch);
        }
    }
}

impl DiffPlugin for XmlPlugin {
    fn id(&self) -> &str {
        Self::ID
    }

    fn max_bytes(&self) -> u64 {
        MAX_STRUCTURED_BYTES
    }

    fn matches(&self, info: &ContentInfo<'_>) -> Option<u32> {
        let m = mime(info);
        let ext = extension(info);
        if m == "application/xml"
            || m == "text/xml"
            || m.ends_with("+xml")
            || matches!(
                ext.as_str(),
                "xml" | "svg" | "xhtml" | "xsd" | "xsl" | "xslt" | "bpmn" | "xliff" | "plist"
            )
        {
            return Some(20);
        }
        let start = info
            .head
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .map(|i| &info.head[i..]);
        start
            .is_some_and(|s| s.starts_with(b"<?xml") && looks_like_text(info.head))
            .then_some(8)
    }

    fn diff(&self, old: &[u8], new: &[u8]) -> Result<DiffResult> {
        let a = parse_xml(old)?;
        let b = parse_xml(new)?;
        let mut w = Walk::until(Instant::now() + DIFF_DEADLINE);
        xml_walk("", &a, &b, &mut w);
        Ok(w.result(Self::ID))
    }
}

// ---------------------------------------------------------------------------- images

/// Pixels: the size, the format, and how many pixels differ, with the box around them.
pub struct ImagePlugin;

impl ImagePlugin {
    pub const ID: &'static str = "image@1.0.0";
}

/// The most pixels the image plugin compares (8 Mi pixels per image: 32 MiB as RGBA). Provisional.
const MAX_PIXELS: u64 = 8 * 1024 * 1024;
/// The most memory one decoder may ask for: 8 bytes per pixel (16 bits per channel) and its own
/// buffers.
const MAX_DECODE_BYTES: u64 = MAX_PIXELS * 8 + 32 * 1024 * 1024;

fn image_reader(
    bytes: &[u8],
    format: image::ImageFormat,
) -> image::ImageReader<std::io::Cursor<&[u8]>> {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits);
    reader
}

impl DiffPlugin for ImagePlugin {
    fn id(&self) -> &str {
        Self::ID
    }

    fn max_bytes(&self) -> u64 {
        MAX_IMAGE_BYTES
    }

    fn matches(&self, info: &ContentInfo<'_>) -> Option<u32> {
        let m = mime(info);
        let by_type = matches!(
            m.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        );
        let by_bytes = image::guess_format(info.head).is_ok_and(|f| {
            matches!(
                f,
                image::ImageFormat::Png
                    | image::ImageFormat::Jpeg
                    | image::ImageFormat::WebP
                    | image::ImageFormat::Gif
            )
        });
        (by_type || by_bytes).then_some(20)
    }

    fn diff(&self, old: &[u8], new: &[u8]) -> Result<DiffResult> {
        let bad = |e: image::ImageError| Error::Internal(format!("not an image: {e}"));
        let fmt_a = image::guess_format(old).map_err(bad)?;
        let fmt_b = image::guess_format(new).map_err(bad)?;
        // The sizes come from the headers: nothing is decoded before they are checked.
        let (wa, ha) = image_reader(old, fmt_a).into_dimensions().map_err(bad)?;
        let (wb, hb) = image_reader(new, fmt_b).into_dimensions().map_err(bad)?;
        let mut changes = Vec::new();
        if fmt_a != fmt_b {
            let mut c = change(DiffChangeKind::Format, "image/format");
            c.change = Some(format!("{fmt_a:?} → {fmt_b:?}").to_lowercase());
            changes.push(c);
        }
        if (wa, ha) != (wb, hb) {
            let mut c = change(DiffChangeKind::Modify, "image/size");
            c.old = Some(format!("{wa}x{ha}"));
            c.new = Some(format!("{wb}x{hb}"));
            changes.push(c);
            return Ok(result(Self::ID, changes, false));
        }
        if u64::from(wa) * u64::from(ha) > MAX_PIXELS {
            return Ok(result(Self::ID, changes, true));
        }
        // One after the other, and without a second copy of an RGBA image.
        let a = image_reader(old, fmt_a).decode().map_err(bad)?.into_rgba8();
        let b = image_reader(new, fmt_b).decode().map_err(bad)?.into_rgba8();
        if a.dimensions() != (wa, ha) || b.dimensions() != (wb, hb) {
            return Err(Error::Internal(
                "not an image: the header has another size".into(),
            ));
        }
        let (mut n, mut x0, mut y0, mut x1, mut y1) = (0u64, u32::MAX, u32::MAX, 0u32, 0u32);
        for (x, y, p) in a.enumerate_pixels() {
            if b.get_pixel(x, y) != p {
                n += 1;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        if n > 0 {
            let total = u64::from(wa) * u64::from(ha);
            let mut c = change(DiffChangeKind::Modify, "image/pixels");
            c.label = Some(format!(
                "{n} of {total} pixels differ ({:.2}%)",
                n as f64 * 100.0 / total as f64
            ));
            c.detail.push(DiffChange {
                kind: DiffChangeKind::Modify,
                path: Some("image/region".into()),
                label: Some("the box around the changed pixels: x,y,width,height".into()),
                old: None,
                new: Some(format!("{x0},{y0},{},{}", x1 - x0 + 1, y1 - y0 + 1)),
                change: None,
                detail: Vec::new(),
            });
            changes.push(c);
        }
        Ok(result(Self::ID, changes, false))
    }
}

// ---------------------------------------------------------------------------- binary

/// The fallback for every content: "the files differ: 2.1 MB → 2.3 MB".
pub struct BinaryPlugin;

impl BinaryPlugin {
    pub const ID: &'static str = "binary@1.0.0";
}

/// A size for people: `512 B`, `2.1 KB`, `2.3 MB`, `1.2 GB` (powers of 1000).
pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// The binary result from the sizes and whether the contents are equal, without the bytes.
pub fn binary_result(old_size: u64, new_size: u64, equal: bool) -> DiffResult {
    let mut changes = Vec::new();
    if !equal {
        let mut c = change(DiffChangeKind::Modify, "content");
        c.label = Some(format!(
            "the files differ: {} → {}",
            human_size(old_size),
            human_size(new_size)
        ));
        c.old = Some(old_size.to_string());
        c.new = Some(new_size.to_string());
        changes.push(c);
    }
    result(BinaryPlugin::ID, changes, false)
}

impl DiffPlugin for BinaryPlugin {
    fn id(&self) -> &str {
        Self::ID
    }

    // The service answers from the sizes and the hashes and does not read the contents for it.
    fn max_bytes(&self) -> u64 {
        u64::MAX
    }

    fn matches(&self, _info: &ContentInfo<'_>) -> Option<u32> {
        Some(0)
    }

    fn diff(&self, old: &[u8], new: &[u8]) -> Result<DiffResult> {
        Ok(binary_result(
            old.len() as u64,
            new.len() as u64,
            old == new,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info<'a>(name: &'a str, ct: Option<&'a str>, head: &'a [u8]) -> ContentInfo<'a> {
        ContentInfo {
            name,
            content_type: ct,
            head,
        }
    }

    #[test]
    fn text_reports_line_changes_with_word_detail() {
        let r = TextPlugin
            .diff(
                b"Intro\nPayment within 30 days.\nEnd\n",
                b"Intro\nPayment within 14 days.\nEnd\nNew line\n",
            )
            .unwrap();
        assert_eq!(r.plugin, "text@1.0.0");
        assert_eq!(r.summary.modified, 1);
        assert_eq!(r.summary.inserted, 1);
        let m = &r.changes[0];
        assert_eq!(m.kind, DiffChangeKind::Modify);
        assert_eq!(m.path.as_deref(), Some("lines/2"));
        assert_eq!(m.old.as_deref(), Some("Payment within 30 days."));
        assert_eq!(m.detail[0].kind, DiffChangeKind::Replace);
        assert_eq!(m.detail[0].old.as_deref(), Some("30"));
        assert_eq!(m.detail[0].new.as_deref(), Some("14"));
        assert_eq!(r.changes[1].path.as_deref(), Some("lines/4"));
    }

    #[test]
    fn text_ignores_line_endings() {
        let r = TextPlugin.diff(b"a\r\nb\r\n", b"a\nb\n").unwrap();
        assert!(r.changes.is_empty());
    }

    #[test]
    fn json_ignores_key_order_and_reports_paths() {
        let r = JsonPlugin
            .diff(
                br#"{"b": 1, "a": {"x": [1, 2]}, "gone": true}"#,
                br#"{"a": {"x": [1, 3, 4]}, "b": 1, "new key": null}"#,
            )
            .unwrap();
        let paths: Vec<_> = r
            .changes
            .iter()
            .map(|c| (c.kind, c.path.clone().unwrap()))
            .collect();
        assert_eq!(
            paths,
            vec![
                (DiffChangeKind::Modify, "$.a.x[1]".to_string()),
                (DiffChangeKind::Insert, "$.a.x[2]".to_string()),
                (DiffChangeKind::Delete, "$.gone".to_string()),
                (DiffChangeKind::Insert, "$[\"new key\"]".to_string()),
            ]
        );
        assert!(JsonPlugin.diff(b"{}", b"not json").is_err());
    }

    #[test]
    fn xml_ignores_attribute_order_and_whitespace() {
        let a = br#"<?xml version="1.0"?><root a="1" b="2"><item id="1">One</item><item id="2">Two</item></root>"#;
        let b = br#"<root b="2" a="1">
            <item id="1">One</item>
            <item id="2">Zwei</item>
            <extra/>
        </root>"#;
        let r = XmlPlugin.diff(a, b).unwrap();
        let paths: Vec<_> = r
            .changes
            .iter()
            .map(|c| (c.kind, c.path.clone().unwrap()))
            .collect();
        assert_eq!(
            paths,
            vec![
                (DiffChangeKind::Modify, "/root/item[2]/text()".to_string()),
                (DiffChangeKind::Insert, "/root/extra".to_string()),
            ]
        );
        assert!(XmlPlugin.diff(b"<a>", b"<a/>").is_err());
    }

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba(f(x, y)));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn image_counts_changed_pixels_and_sizes() {
        let a = png(10, 10, |_, _| [0, 0, 0, 255]);
        let b = png(10, 10, |x, y| {
            if (2..4).contains(&x) && y == 5 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 0, 255]
            }
        });
        assert_eq!(ImagePlugin.matches(&info("a.png", None, &a)), Some(20));
        let r = ImagePlugin.diff(&a, &b).unwrap();
        assert_eq!(r.summary.modified, 1);
        assert_eq!(r.changes[0].detail[0].new.as_deref(), Some("2,5,2,1"));
        let c = png(5, 10, |_, _| [0, 0, 0, 255]);
        let r = ImagePlugin.diff(&a, &c).unwrap();
        assert_eq!(r.changes[0].path.as_deref(), Some("image/size"));
        assert_eq!(r.changes[0].new.as_deref(), Some("5x10"));
    }

    #[test]
    fn binary_is_the_fallback() {
        assert_eq!(BinaryPlugin.matches(&info("x", None, &[0, 1])), Some(0));
        let r = BinaryPlugin.diff(&[0; 2100], &[1; 2300]).unwrap();
        assert_eq!(
            r.changes[0].label.as_deref(),
            Some("the files differ: 2.1 KB → 2.3 KB")
        );
        assert!(
            BinaryPlugin
                .diff(b"same", b"same")
                .unwrap()
                .changes
                .is_empty()
        );
    }

    #[test]
    fn plugins_match_by_type_extension_and_content() {
        assert!(
            TextPlugin
                .matches(&info("a.bin", None, &[0, 1, 2]))
                .is_none()
        );
        assert_eq!(
            TextPlugin.matches(&info("notes", Some("text/plain"), b"hi")),
            Some(10)
        );
        assert_eq!(JsonPlugin.matches(&info("a.json", None, b"{}")), Some(20));
        assert_eq!(XmlPlugin.matches(&info("a.svg", None, b"<svg/>")), Some(20));
        assert_eq!(
            XmlPlugin.matches(&info("a", None, b"<?xml version='1.0'?><a/>")),
            Some(8)
        );
    }

    /// Runs `f` on a thread with the stack of a tokio worker (2 MiB) and returns its time.
    fn on_a_worker_stack(f: impl FnOnce() + Send + 'static) -> Duration {
        let start = Instant::now();
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
        start.elapsed()
    }

    fn nested(depth: usize, text: &str) -> Vec<u8> {
        format!("{}{text}{}", "<a>".repeat(depth), "</a>".repeat(depth)).into_bytes()
    }

    /// Card FILES-SAFE, FILES-1: a deeply nested document is refused while it is read, so the
    /// walk and the drop of the tree never overflow the stack (which ends the process).
    #[test]
    fn deeply_nested_xml_falls_back_and_does_not_overflow_the_stack() {
        on_a_worker_stack(|| {
            let (a, b) = (nested(200_000, "x"), nested(200_000, "y"));
            assert!(XmlPlugin.diff(&a, &b).is_err());
            let r = super::super::diff::DiffRegistry::builtin()
                .diff(&info("x.xml", None, &a[..100]), &a, &b, None)
                .unwrap();
            assert_ne!(r.plugin, XmlPlugin::ID);
            // At the limit the plugin still compares; one level more is refused.
            let r = XmlPlugin
                .diff(&nested(MAX_XML_DEPTH, "x"), &nested(MAX_XML_DEPTH, "y"))
                .unwrap();
            assert_eq!(r.summary.modified, 1);
            let over = nested(MAX_XML_DEPTH + 1, "x");
            assert!(XmlPlugin.diff(&over, &over).is_err());
        });
    }

    /// Card FILES-SAFE, FILES-2: many siblings are counted once per level.
    #[test]
    fn xml_with_many_siblings_ends_in_time() {
        let took = on_a_worker_stack(|| {
            let doc = |last: &str| format!("<r>{}{last}</r>", "<a/>".repeat(60_000)).into_bytes();
            let r = XmlPlugin.diff(&doc("<b/>"), &doc("<c/>")).unwrap();
            assert_eq!(r.changes.len(), 2, "{:?}", r.summary);
            // Over the limits the plugin gives up while it reads.
            let many = format!("<r>{}</r>", "<a/>".repeat(MAX_XML_NODES));
            assert!(XmlPlugin.diff(many.as_bytes(), b"<r/>").is_err());
            let attrs: String = (0..=MAX_XML_ATTRIBUTES)
                .map(|i| format!(" a{i}=''"))
                .collect();
            assert!(
                XmlPlugin
                    .diff(format!("<r{attrs}/>").as_bytes(), b"<r/>")
                    .is_err()
            );
        });
        // Far above the time it needs, far below the time of a scan for every child. The number of
        // siblings is small enough that a debug build stays inside `DIFF_DEADLINE`.
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    /// Card FILES-SAFE, FILES-2: one deadline for the whole text diff, not one for each block.
    #[test]
    fn text_with_many_changed_blocks_ends_in_time() {
        let text = |seed: usize| {
            let mut t = String::new();
            for block in 0..500usize {
                for w in 0..1_500usize {
                    t.push_str(&format!(
                        "{} ",
                        (w * 7919 + block * 31 + seed * 104_729) % 9_973
                    ));
                }
                t.push_str(&format!("\nkeep {block}\n"));
            }
            t
        };
        let start = Instant::now();
        let r = text_diff(TextPlugin::ID, &text(1), &text(2));
        let took = start.elapsed();
        assert_eq!(r.summary.modified, 500);
        assert!(took < DIFF_DEADLINE * 5, "{took:?}");
        // No time left: the lines are there, the word changes are not, and the result says so. This
        // part does not depend on the speed of the machine.
        let r = text_diff_until(TextPlugin::ID, "a b", "a c", Instant::now());
        assert_eq!(r.changes.len(), 1);
        assert!(r.changes[0].detail.is_empty());
        assert!(r.truncated);
        // Also when no block has word changes.
        assert!(text_diff_until(TextPlugin::ID, "a", "a\nb", Instant::now()).truncated);
    }

    #[test]
    fn a_text_block_that_is_too_large_has_no_word_changes() {
        let long = |c: &str| c.repeat(MAX_WORD_BYTES);
        let r = text_diff(TextPlugin::ID, &long("a"), &long("b"));
        assert_eq!(r.changes.len(), 1);
        assert!(r.changes[0].detail.is_empty());
        assert!(r.truncated);
        let lines = "\n".repeat(MAX_LINES);
        assert!(TextPlugin.diff(lines.as_bytes(), b"").is_err());
    }

    #[test]
    fn json_stops_at_its_limits() {
        let many = format!("[{}0]", "0,".repeat(20_000));
        let r = JsonPlugin.diff(many.as_bytes(), b"[]").unwrap();
        assert_eq!(r.changes.len(), MAX_CHANGES);
        assert!(r.truncated);
        let objects = format!("[{}{{}}]", "{},".repeat(MAX_JSON_OBJECTS));
        assert!(JsonPlugin.diff(objects.as_bytes(), b"[]").is_err());
        // A long key is cut in the path, which every value below it repeats.
        let long = format!("{{\"{}\": [1]}}", "k".repeat(100_000));
        let other = long.replace("[1]", "[2]");
        let r = JsonPlugin.diff(long.as_bytes(), other.as_bytes()).unwrap();
        assert!(r.changes[0].path.as_ref().unwrap().len() < 2 * MAX_STEP);
    }

    /// One chain of `levels` elements with names of `name`, and 1,001 elements inside that differ
    /// between two values of `v`.
    fn deep_xml(levels: usize, name: &str, v: u32) -> Vec<u8> {
        format!(
            "{}{}{}",
            format!("<{name}>").repeat(levels),
            format!("<b v='{v}'/>").repeat(MAX_CHANGES + 1),
            format!("</{name}>").repeat(levels)
        )
        .into_bytes()
    }

    /// The same as [`deep_xml`] in JSON; `key` is the key as it stands in the document.
    fn deep_json(levels: usize, key: &str, v: u32) -> Vec<u8> {
        format!(
            "{}[{}{v}]{}",
            format!("{{\"{key}\":").repeat(levels),
            format!("{v},").repeat(MAX_CHANGES),
            "}".repeat(levels)
        )
        .into_bytes()
    }

    /// The JSON body of a result stays under its limit (the changes, and the few fields around them).
    fn assert_bounded(r: &DiffResult) {
        let body = serde_json::to_vec(r).unwrap().len();
        assert!(body <= MAX_RESULT_BYTES + 1024, "{body} bytes");
        let counted: usize = r.changes.iter().map(change_bytes).sum();
        assert!(counted <= MAX_RESULT_BYTES, "{counted}");
        assert!(body <= counted + 1024, "{body} bytes, counted {counted}");
        let path = |c: &DiffChange| c.path.as_ref().map_or(0, String::len);
        let longest = r.changes.iter().map(path).max().unwrap_or(0);
        assert!(longest <= 4096, "a path of {longest} bytes");
    }

    /// Card FILES-SAFE, FILES-2 (review): every change has its whole path, so a small document with
    /// long names, nested deep, made a result of some hundred MiB. Now a path has a limit, and what is
    /// below it is left out.
    #[test]
    fn a_deep_document_makes_no_huge_result() {
        on_a_worker_stack(|| {
            for name in ["n".repeat(256), "\u{10400}".repeat(256)] {
                let r = XmlPlugin
                    .diff(&deep_xml(250, &name, 1), &deep_xml(250, &name, 2))
                    .unwrap();
                assert!(r.truncated);
                assert_bounded(&r);
                // Equal contents below the limit are no reason for `truncated`.
                let same = deep_xml(250, &name, 1);
                assert!(!XmlPlugin.diff(&same, &same).unwrap().truncated);
            }
            for key in ["\u{10400}".repeat(256), "\\u0001".repeat(256)] {
                let r = JsonPlugin
                    .diff(&deep_json(120, &key, 1), &deep_json(120, &key, 2))
                    .unwrap();
                assert!(r.truncated);
                assert_bounded(&r);
                let same = deep_json(120, &key, 1);
                assert!(!JsonPlugin.diff(&same, &same).unwrap().truncated);
            }
            // Ordinary names at the depth limit are still compared.
            let r = XmlPlugin
                .diff(&deep_xml(250, "section", 1), &deep_xml(250, "section", 2))
                .unwrap();
            assert_eq!(r.changes.len(), MAX_CHANGES);
            assert_bounded(&r);
        });
    }

    /// Card FILES-SAFE, FILES-2 (review): the changes of a result have a budget of bytes together, for
    /// each plugin, also when the paths and the texts are under their own limits.
    #[test]
    fn a_result_has_a_budget_of_bytes() {
        // Paths of almost 4 KiB, 1,001 times, and long values.
        let name = "n".repeat(250);
        let long = "\u{10400}".repeat(MAX_TEXT);
        let doc = |v: u32| {
            let inner = format!("<b v='{v}{long}'/>").repeat(400);
            format!(
                "{}{inner}{}",
                format!("<{name}>").repeat(16),
                format!("</{name}>").repeat(16)
            )
            .into_bytes()
        };
        let r = XmlPlugin.diff(&doc(1), &doc(2)).unwrap();
        assert!(r.truncated && !r.changes.is_empty());
        assert!(r.changes.len() < 400, "{}", r.changes.len());
        assert_bounded(&r);
        // Control characters take six bytes each in the body.
        let json = |v: u32| {
            let one = format!("\"{v}{}\",", "\\u0001".repeat(300));
            format!("[{}0]", one.repeat(MAX_CHANGES)).into_bytes()
        };
        let r = JsonPlugin.diff(&json(1), &json(2)).unwrap();
        assert!(r.truncated && !r.changes.is_empty());
        assert_bounded(&r);
        let text = |v: u32| {
            let block = format!("{}\nkeep\n", format!("{v}\u{1} ").repeat(MAX_TEXT / 3));
            block.repeat(700)
        };
        let r = text_diff(TextPlugin::ID, &text(1), &text(2));
        assert!(r.truncated && !r.changes.is_empty());
        assert_bounded(&r);
    }

    /// Card FILES-SAFE, FILES-2: the size of an image is read from its header. The file holds no
    /// pixels, so a plugin that decodes first fails instead of answering `truncated`.
    #[test]
    fn a_huge_image_is_not_decoded() {
        let mut header = Vec::new();
        header.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut chunk = |kind: &[u8], data: &[u8]| {
            header.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            header.extend_from_slice(kind);
            header.extend_from_slice(data);
            header.extend_from_slice(&crc.sum().to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&30_000u32.to_be_bytes());
        ihdr.extend_from_slice(&30_000u32.to_be_bytes());
        // 8 bits per channel, RGBA, no interlacing.
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", &[]);
        chunk(b"IEND", &[]);
        let r = ImagePlugin.diff(&header, &header).unwrap();
        assert!(r.truncated);
        assert!(r.changes.is_empty());
    }

    /// A field of `/proc/self/status`, in MiB (Linux only).
    #[cfg(target_os = "linux")]
    fn status_mib(field: &str) -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with(field)).unwrap();
        let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        kib / 1024
    }

    /// The measurement behind the limits (card FILES-SAFE): the memory above the two contents and
    /// the time of one diff at the limits of each plugin. Run it alone, one case per process:
    /// `DIFF_CASE=xml-attributes cargo test -p ruum-core --lib the_cost_of_a_diff_at_the_limits --
    /// --ignored --exact --nocapture` (with the whole path of the test).
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "a measurement; see its documentation"]
    fn the_cost_of_a_diff_at_the_limits() {
        let max = MAX_STRUCTURED_BYTES as usize;
        let pad = |mut s: String, end: &str| {
            assert!(s.len() + end.len() <= max, "{} bytes", s.len());
            s.push_str(end);
            s.into_bytes()
        };
        let picture = |shade: u16| {
            let side = (MAX_PIXELS as f64).sqrt() as u32;
            let image = image::ImageBuffer::from_fn(side, side, |x, _| {
                image::Rgba([shade, x as u16, 7, u16::MAX])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba16(image)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        let case = std::env::var("DIFF_CASE").unwrap_or_else(|_| "json-objects".into());
        let make = |v: u32| -> Vec<u8> {
            match case.as_str() {
                "json-objects" => {
                    let one = format!("{{\"a\":{v},\"b\":[1,2,3,4,5,6,7]}},");
                    pad(format!("[{}", one.repeat(MAX_JSON_OBJECTS - 1)), "0]")
                }
                "json-keys" => {
                    let keys: String = (0..MAX_JSON_VALUES / 2)
                        .map(|i| format!("\"{i:x}\":{v},"))
                        .collect();
                    pad(format!("{{{keys}"), "\"z\":0}")
                }
                "xml-elements" => pad(
                    format!("<r>{}<b v='{v}'/>", "<a/>".repeat(MAX_XML_NODES - 4)),
                    "</r>",
                ),
                "xml-attributes" => pad(
                    format!(
                        "<r>{}",
                        format!("<a b='{v}'/>").repeat(MAX_XML_NODES / 2 - 1)
                    ),
                    "</r>",
                ),
                "xml-deep" => deep_xml(250, &"\u{10400}".repeat(256), v),
                "xml-long-paths" => deep_xml(15, &"n".repeat(256), v),
                "json-deep" => deep_json(120, &"\\u0001".repeat(256), v),
                "text-lines" => (0..MAX_LINES as u32 / 2 - 1)
                    .map(|i| format!("{}\n", i.wrapping_mul(7919 + 2 * v) % 99_991))
                    .collect::<String>()
                    .into_bytes(),
                "image" => picture(v as u16),
                other => panic!("no case {other}"),
            }
        };
        let (old, new) = (make(1), make(2));
        let plugin: Box<dyn DiffPlugin> = match case.split('-').next().unwrap() {
            "json" => Box::new(JsonPlugin),
            "xml" => Box::new(XmlPlugin),
            "text" => Box::new(TextPlugin),
            _ => Box::new(ImagePlugin),
        };
        // Sets the highest use (`VmHWM`) back to the use now.
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = status_mib("VmRSS");
        let start = Instant::now();
        let r = plugin.diff(&old, &new).unwrap();
        let (took, plugin) = (start.elapsed(), status_mib("VmHWM").saturating_sub(before));
        let body = serde_json::to_vec(&r).unwrap().len();
        println!(
            "{case}: {} bytes a side, {plugin} MiB above the contents, {took:?}, truncated {}, body \
             {body} bytes, {} MiB with the body",
            old.len(),
            r.truncated,
            status_mib("VmHWM").saturating_sub(before)
        );
    }
}
