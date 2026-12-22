//! What the gateway decides from a request's path, before anything else (card GATEWAY-3).
//!
//! The gateway sends the path to the app as it came, and many app frameworks decode it and resolve
//! its dot segments. So the gateway looks at the path **decoded once, with `/` and `\` as
//! separators**: a path that would become another one in the app is refused, and a path that an app
//! would read as one of the gateway's own never reaches an app.
//!
//! What stays: some Java servers cut a path parameter off a segment and read `/x/..;/.ruum/y` as
//! `/.ruum/y`. The app gets such a path like any other, without the gateway's cookies.

/// Whose path it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// A path that no request may have: a `.` or `..` segment, or no path at all (`OPTIONS *`).
    Nobody,
    /// Under `/.ruum/`: the gateway's.
    Gateway,
    /// Under `/.ruum-report/`: the report origin's, on the platform's host only.
    Report,
    App,
}

/// `path` with its percent encoding decoded once; a `%` that starts no byte stays.
fn decoded(path: &str) -> Vec<u8> {
    let digit = |b: Option<&u8>| char::from(*b?).to_digit(16);
    let mut out = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first == b'%'
            && let (Some(high), Some(low)) = (digit(tail.first()), digit(tail.get(1)))
            && let Ok(byte) = u8::try_from(high * 16 + low)
        {
            out.push(byte);
            rest = &tail[2..];
        } else {
            out.push(*first);
        }
    }
    out
}

/// Whose path `path` is (see the module docs).
pub fn owner(path: &str) -> Owner {
    if !path.starts_with('/') {
        return Owner::Nobody;
    }
    let path = decoded(path);
    let mut segments = path.split(|b| matches!(b, b'/' | b'\\'));
    if segments.clone().any(|s| s == b"." || s == b"..") {
        return Owner::Nobody;
    }
    // Some apps drop empty segments, and some compare without case.
    let first = segments.find(|s| !s.is_empty()).unwrap_or_default();
    if first.eq_ignore_ascii_case(b".ruum") {
        Owner::Gateway
    } else if first.eq_ignore_ascii_case(b".ruum-report") {
        Owner::Report
    } else {
        Owner::App
    }
}

/// Whether a service worker whose script is at `path` could control the gateway's own paths: a
/// script right under `/` has the whole origin as its scope, and it would see the sign-in code in
/// the body of the callback. A script in a folder controls that folder only, because the gateway
/// drops an app's `Service-Worker-Allowed` ([`crate::proxy::clean_response`]). The path is the raw
/// one: browsers do not take `%2F` for a separator here.
///
/// The browser then gets [`crate::pages::worker_removal`] and not the app's script. A refusal would
/// leave a worker in place that an app registered before this rule, because a browser keeps the old
/// script when an update fails.
pub fn worker_sees_gateway(path: &str) -> bool {
    owner(path) != Owner::App || !path[1..].contains('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_belongs_to_whoever_an_app_would_read_it_as() {
        for path in [
            "*",
            "",
            "/..",
            "/.",
            "/x/../.ruum/v1/x",
            "/x/%2e%2e/.ruum/v1/x",
            "/x/.%2E/.ruum/v1/x",
            "/x/%2e/y",
            "/x\\..\\.ruum/v1/x",
            "/x%2F..%2F.ruum/v1/x",
            "/x%5c..%5c.ruum/v1/x",
        ] {
            assert_eq!(owner(path), Owner::Nobody, "{path}");
        }
        for path in [
            "/.ruum",
            "/.ruum/",
            "/.ruum/v1/auth/callback",
            "/%2eruum/v1/x",
            "/%2Er%75um/v1/x",
            "/.ruum%2Fv1/x",
            "/.RUUM/v1/x",
            "//.ruum/v1/x",
            "/\\.ruum/v1/x",
        ] {
            assert_eq!(owner(path), Owner::Gateway, "{path}");
        }
        for path in ["/.ruum-report", "/%2eruum-report/v1/session"] {
            assert_eq!(owner(path), Owner::Report, "{path}");
        }
        for path in [
            "/",
            "/a%2Fb",
            "//a",
            "/a//b",
            "/a/.ruum/x",
            "/.ruumish",
            "/...",
            "/a..b/..;/c",
            "/100%",
            "/%252e%252e/x",
            "/.well-known/x",
        ] {
            assert_eq!(owner(path), Owner::App, "{path}");
        }
    }

    #[test]
    fn a_worker_in_a_folder_does_not_see_the_gateway() {
        for path in [
            "/sw.js",
            "/a%2Fsw.js",
            "/",
            "/.ruum/v1/script.js",
            "/%2eruum/x/sw.js",
        ] {
            assert!(worker_sees_gateway(path), "{path}");
        }
        for path in ["/app/sw.js", "/a/b/sw.js"] {
            assert!(!worker_sees_gateway(path), "{path}");
        }
    }
}
