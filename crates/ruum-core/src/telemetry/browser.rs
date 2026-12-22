//! Routes, addresses and labels of browser records (design 9.6, review T-5 PV-3): a value that
//! nobody classified is `personal`, also when the field is unknown to the app.
//!
//! - A **route** (`url.path`) and the address of a failed request (`url`) or of a navigation
//!   (`route`) without a confirmed class keep only what cannot name a person: the segments of a
//!   fixed list of common words of routes ([`WORDS`]), versions (`v2`) and the app's own host.
//!   Every other segment becomes its pseudonym: `/clients/mari-tamm` is stored as
//!   `/clients/<person 8f3a91c2d4e5>`. The list is fixed in code, so a stored word says only
//!   that this common word was there. An app that wants readable routes confirms `url.path` as
//!   `normal` (then only the free-text patterns are replaced); confirmed `personal` makes one
//!   pseudonym of the whole route, and `secret` hides it.
//! - The text of a **breadcrumb** or a **failed request** is a template of the browser script
//!   ([`known_template`]) with the label or the address as a field. Any other text of these
//!   records (an older script, a page that writes its own) becomes the field `message`, so the
//!   class of the field decides, and no label is stored readable without a decision.

use super::*;

/// The most segments of a route that are read one by one; the rest becomes one pseudonym.
const MAX_SEGMENTS: usize = 32;

/// Common words of routes, in English and Estonian. No names, no words that are also common
/// first names or surnames, sorted.
const WORDS: &[&str] = &[
    "about",
    "access",
    "account",
    "accounts",
    "activity",
    "add",
    "admin",
    "agenda",
    "alerts",
    "all",
    "analytics",
    "announcements",
    "api",
    "app",
    "apps",
    "archive",
    "article",
    "articles",
    "assets",
    "attachments",
    "audit",
    "auth",
    "billing",
    "blog",
    "board",
    "boards",
    "booking",
    "bookings",
    "calendar",
    "callback",
    "cart",
    "cases",
    "catalog",
    "categories",
    "category",
    "chat",
    "checkout",
    "clients",
    "comments",
    "companies",
    "company",
    "config",
    "contact",
    "contacts",
    "contracts",
    "create",
    "customer",
    "customers",
    "dashboard",
    "data",
    "day",
    "delete",
    "details",
    "devices",
    "docs",
    "documents",
    "download",
    "downloads",
    "drafts",
    "edit",
    "employees",
    "en",
    "error",
    "errors",
    "et",
    "event",
    "events",
    "expenses",
    "export",
    "faq",
    "favorites",
    "feed",
    "feedback",
    "files",
    "folders",
    "form",
    "forms",
    "gallery",
    "graphql",
    "groups",
    "health",
    "help",
    "history",
    "home",
    "hours",
    "image",
    "images",
    "import",
    "inbox",
    "index",
    "info",
    "invite",
    "invoice",
    "invoices",
    "issues",
    "item",
    "items",
    "jobs",
    "legal",
    "library",
    "list",
    "log",
    "login",
    "logout",
    "logs",
    "map",
    "media",
    "members",
    "menu",
    "messages",
    "month",
    "new",
    "news",
    "notes",
    "notifications",
    "oauth",
    "order",
    "orders",
    "overview",
    "pages",
    "password",
    "patients",
    "payment",
    "payments",
    "people",
    "photos",
    "plans",
    "posts",
    "preferences",
    "preview",
    "pricing",
    "print",
    "privacy",
    "product",
    "products",
    "profile",
    "profiles",
    "project",
    "projects",
    "public",
    "quotes",
    "receipts",
    "records",
    "register",
    "reports",
    "requests",
    "reset",
    "results",
    "review",
    "reviews",
    "roles",
    "rooms",
    "schedule",
    "search",
    "security",
    "services",
    "session",
    "sessions",
    "settings",
    "setup",
    "share",
    "shop",
    "sign",
    "signup",
    "static",
    "stats",
    "status",
    "stock",
    "store",
    "summary",
    "support",
    "tags",
    "tasks",
    "team",
    "teams",
    "templates",
    "terms",
    "tickets",
    "timesheet",
    "timesheets",
    "today",
    "tools",
    "transactions",
    "upload",
    "uploads",
    "user",
    "users",
    "v",
    "verify",
    "videos",
    "week",
    "year",
    // Estonian
    "ajalugu",
    "aruanded",
    "arved",
    "avaleht",
    "dokumendid",
    "failid",
    "kalender",
    "kasutajad",
    "kliendid",
    "kontakt",
    "kontaktid",
    "konto",
    "makse",
    "maksed",
    "meist",
    "muuda",
    "otsing",
    "projektid",
    "seaded",
    "teated",
    "tellimus",
    "tellimused",
    "toode",
    "tooted",
    "tunnid",
];

/// File endings that a word of a route may have.
const ENDINGS: &[&str] = &[
    "css", "csv", "gif", "htm", "html", "ico", "jpg", "js", "json", "pdf", "php", "png", "svg",
    "txt", "webp", "xml",
];

/// Whether a segment is made of listed words only (`orders`, `sign-up`, `index.html`, `v2`).
fn is_common(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    let stem = match lower.rsplit_once('.') {
        Some((stem, ending)) if ENDINGS.contains(&ending) => stem,
        _ => &lower,
    };
    let word = |w: &str| WORDS.contains(&w) || matches!(w, "in" | "up" | "out" | "my" | "me");
    let version = stem
        .strip_prefix('v')
        .is_some_and(|n| matches!(n.len(), 1 | 2) && n.bytes().all(|c| c.is_ascii_digit()));
    version || stem.split(['-', '_']).all(word)
}

/// One segment of an unclassified route.
fn segment(
    raw: &str,
    matcher: &secrets::SecretMatcher,
    pseudonymizer: &HmacPseudonymizer,
    report: &mut IngestReport,
) -> String {
    if raw.is_empty() || is_common(raw) {
        return raw.to_owned();
    }
    let decoded = scrub::percent_decoded(raw);
    if decoded.parse::<std::net::IpAddr>().is_ok() || raw == REDACTED_IP {
        return REDACTED_IP.to_owned();
    }
    let hidden = |s: &str| {
        s.contains(crate::runtime::redact::REDACTED)
            || matcher.contains(s)
            || scrub::find(s)
                .iter()
                .any(|m| m.pattern.found() == scrub::Found::Hidden)
    };
    if hidden(raw) || hidden(&decoded) {
        report.hidden += 1;
        return crate::runtime::redact::REDACTED.to_owned();
    }
    report.pseudonymized += 1;
    scrub::person_marker(&scrub::canonical_value(&decoded), pseudonymizer)
}

const REDACTED_IP: &str = "[redacted-ip]";

/// A route or address (`/clients/7`, `https://shop.example/clients/7`, `api/orders`) with the
/// segments that nobody classified as pseudonyms.
fn by_segment(
    path: &str,
    host: Option<&str>,
    matcher: &secrets::SecretMatcher,
    pseudonymizer: &HmacPseudonymizer,
    report: &mut IngestReport,
) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    for scheme in ["https://", "http://", "wss://", "ws://", "//"] {
        let Some(after) = rest.strip_prefix(scheme) else {
            continue;
        };
        out.push_str(scheme);
        let (authority, tail) = after.split_at(after.find('/').unwrap_or(after.len()));
        let own = host.is_some_and(|h| h.eq_ignore_ascii_case(authority));
        if own {
            out.push_str(authority);
        } else {
            out.push_str(&segment(authority, matcher, pseudonymizer, report));
        }
        rest = tail;
        break;
    }
    let mut parts = rest.splitn(MAX_SEGMENTS, '/');
    if let Some(first) = parts.next() {
        out.push_str(&segment(first, matcher, pseudonymizer, report));
    }
    for part in parts {
        out.push('/');
        out.push_str(&segment(part, matcher, pseudonymizer, report));
    }
    out
}

/// The stored form of a browser route or address, by the class of `field` (the module docs).
/// `None` for an empty one. `host`: the app's own host, which an address may show.
pub(super) fn scrub_route(
    route: &str,
    field: &str,
    host: Option<&str>,
    classes: &FieldClasses,
    pseudonymizer: &HmacPseudonymizer,
    matcher: &secrets::SecretMatcher,
    report: &mut IngestReport,
) -> Option<StoredValue> {
    // Secrets first, on the route as sent: the gateway keeps the `?` or `#` where it cut, so a
    // secret with one inside still matches (Kimi re-check of the G-2 review fixes, finding 1).
    let route = match matcher.redact(route) {
        Some(r) => {
            report.secrets_redacted += 1;
            r
        }
        None => route.to_owned(),
    };
    let path = route.split(['?', '#']).next().unwrap_or_default().trim();
    if path.is_empty() {
        return None;
    }
    // Defense in depth (the gateway already did it): a path segment that is an IP address is
    // never stored.
    let path = &path
        .split('/')
        .map(|seg| {
            if seg.parse::<std::net::IpAddr>().is_ok() {
                REDACTED_IP
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    let confirmed = classes
        .get(FieldKind::LogField, field)
        .is_some_and(|c| c.confirmed);
    let shown = match classify::effective_class(field, FieldKind::LogField, classes) {
        FieldClass::Secret => {
            report.hidden += 1;
            return Some(StoredValue::Hidden(HiddenValue::SECRET));
        }
        FieldClass::Personal if confirmed => {
            if matcher.contains(path) {
                report.secrets_redacted += 1;
                return Some(StoredValue::Hidden(HiddenValue::SECRET));
            }
            report.pseudonymized += 1;
            return Some(StoredValue::Pseudonym(classify::person_pseudonym(
                pseudonymizer,
                &AttrValue::Str(path.clone()),
            )));
        }
        // Nobody decided: personal, segment by segment.
        FieldClass::Personal => by_segment(path, host, matcher, pseudonymizer, report),
        FieldClass::Normal => {
            let (scrubbed, counts) = scrub::scrub(path, pseudonymizer);
            report.hidden += counts.hidden;
            report.pseudonymized += counts.pseudonymized;
            scrubbed
        }
    };
    // A marker can build a secret again, or be one.
    Some(StoredValue::Text(match matcher.redact(&shown) {
        Some(r) => {
            report.secrets_redacted += 1;
            r
        }
        None => shown,
    }))
}

/// The kinds whose text comes from the page's content or addresses.
fn describes_the_page(kind: &str) -> bool {
    matches!(kind, "breadcrumb" | "failed_request")
}

/// Whether a template is one that the browser script writes: `click`, `click <tag> {label}`,
/// `navigate {route}`, `<METHOD> {url} -> <status>`. No part of it comes from the page.
fn known_template(kind: &str, template: &str) -> bool {
    const METHODS: &[&str] = &[
        "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "OTHER",
    ];
    if kind == "breadcrumb" {
        return matches!(
            template,
            "click a"
                | "click button"
                | "click other"
                | "click a {label}"
                | "click button {label}"
                | "click other {label}"
                | "navigate {route}"
        );
    }
    template.split_once(" {url} -> ").is_some_and(|(m, s)| {
        METHODS.contains(&m)
            && (s == "network_error"
                || s == "0"
                || (s.len() == 3 && s.bytes().all(|c| c.is_ascii_digit())))
    })
}

/// Makes the text of a breadcrumb or a failed request a field, unless it is a template of the
/// browser script (the module docs).
pub(super) fn name_the_text(kind: &str, record: &mut LogRecord) {
    if !describes_the_page(kind) {
        return;
    }
    let (text, mut fields) = match &mut record.body {
        LogBody::Template { template, .. } if known_template(kind, template) => return,
        LogBody::Template { template, fields } => {
            (std::mem::take(template), std::mem::take(fields))
        }
        LogBody::Text(t) => (std::mem::take(t), Vec::new()),
    };
    fields.retain(|a| a.key != "message");
    fields.insert(0, Attribute::new("message", text));
    record.body = LogBody::Template {
        template: format!("{} {{message}}", kind.replace('_', " ")),
        fields,
    };
}

/// The address fields of a breadcrumb or a failed request before the classes make one pseudonym
/// of each: `url` and `route`.
pub(super) fn addresses(kind: &str, record: &LogRecord) -> Vec<(&'static str, String)> {
    let LogBody::Template { fields, .. } = &record.body else {
        return Vec::new();
    };
    if !describes_the_page(kind) {
        return Vec::new();
    }
    ["url", "route"]
        .into_iter()
        .filter_map(|name| {
            fields.iter().find_map(|a| match &a.value {
                AttrValue::Str(s) if a.key == name => Some((name, s.clone())),
                _ => None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_list_is_lower_case_and_has_no_word_twice() {
        let mut seen = BTreeSet::new();
        for w in WORDS {
            assert!(w.bytes().all(|c| c.is_ascii_lowercase()), "{w}");
            assert!(seen.insert(w), "{w} is listed twice");
        }
    }

    #[test]
    fn only_templates_of_the_script_stay_templates() {
        for (kind, t) in [
            ("breadcrumb", "click a {label}"),
            ("breadcrumb", "navigate {route}"),
            ("failed_request", "GET {url} -> 404"),
            ("failed_request", "POST {url} -> network_error"),
        ] {
            assert!(known_template(kind, t), "{t}");
        }
        for (kind, t) in [
            ("breadcrumb", "click a Mari Tamm"),
            ("breadcrumb", "GET {url} -> 404"),
            ("failed_request", "GET /clients/mari -> 404"),
            ("failed_request", "MARI {url} -> 404"),
            ("failed_request", "GET {url} -> mari"),
        ] {
            assert!(!known_template(kind, t), "{t}");
        }
    }
}
