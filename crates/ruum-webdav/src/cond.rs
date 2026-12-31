//! Conditional request evaluation for WebDAV mutating methods (RFC 9110 section 13,
//! RFC 4918 section 10.4): `If`, `If-Match`, `If-None-Match` and `If-Unmodified-Since`.
//!
//! - `If-Match` and entity-tags in `If` use strong comparison (weak `W/` tags never match).
//! - `If-None-Match` uses weak comparison; on state-changing methods a match fails with `412`.
//! - `If-Unmodified-Since` is ignored when `If-Match` is present (RFC 9110 section 13.2.2) and
//!   compares whole seconds against the node's `updated_at`.
//! - In `If`, `<DAV:no-lock>` never matches; other syntactically valid lock tokens match under
//!   stateless `FakeLs`, while `Not` negates any single condition. Lists inside a resource group
//!   are OR'd; conditions inside a list and distinct resource tags are AND'd.

use crate::fs::{etag, names, resolve};
use crate::ops::dav_path;
use axum::http::{HeaderMap, StatusCode, Uri};
use ruum_core::Services;
use ruum_core::actor::Context;
use ruum_core::error::{Error, ErrorCode};
use ruum_core::nodes::Node;
use std::collections::BTreeMap;
use time::{Date, Month, OffsetDateTime, Time};

/// A parsed entity-tag (`"abc"` or `W/"abc"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EntityTag {
    pub weak: bool,
    pub opaque: String,
}

impl EntityTag {
    fn strong_matches(&self, current: &str) -> bool {
        !self.weak && self.opaque == current
    }

    fn weak_matches(&self, current: &str) -> bool {
        self.opaque == current
    }
}

/// The value of `If-Match` or `If-None-Match`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TagList {
    Any,
    Tags(Vec<EntityTag>),
}

/// One condition inside an `If` list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum IfTermKind {
    EntityTag(EntityTag),
    StateToken(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IfTerm {
    negated: bool,
    kind: IfTermKind,
}

/// One parenthesised conjunction `(...)` inside an `If` header.
#[derive(Clone, Debug, PartialEq, Eq)]
struct IfList(Vec<IfTerm>);

/// One parsed `If` header (RFC 4918 section 10.4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
enum IfHeader {
    NoTag(Vec<IfList>),
    Tagged(Vec<(String, Vec<IfList>)>),
}

/// All conditional headers parsed from one HTTP request.
#[derive(Clone, Debug, Default)]
pub(crate) struct Conditions {
    if_headers: Vec<IfHeader>,
    if_match: Option<TagList>,
    if_none_match: Option<TagList>,
    if_unmodified_since: Option<OffsetDateTime>,
}

/// Failure when evaluating parsed conditions.
pub(crate) enum CondError {
    Status(StatusCode),
    Core(Error),
}

impl Conditions {
    /// Parses `If`, `If-Match`, `If-None-Match` and `If-Unmodified-Since` from `headers`.
    /// Malformed `If` syntax or non-UTF-8 conditional headers fail with `400 Bad Request`.
    pub(crate) fn parse(headers: &HeaderMap) -> Result<Self, StatusCode> {
        let mut if_headers = Vec::new();
        for v in headers.get_all("if") {
            let s = v.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
            if_headers.push(parse_if_header(s)?);
        }
        let if_match = parse_tag_list_headers(headers, "if-match")?;
        let if_none_match = parse_tag_list_headers(headers, "if-none-match")?;
        let if_unmodified_since = match headers.get("if-unmodified-since") {
            None => None,
            Some(v) => v.to_str().ok().and_then(parse_http_date),
        };
        Ok(Self {
            if_headers,
            if_match,
            if_none_match,
            if_unmodified_since,
        })
    }

    /// True when no conditional header was sent.
    pub(crate) fn is_empty(&self) -> bool {
        self.if_headers.is_empty()
            && self.if_match.is_none()
            && self.if_none_match.is_none()
            && self.if_unmodified_since.is_none()
    }

    /// True when `If-Match` requires the target resource to exist.
    pub(crate) fn requires_exists(&self) -> bool {
        self.if_match.is_some()
    }

    /// True when `If-None-Match` forbids creating over a resource that appears concurrently.
    pub(crate) fn requires_absent(&self) -> bool {
        self.if_none_match.is_some()
    }

    /// True when any condition asserts the current entity-tag or modification time of `path`,
    /// so the write must fail with `412` if the node's revision changes before commit.
    pub(crate) fn requires_unchanged_revision(&self, request_path: &str, path: &str) -> bool {
        let is_request = same_path(request_path, path);
        if is_request {
            if matches!(self.if_match, Some(TagList::Tags(_))) {
                return true;
            }
            if self.if_match.is_none() && self.if_unmodified_since.is_some() {
                return true;
            }
            if matches!(self.if_none_match, Some(TagList::Tags(_))) {
                return true;
            }
        }
        for hdr in &self.if_headers {
            match hdr {
                IfHeader::NoTag(lists) if is_request => {
                    if lists.iter().any(list_has_etag) {
                        return true;
                    }
                }
                IfHeader::NoTag(_) => {}
                IfHeader::Tagged(groups) => {
                    for (tag_path, lists) in groups {
                        if same_path(tag_path, path) && lists.iter().any(list_has_etag) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Evaluates every condition for a state-changing method on `request_path`.
    pub(crate) async fn evaluate(
        &self,
        s: &Services,
        ctx: &Context,
        request_path: &str,
        target: Option<&Node>,
    ) -> Result<(), CondError> {
        for hdr in &self.if_headers {
            match hdr {
                IfHeader::NoTag(lists) => {
                    if !lists.iter().any(|l| eval_list(l, target)) {
                        return Err(CondError::Status(StatusCode::PRECONDITION_FAILED));
                    }
                }
                IfHeader::Tagged(groups) => {
                    // Merge lists for the same resource path (OR within one resource, AND across
                    // distinct resources).
                    let mut by_path: BTreeMap<String, Vec<&IfList>> = BTreeMap::new();
                    for (tag_path, lists) in groups {
                        let key = canonical_path(tag_path);
                        by_path.entry(key).or_default().extend(lists.iter());
                    }
                    for (tag_path, lists) in by_path {
                        let resolved = if same_path(&tag_path, request_path) {
                            target.cloned()
                        } else {
                            match resolve(s, ctx, &tag_path).await {
                                Ok(n) => Some(n),
                                Err(Error::Api(api)) if api.code == ErrorCode::NotFound => None,
                                Err(e) => return Err(CondError::Core(e)),
                            }
                        };
                        if !lists.iter().any(|l| eval_list(l, resolved.as_ref())) {
                            return Err(CondError::Status(StatusCode::PRECONDITION_FAILED));
                        }
                    }
                }
            }
        }

        if let Some(im) = &self.if_match {
            let matched = match (im, target) {
                (TagList::Any, Some(_)) => true,
                (TagList::Tags(tags), Some(node)) => {
                    let cur = etag(node);
                    tags.iter().any(|t| t.strong_matches(&cur))
                }
                _ => false,
            };
            if !matched {
                return Err(CondError::Status(StatusCode::PRECONDITION_FAILED));
            }
        } else if let (Some(since), Some(node)) = (self.if_unmodified_since, target)
            && node.updated_at.unix_timestamp() > since.unix_timestamp()
        {
            return Err(CondError::Status(StatusCode::PRECONDITION_FAILED));
        }

        if let (Some(inm), Some(node)) = (&self.if_none_match, target) {
            let matched = match inm {
                TagList::Any => true,
                TagList::Tags(tags) => {
                    let cur = etag(node);
                    tags.iter().any(|t| t.weak_matches(&cur))
                }
            };
            if matched {
                return Err(CondError::Status(StatusCode::PRECONDITION_FAILED));
            }
        }

        Ok(())
    }
}

fn list_has_etag(list: &IfList) -> bool {
    list.0
        .iter()
        .any(|t| matches!(t.kind, IfTermKind::EntityTag(_)))
}

fn eval_list(list: &IfList, node: Option<&Node>) -> bool {
    list.0.iter().all(|term| {
        let matched = match &term.kind {
            IfTermKind::EntityTag(tag) => node.is_some_and(|n| tag.strong_matches(&etag(n))),
            IfTermKind::StateToken(uri) => eval_state_token(uri),
        };
        if term.negated { !matched } else { matched }
    })
}

/// Evaluates one state token under `FakeLs`. `<DAV:no-lock>` is defined by RFC 4918 section 10.4.8
/// to never represent a held lock; other syntactically valid lock tokens are accepted because
/// `FakeLs` does not persist locks.
fn eval_state_token(uri: &str) -> bool {
    !uri.eq_ignore_ascii_case("DAV:no-lock")
}

fn canonical_path(path: &str) -> String {
    let parts = names(path);
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn same_path(a: &str, b: &str) -> bool {
    let na = names(a);
    let nb = names(b);
    na.len() == nb.len()
        && na
            .iter()
            .zip(nb.iter())
            .all(|(x, y)| x.to_lowercase() == y.to_lowercase())
}

// ----------------------------------------------------------------------------- header parsers

fn parse_tag_list_headers(headers: &HeaderMap, name: &str) -> Result<Option<TagList>, StatusCode> {
    let mut raw = Vec::new();
    for v in headers.get_all(name) {
        raw.push(v.to_str().map_err(|_| StatusCode::BAD_REQUEST)?);
    }
    if raw.is_empty() {
        return Ok(None);
    }
    let joined = raw.join(",");
    Ok(Some(parse_tag_list(&joined)))
}

/// Parses an HTTP entity-tag list (`*` or comma-separated `"..."` / `W/"..."`).
/// Entries that are not valid quoted entity-tags are ignored so they never match.
fn parse_tag_list(input: &str) -> TagList {
    let s = input.trim();
    if s == "*" {
        return TagList::Any;
    }
    let mut tags = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        if let Some((tag, after)) = parse_entity_tag(rest) {
            tags.push(tag);
            rest = after.trim_start();
            if let Some(next) = rest.strip_prefix(',') {
                rest = next;
            } else if !rest.is_empty() {
                // Skip past an invalid trailing token until the next comma.
                match rest.find(',') {
                    Some(i) => rest = &rest[i + 1..],
                    None => break,
                }
            }
        } else {
            // Skip malformed entry up to the next comma.
            match rest.find(',') {
                Some(i) => rest = &rest[i + 1..],
                None => break,
            }
        }
    }
    TagList::Tags(tags)
}

/// Parses one entity-tag (`"opaque"` or `W/"opaque"`) from the start of `s`.
fn parse_entity_tag(s: &str) -> Option<(EntityTag, &str)> {
    let (weak, rest) = if let Some(r) = s.strip_prefix("W/") {
        (true, r)
    } else {
        (false, s)
    };
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let opaque = rest[..end].to_string();
    Some((EntityTag { weak, opaque }, &rest[end + 1..]))
}

fn skip_ws(s: &str) -> &str {
    s.trim_start_matches(|c: char| c == ' ' || c == '\t')
}

/// Parses one `If` header value (RFC 4918 section 10.4.2).
fn parse_if_header(input: &str) -> Result<IfHeader, StatusCode> {
    let mut rest = skip_ws(input);
    if rest.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if rest.starts_with('(') {
        let mut lists = Vec::new();
        while !rest.is_empty() {
            let (list, after) = parse_if_list(rest)?;
            lists.push(list);
            rest = skip_ws(after);
        }
        return Ok(IfHeader::NoTag(lists));
    }
    if rest.starts_with('<') {
        let mut groups = Vec::new();
        while !rest.is_empty() {
            let (raw_uri, after) = parse_coded_url(rest)?;
            let uri: Uri = raw_uri.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
            let path = dav_path(uri.path()).ok_or(StatusCode::BAD_REQUEST)?;
            rest = skip_ws(after);
            let mut lists = Vec::new();
            while rest.starts_with('(') {
                let (list, after_list) = parse_if_list(rest)?;
                lists.push(list);
                rest = skip_ws(after_list);
            }
            if lists.is_empty() {
                return Err(StatusCode::BAD_REQUEST);
            }
            groups.push((path, lists));
        }
        return Ok(IfHeader::Tagged(groups));
    }
    Err(StatusCode::BAD_REQUEST)
}

fn parse_coded_url(s: &str) -> Result<(&str, &str), StatusCode> {
    let rest = s.strip_prefix('<').ok_or(StatusCode::BAD_REQUEST)?;
    let end = rest.find('>').ok_or(StatusCode::BAD_REQUEST)?;
    let inner = &rest[..end];
    if inner.is_empty() || inner.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((inner, &rest[end + 1..]))
}

fn parse_if_list(s: &str) -> Result<(IfList, &str), StatusCode> {
    let mut rest = skip_ws(s.strip_prefix('(').ok_or(StatusCode::BAD_REQUEST)?);
    let mut terms = Vec::new();
    while !rest.starts_with(')') {
        if rest.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mut negated = false;
        if rest.len() >= 3
            && rest[..3].eq_ignore_ascii_case("not")
            && rest
                .as_bytes()
                .get(3)
                .is_some_and(|b| matches!(b, b' ' | b'\t' | b'<' | b'['))
        {
            negated = true;
            rest = skip_ws(&rest[3..]);
        }
        let (kind, after) = if rest.starts_with('<') {
            let (uri, after) = parse_coded_url(rest)?;
            (IfTermKind::StateToken(uri.to_string()), after)
        } else if let Some(inner) = rest.strip_prefix('[') {
            let inner = skip_ws(inner);
            let (tag, after_tag) = parse_entity_tag(inner).ok_or(StatusCode::BAD_REQUEST)?;
            let after_tag = skip_ws(after_tag);
            let after_bracket = after_tag.strip_prefix(']').ok_or(StatusCode::BAD_REQUEST)?;
            (IfTermKind::EntityTag(tag), after_bracket)
        } else {
            return Err(StatusCode::BAD_REQUEST);
        };
        terms.push(IfTerm { negated, kind });
        rest = skip_ws(after);
    }
    if terms.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((IfList(terms), &rest[1..]))
}

// ----------------------------------------------------------------------------- HTTP-date

/// Parses an HTTP-date (RFC 9110 section 5.6.7): IMF-fixdate, RFC 850 or asctime.
pub(crate) fn parse_http_date(s: &str) -> Option<OffsetDateTime> {
    let s = s.trim();
    parse_imf_fixdate(s)
        .or_else(|| parse_rfc850(s))
        .or_else(|| parse_asctime(s))
}

/// `Sun, 06 Nov 1994 08:49:37 GMT`
fn parse_imf_fixdate(s: &str) -> Option<OffsetDateTime> {
    let (_, rest) = s.split_once(", ")?;
    let parts: Vec<&str> = rest.split_ascii_whitespace().collect();
    if parts.len() != 5 || parts[4] != "GMT" {
        return None;
    }
    let day: u8 = parts[0].parse().ok()?;
    let month = parse_month(parts[1])?;
    let year: i32 = parts[2].parse().ok()?;
    let time = parse_hms(parts[3])?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    Some(date.with_time(time).assume_utc())
}

/// `Sunday, 06-Nov-94 08:49:37 GMT`
fn parse_rfc850(s: &str) -> Option<OffsetDateTime> {
    let (_, rest) = s.split_once(", ")?;
    let parts: Vec<&str> = rest.split_ascii_whitespace().collect();
    if parts.len() != 3 || parts[2] != "GMT" {
        return None;
    }
    let d: Vec<&str> = parts[0].split('-').collect();
    if d.len() != 3 {
        return None;
    }
    let day: u8 = d[0].parse().ok()?;
    let month = parse_month(d[1])?;
    let yy: i32 = d[2].parse().ok()?;
    if !(0..=99).contains(&yy) {
        return None;
    }
    let year = if yy >= 70 { 1900 + yy } else { 2000 + yy };
    let time = parse_hms(parts[1])?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    Some(date.with_time(time).assume_utc())
}

/// `Sun Nov  6 08:49:37 1994`
fn parse_asctime(s: &str) -> Option<OffsetDateTime> {
    let parts: Vec<&str> = s.split_ascii_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let month = parse_month(parts[1])?;
    let day: u8 = parts[2].parse().ok()?;
    let time = parse_hms(parts[3])?;
    let year: i32 = parts[4].parse().ok()?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    Some(date.with_time(time).assume_utc())
}

fn parse_month(m: &str) -> Option<Month> {
    match m {
        "Jan" => Some(Month::January),
        "Feb" => Some(Month::February),
        "Mar" => Some(Month::March),
        "Apr" => Some(Month::April),
        "May" => Some(Month::May),
        "Jun" => Some(Month::June),
        "Jul" => Some(Month::July),
        "Aug" => Some(Month::August),
        "Sep" => Some(Month::September),
        "Oct" => Some(Month::October),
        "Nov" => Some(Month::November),
        "Dec" => Some(Month::December),
        _ => None,
    }
}

fn parse_hms(s: &str) -> Option<Time> {
    let p: Vec<&str> = s.split(':').collect();
    if p.len() != 3 || p.iter().any(|x| x.len() != 2) {
        return None;
    }
    let h: u8 = p[0].parse().ok()?;
    let m: u8 = p[1].parse().ok()?;
    let sec: u8 = p[2].parse().ok()?;
    Time::from_hms(h, m, sec).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_dates_in_all_three_formats() {
        let expected = Date::from_calendar_date(1994, Month::November, 6)
            .unwrap()
            .with_hms(8, 49, 37)
            .unwrap()
            .assume_utc();
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(expected));
        assert_eq!(parse_http_date("not a date"), None);
    }

    #[test]
    fn entity_tag_strong_and_weak_comparison() {
        let strong = parse_entity_tag("\"abc-1\"").unwrap().0;
        let weak = parse_entity_tag("W/\"abc-1\"").unwrap().0;
        assert!(strong.strong_matches("abc-1"));
        assert!(!weak.strong_matches("abc-1"));
        assert!(strong.weak_matches("abc-1"));
        assert!(weak.weak_matches("abc-1"));
    }

    #[test]
    fn parses_if_headers_and_rejects_malformed_syntax() {
        assert!(parse_if_header("(<urn:uuid:123>)").is_ok());
        assert!(parse_if_header("(<DAV:no-lock>)").is_ok());
        assert!(parse_if_header("(Not <DAV:no-lock>)").is_ok());
        assert!(parse_if_header("([\"tag-1\"]) ([W/\"tag-2\"])").is_ok());
        assert!(parse_if_header("</Projects/a.txt> (<urn:uuid:123> [\"tag-1\"])").is_ok());
        assert!(
            parse_if_header("<https://dav.ruum.localhost/Projects/a%20b.txt> ([\"tag-1\"])")
                .is_ok()
        );
        assert_eq!(parse_if_header(""), Err(StatusCode::BAD_REQUEST));
        assert_eq!(parse_if_header("()"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(parse_if_header("garbage"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(parse_if_header("([\"unclosed"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(
            parse_if_header("</Projects/a.txt>"),
            Err(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn dav_no_lock_never_matches() {
        let hdr = parse_if_header("(<DAV:no-lock>)").unwrap();
        let IfHeader::NoTag(lists) = hdr else {
            panic!("no tag");
        };
        assert!(!eval_list(&lists[0], None));

        let hdr = parse_if_header("(Not <DAV:no-lock>)").unwrap();
        let IfHeader::NoTag(lists) = hdr else {
            panic!("no tag");
        };
        assert!(eval_list(&lists[0], None));
    }
}
