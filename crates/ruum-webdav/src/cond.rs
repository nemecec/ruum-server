//! The conditions of a request that changes something: `If` (RFC 4918, section 10.4), `If-Match`,
//! `If-None-Match` and `If-Unmodified-Since` (RFC 9110, section 13).
//!
//! [`Conditions::check`] compares them with the nodes as they were read, and says of which nodes the
//! revision must still be the same when the change commits ([`Held`]). The change itself compares
//! that revision, in its own transaction ([`Hold`] carries it through `dav-server`).
//!
//! - `If-Match` and the entity tags in `If` use the strong comparison: `W/"x"` never matches.
//!   `If-None-Match` uses the weak one. `If-Unmodified-Since` counts whole seconds, and only
//!   without `If-Match`.
//! - The `If` header holds when one of its lists holds, whatever resource each list is about (section
//!   10.4.3); a list holds when all its conditions do.
//! - Locks are fake, so each lock token counts as held, but not one of the `DAV:` namespace
//!   (`<DAV:no-lock>`, section 10.4.8). This is what `dav-server` does too.
//! - An entity tag of a resource that is neither the target nor the destination of the request cannot
//!   be compared in the step of the change. A list with one does not hold.
//! - A header that is not well formed, or that comes twice where one is allowed, is refused with
//!   `400`. A date that is not valid is ignored, as RFC 9110 asks (section 13.1.4).

use crate::fs::{etag, names};
use crate::ops::dav_path;
use axum::http::{HeaderMap, StatusCode, Uri};
use dav_server::fs::FsError;
use ruum_core::nodes::Node;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The value of a header that may come once. `400` when it comes twice or is not text.
pub(crate) fn single<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, StatusCode> {
    let mut all = headers.get_all(name).iter();
    let first = all.next();
    if all.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    first
        .map(|v| v.to_str().map(str::trim))
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)
}

/// An entity tag: `"abc"` or `W/"abc"`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EntityTag {
    weak: bool,
    opaque: String,
}

impl EntityTag {
    fn matches_strongly(&self, node: &Node) -> bool {
        !self.weak && self.opaque == etag(node)
    }

    fn matches_weakly(&self, node: &Node) -> bool {
        self.opaque == etag(node)
    }
}

/// The value of `If-Match` or `If-None-Match`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TagList {
    Any,
    Tags(Vec<EntityTag>),
}

/// One condition of an `If` list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    not: bool,
    what: What,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum What {
    Token(String),
    Tag(EntityTag),
}

/// One list `(...)` of an `If` header, and the path of the resource it is about (`None`: the target
/// of the request).
#[derive(Clone, Debug, PartialEq, Eq)]
struct IfList {
    path: Option<String>,
    terms: Vec<Term>,
}

impl IfList {
    fn has_tag(&self) -> bool {
        self.terms.iter().any(|t| matches!(t.what, What::Tag(_)))
    }

    /// Whether every condition holds for `node`, the resource of the list.
    fn holds(&self, node: Option<&Node>) -> bool {
        self.terms.iter().all(|t| {
            let is = match &t.what {
                What::Token(uri) => !uri
                    .get(..4)
                    .is_some_and(|ns| ns.eq_ignore_ascii_case("DAV:")),
                What::Tag(tag) => node.is_some_and(|n| tag.matches_strongly(n)),
            };
            is != t.not
        })
    }
}

/// A path of the request and the live node there.
#[derive(Clone, Copy)]
pub(crate) struct At<'a> {
    pub path: &'a str,
    pub node: Option<&'a Node>,
}

/// The nodes whose revision the change must still find: a condition was true only of that revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Held {
    pub target: bool,
    pub destination: bool,
}

/// The conditions of one request.
#[derive(Clone, Debug, Default)]
pub(crate) struct Conditions {
    if_lists: Option<Vec<IfList>>,
    if_match: Option<TagList>,
    if_none_match: Option<TagList>,
    if_unmodified_since: Option<SystemTime>,
}

impl Conditions {
    pub(crate) fn parse(headers: &HeaderMap) -> Result<Self, StatusCode> {
        Ok(Self {
            if_lists: single(headers, "if")?.map(parse_if).transpose()?,
            if_match: parse_tags(headers, "if-match")?,
            if_none_match: parse_tags(headers, "if-none-match")?,
            if_unmodified_since: single(headers, "if-unmodified-since")?
                .and_then(|v| httpdate::parse_http_date(v).ok()),
        })
    }

    /// Whether a condition is about the node itself, and not only about lock tokens.
    pub(crate) fn need_node(&self) -> bool {
        self.if_match.is_some()
            || self.if_none_match.is_some()
            || self.if_unmodified_since.is_some()
            || self.if_lists.iter().flatten().any(IfList::has_tag)
    }

    /// `If-Match` holds only for something that exists.
    pub(crate) fn need_existing(&self) -> bool {
        self.if_match.is_some()
    }

    /// `If-None-Match: *` holds only for something that does not exist.
    pub(crate) fn need_absent(&self) -> bool {
        self.if_none_match == Some(TagList::Any)
    }

    /// Compares the conditions with the target of the request and, for MOVE and COPY, its
    /// destination. `None`: a condition does not hold, so the answer is `412`.
    pub(crate) fn check(&self, target: At<'_>, destination: Option<At<'_>>) -> Option<Held> {
        let mut held = Held::default();
        if let Some(lists) = &self.if_lists {
            held = Self::check_if(lists, target, destination)?;
        }
        match (&self.if_match, target.node) {
            (Some(_), None) => return None,
            (Some(TagList::Tags(tags)), Some(n)) => {
                if !tags.iter().any(|t| t.matches_strongly(n)) {
                    return None;
                }
                held.target = true;
            }
            (Some(TagList::Any), Some(_)) => {}
            (None, Some(n)) => {
                if let Some(since) = self.if_unmodified_since {
                    if seconds(n.updated_at.into()) > seconds(since) {
                        return None;
                    }
                    held.target = true;
                }
            }
            (None, None) => {}
        }
        if let (Some(list), Some(n)) = (&self.if_none_match, target.node) {
            // Nothing to hold when no tag matches: a later revision has a tag that nobody has seen.
            let matches = match list {
                TagList::Any => true,
                TagList::Tags(tags) => tags.iter().any(|t| t.matches_weakly(n)),
            };
            if matches {
                return None;
            }
        }
        Some(held)
    }

    fn check_if(lists: &[IfList], target: At<'_>, destination: Option<At<'_>>) -> Option<Held> {
        let mut found = None;
        for list in lists {
            let (node, held) = match &list.path {
                Some(p) if !same_path(p, target.path) => match destination {
                    Some(d) if same_path(p, d.path) => {
                        let held = Held {
                            destination: true,
                            ..Held::default()
                        };
                        (d.node, held)
                    }
                    _ if list.has_tag() => continue,
                    _ => (None, Held::default()),
                },
                _ => {
                    let held = Held {
                        target: true,
                        ..Held::default()
                    };
                    (target.node, held)
                }
            };
            if !list.holds(node) {
                continue;
            }
            // A list of lock tokens alone stays true whatever happens to the node.
            if !list.has_tag() {
                return Some(Held::default());
            }
            found = found.or(Some(held));
        }
        found
    }
}

/// What a PUT, MKCOL or LOCK must still find when it commits. It goes to the file system with the
/// credentials, because `dav-server` compares the conditions before it reads the body, and it has no
/// error for a condition that fails later: `failed` says so, and the answer becomes `412`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Hold {
    /// The node revision of the file.
    pub revision: Option<i64>,
    /// Something exists at the path.
    pub existing: bool,
    /// Nothing exists at the path.
    pub absent: bool,
    pub failed: Arc<AtomicBool>,
}

impl Hold {
    /// Compares with the node that is at the path now.
    pub(crate) fn check(&self, node: Option<&Node>) -> Result<(), FsError> {
        let holds = match node {
            Some(n) => !self.absent && self.revision.is_none_or(|r| r == n.revision),
            None => !self.existing && self.revision.is_none(),
        };
        if holds { Ok(()) } else { Err(self.fail()) }
    }

    /// Notes that a condition did not hold at the commit.
    pub(crate) fn fail(&self) -> FsError {
        self.failed.store(true, Ordering::Release);
        FsError::GeneralFailure
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

/// An HTTP date has whole seconds.
fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether two paths name the same node: names are unique without regard to case.
fn same_path(a: &str, b: &str) -> bool {
    let (a, b) = (names(a), names(b));
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|(x, y)| x.to_lowercase() == y.to_lowercase())
}

/// Parses `*` or a list of entity tags; more than one header of the name is one list.
fn parse_tags(headers: &HeaderMap, name: &str) -> Result<Option<TagList>, StatusCode> {
    let bad = StatusCode::BAD_REQUEST;
    let mut values = Vec::new();
    for v in headers.get_all(name) {
        values.push(v.to_str().map_err(|_| bad)?);
    }
    if values.is_empty() {
        return Ok(None);
    }
    let all = values.join(",");
    if all.trim() == "*" {
        return Ok(Some(TagList::Any));
    }
    let separator = |c: char| c == ',' || c.is_ascii_whitespace();
    let mut rest = all.trim_start_matches(separator);
    let mut tags = Vec::new();
    while !rest.is_empty() {
        let (tag, after) = parse_tag(rest).ok_or(bad)?;
        tags.push(tag);
        let next = after.trim_start_matches(separator);
        // Two tags have a comma between them.
        if !next.is_empty() && !after[..after.len() - next.len()].contains(',') {
            return Err(bad);
        }
        rest = next;
    }
    if tags.is_empty() {
        return Err(bad);
    }
    Ok(Some(TagList::Tags(tags)))
}

/// The entity tag at the start of `s`, and what follows it.
fn parse_tag(s: &str) -> Option<(EntityTag, &str)> {
    let (weak, rest) = match s.strip_prefix("W/") {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (opaque, after) = rest.strip_prefix('"')?.split_once('"')?;
    let opaque = opaque.to_string();
    Some((EntityTag { weak, opaque }, after))
}

/// Parses an `If` header: lists without a resource, or resources that each have their lists.
fn parse_if(value: &str) -> Result<Vec<IfList>, StatusCode> {
    parse_if_lists(value).ok_or(StatusCode::BAD_REQUEST)
}

fn parse_if_lists(value: &str) -> Option<Vec<IfList>> {
    let mut rest = value.trim();
    if rest.starts_with('(') {
        let (lists, after) = parse_lists(rest, None)?;
        return after.is_empty().then_some(lists);
    }
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (url, after) = parse_url(rest)?;
        let path = dav_path(url.parse::<Uri>().ok()?.path())?;
        let (lists, after) = parse_lists(after.trim_start(), Some(path))?;
        out.extend(lists);
        rest = after;
    }
    (!out.is_empty()).then_some(out)
}

/// One list or more, all about the resource at `path`.
fn parse_lists(s: &str, path: Option<String>) -> Option<(Vec<IfList>, &str)> {
    let mut rest = s;
    let mut out = Vec::new();
    while let Some(inner) = rest.strip_prefix('(') {
        let mut terms = Vec::new();
        rest = inner.trim_start();
        while !rest.starts_with(')') {
            let not = rest.get(..3).is_some_and(|w| w.eq_ignore_ascii_case("not"));
            if not {
                rest = rest[3..].trim_start();
            }
            let (what, after) = if let Some(tag) = rest.strip_prefix('[') {
                let (tag, after) = parse_tag(tag.trim_start())?;
                (What::Tag(tag), after.trim_start().strip_prefix(']')?)
            } else {
                let (url, after) = parse_url(rest)?;
                (What::Token(url.to_string()), after)
            };
            terms.push(Term { not, what });
            rest = after.trim_start();
        }
        if terms.is_empty() {
            return None;
        }
        let path = path.clone();
        out.push(IfList { path, terms });
        rest = rest[1..].trim_start();
    }
    (!out.is_empty()).then_some((out, rest))
}

/// `<url>` at the start of `s`, and what follows it.
fn parse_url(s: &str) -> Option<(&str, &str)> {
    let (url, after) = s.strip_prefix('<')?.split_once('>')?;
    let ok = !url.is_empty() && !url.contains(|c: char| c.is_ascii_whitespace());
    ok.then_some((url, after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderName;
    use ruum_core::actor::Actor;
    use ruum_core::ids::{NodeId, TenantId, UserId};
    use ruum_core::nodes::NodeKind;
    use time::macros::datetime;

    fn file(revision: i64) -> Node {
        let user = UserId::new();
        let actor = Actor::user(user);
        Node {
            id: NodeId::new(),
            tenant_id: TenantId::new(),
            parent_id: Some(NodeId::new()),
            name: "a.txt".to_string(),
            kind: NodeKind::File,
            node_type: None,
            link_kind: None,
            link_target: None,
            head_version: None,
            owner_id: user,
            size_bytes: 0,
            revision,
            trashed_at: None,
            created_at: datetime!(2026-01-02 03:04:05.6 UTC),
            updated_at: datetime!(2026-01-02 03:04:05.6 UTC),
            created_by: actor,
            updated_by: actor,
            my_role: None,
            my_can_share: None,
            editors_can_share: None,
            editors_can_share_effective: None,
        }
    }

    fn parse(headers: &[(&str, &str)]) -> Result<Conditions, StatusCode> {
        let mut map = HeaderMap::new();
        for (k, v) in headers {
            let name: HeaderName = k.parse().unwrap();
            map.append(name, v.parse().unwrap());
        }
        Conditions::parse(&map)
    }

    const TARGET: Held = Held {
        target: true,
        destination: false,
    };
    const DESTINATION: Held = Held {
        target: false,
        destination: true,
    };
    const NOTHING: Held = Held {
        target: false,
        destination: false,
    };

    /// The result for a target `/P/a.txt` (tag `T`) and a destination `/P/b.txt` (tag `D`).
    fn check(header: &str, value: &str) -> Option<Held> {
        let (t, d) = (file(3), file(7));
        let value = value
            .replace('T', &format!("\"{}\"", etag(&t)))
            .replace('D', &format!("\"{}\"", etag(&d)));
        let at = |path, node| At { path, node };
        parse(&[(header, &value)])
            .unwrap()
            .check(at("/P/a.txt", Some(&t)), Some(at("/P/b.txt", Some(&d))))
    }

    #[test]
    fn if_holds_when_one_list_holds() {
        for (value, want) in [
            // Tokens: what Finder, Windows, davfs2 and LibreOffice send.
            ("(<opaquetoken:1/I/E>)", Some(NOTHING)),
            ("<http://h/p/a.txt> (<urn:uuid:1>)", Some(NOTHING)),
            (
                "<http://h/P/> (<urn:x>) <http://h/Q/> (<urn:y>)",
                Some(NOTHING),
            ),
            ("(Not <urn:uuid:1>)", None),
            // No capital T or D of a tag may be in these values.
            ("(<dav:no-lock>)", None),
            ("(Not <dav:no-lock>)", Some(NOTHING)),
            // Entity tags.
            ("([T])", Some(TARGET)),
            ("([W/T])", None),
            ("([D])", None),
            ("(Not [D])", Some(TARGET)),
            ("(<urn:uuid:1> [T])", Some(TARGET)),
            ("(<dav:no-lock> [T])", None),
            ("([\"x\"]) ([T])", Some(TARGET)),
            // One list is enough, also when a list about another resource fails.
            ("</P/a.txt> ([\"x\"]) </P/b.txt> ([D])", Some(DESTINATION)),
            ("</P/b.txt> ([T])", None),
            // A list that no later change can break holds nothing.
            ("([T]) (Not <dav:no-lock>)", Some(NOTHING)),
            // A tag of a third resource is not compared, so it does not hold, also with `Not`.
            ("</P/c.txt> ([\"x\"])", None),
            ("</P/c.txt> (Not [\"x\"])", None),
            ("</P/c.txt> (Not [\"x\"]) </P/a.txt> ([T])", Some(TARGET)),
        ] {
            assert_eq!(check("if", value), want, "{value}");
        }
    }

    #[test]
    fn http_conditions() {
        for (header, value, want) in [
            ("if-match", "*", Some(NOTHING)),
            ("if-match", "T", Some(TARGET)),
            ("if-match", "\"x\", T", Some(TARGET)),
            ("if-match", "W/T", None),
            ("if-match", "\"x\"", None),
            ("if-none-match", "*", None),
            ("if-none-match", "T", None),
            ("if-none-match", "W/T", None),
            ("if-none-match", "\"x\", W/\"y\"", Some(NOTHING)),
        ] {
            assert_eq!(check(header, value), want, "{header}: {value}");
        }
        // The file changed at 03:04:05.6; the date that a client got has no fraction.
        let node = file(1);
        let since = |headers: &[(&str, &str)], node: Option<&Node>| {
            let path = "/P/a.txt";
            parse(headers).unwrap().check(At { path, node }, None)
        };
        let at = "if-unmodified-since";
        let same = [(at, "Fri, 02 Jan 2026 03:04:05 GMT")];
        assert_eq!(since(&same, Some(&node)), Some(TARGET));
        let before = [(at, "Fri, 02 Jan 2026 03:04:04 GMT")];
        assert_eq!(since(&before, Some(&node)), None);
        // `If-Match` decides alone, and a date that is not valid is ignored.
        let with = [before[0], ("if-match", "*")];
        assert_eq!(since(&with, Some(&node)), Some(NOTHING));
        assert_eq!(since(&[(at, "yesterday")], Some(&node)), Some(NOTHING));
        // Nothing at the path.
        assert_eq!(since(&[("if-match", "*")], None), None);
        assert_eq!(since(&[("if-none-match", "*")], None), Some(NOTHING));
    }

    #[test]
    fn a_header_that_is_not_well_formed_is_refused() {
        for value in [
            "",
            "()",
            "garbage",
            "(<urn:x>",
            "([\"x\")",
            "([x])",
            "(<urn:x>) </P/a.txt> (<urn:y>)",
            "</P/a.txt>",
            "</P/a.txt> </P/b.txt> (<urn:x>)",
            "(Not)",
        ] {
            let got = parse(&[("if", value)]).err();
            assert_eq!(got, Some(StatusCode::BAD_REQUEST), "{value}");
        }
        for name in ["if-match", "if-none-match"] {
            for value in ["", "x", "\"x", "\"x\" \"y\"", "*, \"x\""] {
                let got = parse(&[(name, value)]).err();
                assert_eq!(got, Some(StatusCode::BAD_REQUEST), "{name}: {value}");
            }
            assert!(parse(&[(name, "\"x\""), (name, "\"y\"")]).is_ok());
        }
        let twice = [("if", "(<urn:x>)"), ("if", "(<urn:x>)")];
        assert_eq!(parse(&twice).err(), Some(StatusCode::BAD_REQUEST));
    }
}
