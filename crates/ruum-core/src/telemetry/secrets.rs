//! The secret matcher: the first stage of the pipeline (review R6).
//!
//! It is built from the app's current and previous secret values and the workload token.
//! OTel spans reach the processor without passing the runtime's log shipper, so the processor
//! redacts too. Exact matches use `runtime::redact` (the same redactor as the log shipper); this
//! module adds the common encodings of each value as more needles:
//!
//! - standard and URL-safe base64, with and without padding, at the three alignments (the
//!   characters that only the value's bytes decide, so the value matches also inside a longer
//!   base64 text such as `user:value` in a `Basic` header);
//! - the full base64 form with padding (standard and URL-safe), so the form of a 4 or 5 byte
//!   value is long enough to match;
//! - hex, in any mix of upper and lower case (the lower case needle is also looked for in an
//!   ASCII-lowercased copy of a text that has upper case letters);
//! - percent-encoding (upper and lower case escapes, and the form variant with `+` for a space);
//! - JSON string escaping (once and twice, and with `\/`).
//!
//! It also reads each text in decoded forms and looks for every needle in them: percent-decoded
//! (`%XX` once, also with `+` read as a space, and twice for double encoding) and
//! JSON-unescaped (`\"`, `\\`, `\/`, `\uXXXX` and the one-letter escapes). So a partial
//! percent-encoding that keeps some reserved characters (JS `encodeURI` keeps `/` and `+`,
//! Python `quote` keeps `/`), a percent-encoded base64 form and a JSON `\uXXXX` escape all match
//! without a needle of their own.
//!
//! # Short secrets and short forms
//!
//! A secret shorter than [`MIN_RAW_BYTES`] and an encoded form shorter than
//! [`MIN_ENCODED_BYTES`] would hide too much ordinary text as a substring. They match as a
//! *whole*: a value (trimmed) that equals one, a whitespace-separated word that equals one, or
//! a run of letters and digits that equals one (`pin=abc`, `"abc"`). For a short secret the
//! forms are the raw value and its encodings of at least [`MIN_RAW_BYTES`] characters (`YWI=`
//! yes, `YQ` no). This over-matches: a secret `abc` hides every value and every word `abc`.
//! That is a hidden value, never a leak.
//!
//! # What it cannot catch
//!
//! - A value split across two records or two values (`"sk_" + rest` in two fields).
//! - A value that app code transformed in another way: hashed, encrypted, compressed, cut (except
//!   in [`SecretMatcher::for_browser`], which adds the cut form up to `?`/`#` and the gateway's
//!   IP/cookie-header redacted forms — backlog T-175; combinations of gateway transformations with
//!   other encodings remain a known limit), reversed, upper-cased, or in an encoding not listed
//!   above (base32, UTF-16, a custom escape, more than two rounds of percent-encoding, a mix of
//!   two encodings other than the decoded forms above).
//! - A short secret or a short form inside a longer run of letters and digits (`xabcx` for the
//!   secret `abc`), and the 1-character encodings of a 1-byte secret. The real fix is a minimum
//!   length when a secret is entered (a contract change, for the panel).
//! - Secrets that are not given to it (the app's own keys from elsewhere): the deny-list and the
//!   token patterns of the free-text scrubber cover part of those.

use super::scrub;
use crate::runtime::redact;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use std::collections::HashSet;
use std::fmt;

/// A secret shorter than this matches only as a whole value or word (see the module doc).
pub const MIN_RAW_BYTES: usize = 4;
/// An encoded form shorter than this matches only as a whole value or word.
pub const MIN_ENCODED_BYTES: usize = 8;

/// The markers in order of preference, the same list as `runtime::redact`: the matcher uses
/// the first one in which it finds no secret in any form, so a marker never shows a secret
/// (the secret `secret`, Kimi review of run 12, finding 1). The empty marker holds none.
const MARKERS: [&str; 4] = [redact::REDACTED, "<hidden>", "***", ""];

/// Up to this many bytes of forms, a matcher compiles them into one automaton (backlog T-178). The
/// automaton takes about 100 times the bytes of its forms (at most 2 MiB here), so a larger set is
/// looked for form by form, as slowly as before.
pub const MAX_COMPILED_BYTES: usize = 16 * 1024;

/// The forms that are found anywhere in a text.
#[derive(Clone)]
enum Needles {
    Compiled(redact::CompiledRedactor),
    Listed(Vec<String>),
}

impl Default for Needles {
    fn default() -> Self {
        Needles::Listed(Vec::new())
    }
}

impl Needles {
    fn new(forms: Vec<String>, compile: bool) -> Self {
        if compile && !forms.is_empty() {
            Needles::Compiled(redact::CompiledRedactor::new(&forms))
        } else {
            Needles::Listed(forms)
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Needles::Listed(l) if l.is_empty())
    }

    fn any(&self, text: &str) -> bool {
        match self {
            Needles::Compiled(c) => c.any(text),
            Needles::Listed(l) => l.iter().any(|n| text.contains(n.as_str())),
        }
    }

    fn redact(&self, text: &str) -> String {
        match self {
            Needles::Compiled(c) => c.redact(text),
            Needles::Listed(l) if l.is_empty() => text.to_owned(),
            Needles::Listed(l) => {
                let refs: Vec<&str> = l.iter().map(String::as_str).collect();
                redact::redact(text, &refs)
            }
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Needles::Compiled(c) => c.heap_bytes(),
            Needles::Listed(l) => l.iter().map(|n| n.capacity() + 40).sum(),
        }
    }
}

/// Finds the secret values and their encodings in text. `Debug` shows the counts only.
#[derive(Clone, Default)]
pub struct SecretMatcher {
    /// Found anywhere in a text.
    needles: Needles,
    needle_count: usize,
    /// The lower case hex form of each secret: also found in an ASCII-lowercased copy of the
    /// text (mixed-case hex).
    hex: Needles,
    /// Short secrets and short forms: found only as a whole value, word or run of letters and
    /// digits.
    whole: HashSet<String>,
}

impl fmt::Debug for SecretMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SecretMatcher({} needles, {} whole forms)",
            self.needle_count,
            self.whole.len()
        )
    }
}

impl SecretMatcher {
    /// Builds a matcher for backend telemetry (no browser `?`/`#` cut forms or gateway
    /// transformation needles; backlog T-175).
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        Self::build(values, false)
    }

    /// Builds a matcher for browser telemetry, adding the `?`/`#` cut forms and gateway
    /// IP/cookie-header transformed forms so gateway cleaning cannot split a secret before core
    /// redaction (card G-2, backlog T-175, T-178).
    pub fn for_browser<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        Self::build(values, true)
    }

    fn build<'a>(values: impl IntoIterator<Item = &'a str>, browser_forms: bool) -> Self {
        let mut needles = Vec::new();
        let mut hex = Vec::new();
        let mut whole = HashSet::new();
        for v in values {
            if v.is_empty() {
                continue;
            }
            if browser_forms {
                // The browser script and the app gateway cut a query string or fragment where it
                // starts and keep the `?` or `#` (card G-2): a value with one inside reaches the
                // core as its part up to and including the first `?` or `#`. That cut form is a
                // needle at any length (at least one byte before the `?` or `#`), also when the
                // `?` or `#` ends the value: the scrubbers keep it right after the part, so a
                // short one may hide a few more bytes of ordinary text, never show a secret (Kimi
                // re-checks of the G-2 review fixes).
                if let Some(i) = v.find(['?', '#'])
                    && i > 0
                {
                    needles.push(v[..=i].to_owned());
                }
                // The gateway also replaces cookie headers and IP addresses, which may be a part
                // of a value (backlog T-175). What it leaves of the value is a form with the
                // length rules of the encoded forms, counted without the markers: a value that
                // is little more than an address would hide every address in ordinary text.
                let form = scrub::redact_ips(&scrub::redact_cookie_headers(v));
                if form != v {
                    match own_chars(&form) {
                        n if n >= MIN_ENCODED_BYTES => needles.push(form),
                        n if n >= MIN_RAW_BYTES => {
                            whole.insert(form);
                        }
                        _ => {}
                    }
                }
            }
            if v.len() < MIN_RAW_BYTES {
                whole.insert(v.to_owned());
                whole.extend(
                    all_encodings(v)
                        .into_iter()
                        .filter(|e| e.len() >= MIN_RAW_BYTES),
                );
                continue;
            }
            needles.push(v.to_owned());
            needles.extend(encodings(v));
            whole.extend(
                all_encodings(v)
                    .into_iter()
                    .filter(|e| e.len() < MIN_ENCODED_BYTES),
            );
            hex.push(hex::encode(v.as_bytes()));
        }
        needles.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        needles.dedup();
        hex.sort();
        hex.dedup();
        let needle_count = needles.len();
        let bytes: usize = needles.iter().chain(&hex).map(String::len).sum();
        let compile = bytes <= MAX_COMPILED_BYTES;
        SecretMatcher {
            needles: Needles::new(needles, compile),
            needle_count,
            hex: Needles::new(hex, compile),
            whole,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.needles.is_empty() && self.whole.is_empty()
    }

    /// The memory that this matcher holds, for the bounds of the caches.
    pub fn heap_bytes(&self) -> usize {
        self.needles.heap_bytes()
            + self.hex.heap_bytes()
            + self.whole.iter().map(|w| w.capacity() + 40).sum::<usize>()
    }

    /// Whether the text holds a secret in any form: a needle in the text or in one of its
    /// decoded forms ([`decoded`]).
    pub fn contains(&self, text: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        self.contains_needle(text) || decoded(text).iter().any(|d| self.contains_needle(d))
    }

    fn contains_needle(&self, text: &str) -> bool {
        self.needles.any(text) || self.mixed_case_hex(text) || self.whole_match(text)
    }

    /// A hex form in any mix of cases (`5275756D...6f`).
    fn mixed_case_hex(&self, text: &str) -> bool {
        if self.hex.is_empty() || !text.bytes().any(|c| c.is_ascii_uppercase()) {
            return false;
        }
        self.hex.any(&text.to_ascii_lowercase())
    }

    /// A short secret or short form as the whole (trimmed) text, a whitespace-separated word
    /// or a run of letters and digits.
    fn whole_match(&self, text: &str) -> bool {
        if self.whole.is_empty() {
            return false;
        }
        let t = text.trim();
        self.whole.contains(t)
            || t.split_whitespace().any(|w| self.whole.contains(w))
            || t.split(|c: char| !c.is_alphanumeric())
                .any(|w| !w.is_empty() && self.whole.contains(w))
    }

    /// The marker of this matcher: the first of [`MARKERS`] in which [`Self::contains`] finds
    /// nothing.
    pub fn marker(&self) -> &'static str {
        MARKERS
            .into_iter()
            .find(|m| !self.contains(m))
            .unwrap_or("")
    }

    /// The text with every match replaced by the marker ([`redact::REDACTED`], or
    /// [`Self::marker`] when a secret is part of it); `None` when there is no match. A secret
    /// that only a decoded form, the mixed-case hex check or a whole match shows: the
    /// whitespace-separated word that holds it becomes the marker; when no single word holds
    /// it, the whole text does. The result never holds a secret in a form that
    /// [`Self::contains`] finds.
    pub fn redact(&self, text: &str) -> Option<String> {
        if !self.contains(text) {
            return None;
        }
        let out = self.needles.redact(text);
        if !self.contains(&out) {
            return Some(out);
        }
        let marker = self.marker();
        let mut words = String::with_capacity(out.len());
        for piece in out.split_inclusive(char::is_whitespace) {
            let (word, space) = piece.split_at(piece.trim_end_matches(char::is_whitespace).len());
            if !word.is_empty() && self.contains(word) {
                words.push_str(marker);
            } else {
                words.push_str(word);
            }
            words.push_str(space);
        }
        if self.contains(&words) {
            return Some(marker.to_owned());
        }
        Some(words)
    }
}

/// The decoded forms of a text in which the matcher also looks for its needles: percent-decoded
/// (`%XX`; also with `+` as a space) and JSON-unescaped, each applied once and then once more to
/// its own results. Forms equal to the text or to an earlier form are left out; a text without
/// `%`, `+` or `\` has none. At most 12 forms, each no longer than the text.
pub fn decoded(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if !text.contains(['%', '+', '\\']) {
        return out;
    }
    let mut frontier = vec![text.to_owned()];
    for _ in 0..2 {
        let mut next = Vec::new();
        for t in &frontier {
            for d in [
                percent_decode(t, false),
                percent_decode(t, true),
                json_unescape(t),
            ]
            .into_iter()
            .flatten()
            {
                if d != text && !out.contains(&d) {
                    out.push(d.clone());
                    next.push(d);
                }
            }
        }
        frontier = next;
    }
    out
}

/// `%XX` replaced by its byte (a `%` without two hex digits stays), and `+` by a space when
/// `plus`. Bytes that are not UTF-8 become U+FFFD: a needle is UTF-8, so a needle in the bytes
/// stays whole. `None` when there is nothing to decode.
fn percent_decode(text: &str, plus: bool) -> Option<String> {
    if !text.contains('%') && !(plus && text.contains('+')) {
        return None;
    }
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len()
                && b[i + 1].is_ascii_hexdigit()
                && b[i + 2].is_ascii_hexdigit() =>
            {
                out.push((hex_val(b[i + 1]) << 4) | hex_val(b[i + 2]));
                i += 3;
            }
            b'+' if plus => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn hex_val(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

/// JSON string escapes resolved: `\"`, `\\`, `\/`, `\b`, `\f`, `\n`, `\r`, `\t` and
/// `\uXXXX` (with surrogate pairs; a lone surrogate becomes U+FFFD). Other backslashes stay.
/// `None` when the text has no backslash.
fn json_unescape(text: &str) -> Option<String> {
    if !text.contains('\\') {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let esc = &rest[at..];
        let (decoded, used) = match esc[1..].chars().next() {
            Some('"') => ('"', 2),
            Some('\\') => ('\\', 2),
            Some('/') => ('/', 2),
            Some('b') => ('\u{8}', 2),
            Some('f') => ('\u{c}', 2),
            Some('n') => ('\n', 2),
            Some('r') => ('\r', 2),
            Some('t') => ('\t', 2),
            Some('u') => unicode_escape(esc).unwrap_or(('\\', 1)),
            _ => ('\\', 1),
        };
        out.push(decoded);
        rest = &esc[used..];
    }
    out.push_str(rest);
    Some(out)
}

/// The character of `\uXXXX` (or a surrogate pair `\uD8XX\uDCXX`) at the start of `esc`, and
/// the bytes it used.
fn unicode_escape(esc: &str) -> Option<(char, usize)> {
    let unit = |s: &str| -> Option<u32> {
        let h = s.get(2..6)?;
        if s.starts_with("\\u") && h.bytes().all(|c| c.is_ascii_hexdigit()) {
            u32::from_str_radix(h, 16).ok()
        } else {
            None
        }
    };
    let hi = unit(esc)?;
    if (0xD800..0xDC00).contains(&hi) {
        if let Some(lo) = esc.get(6..).and_then(unit)
            && (0xDC00..0xE000).contains(&lo)
        {
            let c = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
            return Some((char::from_u32(c).unwrap_or('\u{fffd}'), 12));
        }
        return Some(('\u{fffd}', 6));
    }
    Some((char::from_u32(hi).unwrap_or('\u{fffd}'), 6))
}

/// The encoded forms of a value (without the value itself), each at least
/// [`MIN_ENCODED_BYTES`] long and different from the value.
pub fn encodings(value: &str) -> Vec<String> {
    let mut out = all_encodings(value);
    out.retain(|e| e.len() >= MIN_ENCODED_BYTES);
    out
}

/// Every encoded form of a value, of any length, non-empty and different from the value.
fn all_encodings(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    for engine in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
        for shift in 0..3 {
            out.push(base64_core(engine, bytes, shift));
        }
    }
    // The full forms with padding: for a value of 4 or 5 bytes the cores are shorter than
    // `MIN_ENCODED_BYTES`, but the padded form (`YWJjZA==`) is not.
    out.push(STANDARD.encode(bytes));
    out.push(URL_SAFE.encode(bytes));
    out.push(STANDARD_NO_PAD.encode(bytes));
    out.push(URL_SAFE_NO_PAD.encode(bytes));
    out.push(hex::encode(bytes));
    out.push(hex::encode_upper(bytes));
    let pct = percent(bytes, true);
    out.push(pct.replace("%20", "+"));
    out.push(pct);
    out.push(percent(bytes, false));
    let json = json_escape(value);
    out.push(json_escape(&json));
    out.push(json.replace('/', "\\/"));
    out.push(json);
    out.retain(|e| !e.is_empty() && e != value);
    out.sort();
    out.dedup();
    out
}

/// The base64 characters that only the value decides when `shift` unknown bytes come before
/// it: the encoding of `shift` zero bytes and the value, without the characters that hold bits
/// of the bytes before or after.
pub(crate) fn base64_core(
    engine: &base64::engine::GeneralPurpose,
    bytes: &[u8],
    shift: usize,
) -> String {
    let mut buf = vec![0u8; shift];
    buf.extend_from_slice(bytes);
    let enc = engine.encode(&buf);
    let start = (shift * 8).div_ceil(6);
    let end = ((shift + bytes.len()) * 8) / 6;
    if end <= start {
        return String::new();
    }
    enc[start..end].to_owned()
}

/// Percent-encoding of every byte outside the unreserved set of RFC 3986.
fn percent(bytes: &[u8], upper: bool) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            s.push(b as char);
        } else if upper {
            s.push_str(&format!("%{b:02X}"));
        } else {
            s.push_str(&format!("%{b:02x}"));
        }
    }
    s
}

/// How many letters and digits of a value are left in its form after the gateway's cleaning:
/// without the markers, the word `cookie`, a URL scheme and the port after an address, which stand
/// in ordinary text too.
fn own_chars(form: &str) -> usize {
    let form = form.split_once("://").map_or(form, |(_, rest)| rest);
    let mut n = 0;
    let mut lines = form.split(scrub::COOKIE_MARKER).peekable();
    while let Some(mut part) = lines.next() {
        if lines.peek().is_some() {
            // ASCII lower case keeps every byte position.
            let at = part.to_ascii_lowercase().rfind("cookie");
            part = &part[..at.unwrap_or(part.len())];
        }
        for (i, piece) in part.split(scrub::IP_MARKER).enumerate() {
            let piece = match piece.strip_prefix(':') {
                Some(port) if i > 0 => port.trim_start_matches(|c: char| c.is_ascii_digit()),
                _ => piece,
            };
            n += piece.chars().filter(|c| c.is_alphanumeric()).count();
        }
    }
    n
}

/// The value as the inside of a JSON string.
fn json_escape(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    /// Kimi re-checks of the G-2 review fixes & backlog T-175: the cut form of a secret with a `?`
    /// or `#` is redacted by the browser matcher, while the backend matcher does not over-redact
    /// short cut prefixes like `a?` for `a?xyz`.
    #[test]
    fn cut_forms_of_secrets_are_redacted() {
        for (secret, text) in [
            (
                "quiet-lantern-orchard?tail",
                "key=quiet-lantern-orchard? end",
            ),
            ("ab_cd?tail", "/keys/ab_cd?"),
            ("a-b c#tail", "x a-b c# y"),
            ("ab?", "/keys/ab?"),
            ("kq7zw?tail", "key=kq7zw?"),
        ] {
            let m = SecretMatcher::for_browser([secret]);
            let out = m.redact(text).unwrap_or_else(|| text.to_owned());
            let before = &secret[..secret.find(['?', '#']).unwrap()];
            assert!(!out.contains(before), "{secret:?}: {out:?}");
        }
        // Backend matcher must not apply cut forms (T-175).
        let backend = SecretMatcher::new(["a?xyz"]);
        assert!(!backend.contains("is a? ok"));
        assert!(backend.contains("leak a?xyz here"));
    }

    /// Backlog T-175: the browser matcher also finds what the gateway's IP and cookie rules leave
    /// of a secret; the backend matcher has no such form.
    #[test]
    fn browser_matcher_catches_gateway_ip_and_cookie_split_secrets() {
        for (secret, left) in [
            ("token-10.0.0.1-tail", "token-"),
            ("postgres://app:hunter2xy@10.0.0.1:5432/db", "hunter2xy"),
            ("prefix99-cookie:secretval", "prefix99"),
            ("prefix99-cookie=abc\nsecond-line-77", "second-line-77"),
            // Four to seven own characters: only as a word of its own.
            ("tok-10.0.0.1-end", "tok-"),
        ] {
            let text = format!("err {secret} end");
            let clean = scrub::redact_ips(&scrub::redact_cookie_headers(&text));
            assert!(clean.contains(left), "{clean:?}");
            assert!(!clean.contains(secret), "{clean:?}");
            let out = SecretMatcher::for_browser([secret])
                .redact(&clean)
                .unwrap_or_else(|| panic!("{clean:?} is not redacted"));
            assert!(!out.contains(left), "{secret:?}: {out:?}");
            assert!(!SecretMatcher::new([secret]).contains(&clean));
        }
    }

    /// A short secret, or one that is little more than an address, blanks no ordinary text.
    #[test]
    fn gateway_forms_of_common_secrets_keep_ordinary_text() {
        let m = SecretMatcher::for_browser([
            "10.0.0.1",
            "10.0.0.1:8080",
            "http://10.0.0.1:8080",
            "id=10.0.0.1",
            "a cookie: xyzw",
            "Cookie: abcdefgh",
        ]);
        for text in [
            "peer [redacted-ip] ok",
            "connect [redacted-ip]:8080 refused",
            "GET http://[redacted-ip]:8080 failed",
            "id=[redacted-ip]",
            "sent a cookie: [redacted-cookie]",
            "Cookie: [redacted-cookie]",
        ] {
            assert_eq!(m.redact(text), None, "{text:?}");
        }
    }

    /// The compiled matcher and the list answer the same, and the size of the compiled one is
    /// bounded.
    #[test]
    fn a_compiled_matcher_answers_like_the_list_and_stays_small() {
        let few = ["Fx7pQ2wire-secret", "a?xyz/abc", "k9Wd+long value"];
        let compiled = SecretMatcher::for_browser(few);
        assert!(matches!(compiled.needles, Needles::Compiled(_)));
        let filler: Vec<String> = (0..64).map(|i| format!("filler-{i:0>60}")).collect();
        let listed =
            SecretMatcher::for_browser(few.into_iter().chain(filler.iter().map(String::as_str)));
        assert!(matches!(listed.needles, Needles::Listed(_)));
        for secret in few {
            for form in encodings(secret).into_iter().chain([secret.to_owned()]) {
                for text in [form.clone(), format!("x {form}, y"), form.to_uppercase()] {
                    assert_eq!(compiled.redact(&text), listed.redact(&text), "{text:?}");
                }
            }
        }
        assert_eq!(compiled.redact("nothing here"), None);
        let mut largest = 0;
        for n in 1..64 {
            let m = SecretMatcher::for_browser(filler[..n].iter().map(String::as_str));
            if matches!(m.needles, Needles::Compiled(_)) {
                largest = largest.max(m.heap_bytes());
            }
        }
        assert!(largest > 0 && largest <= 2 * 1024 * 1024, "{largest}");
    }

    /// The memory estimate of a browser batch (`BROWSER_SECRET_EXPANSION` in `query.rs`, 128)
    /// covers the forms of hostile text: control characters (6-byte JSON escapes) and `/`.
    #[test]
    fn encoded_forms_stay_within_the_browser_estimate() {
        let n = 4096;
        let v = format!("{}{}", "\u{1f}".repeat(n - 4), " /?x");
        let forms: usize = all_encodings(&v).iter().map(String::len).sum();
        // Two builds of the forms (`encodings` and the short forms), the raw value and its cut
        // form, the extra hex copy, two copies of the value, and the form that the gateway leaves
        // of a value of short addresses. The compiled automaton comes on top, at most 2 MiB for
        // each batch (`MAX_COMPILED_BYTES`).
        let peak = 2 * forms + 2 * n + 2 * n + 2 * n + 4 * n;
        assert!(peak <= 128 * n, "{} bytes per byte", peak / n);
    }
}
