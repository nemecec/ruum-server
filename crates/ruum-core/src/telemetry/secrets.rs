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

/// Finds the secret values and their encodings in text using compiled Aho-Corasick automatons
/// built once per secret set (backlog T-178). `Debug` shows the counts only.
#[derive(Clone, Default)]
pub struct SecretMatcher {
    /// Compiled multi-pattern automaton over the needles found anywhere in a text.
    needles_ac: Option<redact::CompiledRedactor>,
    /// Count of needles (for `Debug` and `is_empty`).
    needle_count: usize,
    /// Compiled multi-pattern automaton over the lower-case hex forms (mixed-case hex check).
    hex_ac: Option<redact::CompiledRedactor>,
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
            // Browser-only needles (backlog T-175): the browser script and gateway strip query
            // strings / fragments (keeping `?` or `#`), redact IP addresses to `[redacted-ip]`,
            // and redact `cookie:`/`cookie=` headers to `[redacted-cookie]`. Adding those forms
            // here catches secrets split by gateway transformations without over-redacting backend
            // telemetry.
            if browser_forms {
                if let Some(i) = v.find(['?', '#'])
                    && i > 0
                {
                    needles.push(v[..=i].to_owned());
                }
                let ip_form = super::scrub::redact_ips(v);
                if ip_form != v
                    && ip_form != "[redacted-ip]"
                    && ip_form.replace("[redacted-ip]", "").len() >= MIN_RAW_BYTES
                {
                    needles.push(ip_form);
                }
                if let Some(cookie_form) = gateway_cookie_form(v) {
                    needles.push(cookie_form);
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
        let needles_ac = (!needles.is_empty()).then(|| redact::CompiledRedactor::new(&needles));
        let hex_ac = (!hex.is_empty()).then(|| redact::CompiledRedactor::new(&hex));
        SecretMatcher {
            needles_ac,
            needle_count,
            hex_ac,
            whole,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.needle_count == 0 && self.whole.is_empty()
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
        self.needles_ac.as_ref().is_some_and(|ac| ac.any(text))
            || self.mixed_case_hex(text)
            || self.whole_match(text)
    }

    /// A hex form in any mix of cases (`5275756D...6f`).
    fn mixed_case_hex(&self, text: &str) -> bool {
        let Some(hex_ac) = &self.hex_ac else {
            return false;
        };
        if !text.bytes().any(|c| c.is_ascii_uppercase()) {
            return false;
        }
        let lower = text.to_ascii_lowercase();
        hex_ac.any(&lower)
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
        let out = match &self.needles_ac {
            Some(ac) => ac.redact(text),
            None => text.to_owned(),
        };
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

/// The transformed form that the gateway's `redact_cookie_headers` produces when a secret holds
/// `cookie:` or `cookie=` after a non-empty prefix (backlog T-175). If the secret starts at
/// `cookie:`, the gateway already redacted the entire value to `cookie: [redacted-cookie]`.
fn gateway_cookie_form(v: &str) -> Option<String> {
    let lower = v.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut search = 0;
    while let Some(off) = lower[search..].find("cookie") {
        let at = search + off;
        let mut k = at + "cookie".len();
        if k < b.len() && b[k] == b's' {
            k += 1;
        }
        while k < b.len() && matches!(b[k], b'"' | b'\'' | b' ' | b'\t') {
            k += 1;
        }
        if k < b.len() && matches!(b[k], b':' | b'=') {
            if at > 0 {
                return Some(format!("{} [redacted-cookie]", &v[..=k]));
            }
            return None;
        }
        search = at + "cookie".len();
    }
    None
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

    /// Backlog T-175: browser matcher also catches secrets split by the gateway's IP or
    /// cookie-header redaction, without over-redacting ordinary `[redacted-ip]` or
    /// `Cookie: [redacted-cookie]` text.
    #[test]
    fn browser_matcher_catches_gateway_ip_and_cookie_split_secrets() {
        let ip_secret = "tok-10.0.0.1-tail";
        let cookie_secret = "prefix99-cookie:secretval";
        let m = SecretMatcher::for_browser([ip_secret, cookie_secret]);

        let ip_transformed = super::super::scrub::redact_ips(&format!("err {ip_secret} end"));
        assert_eq!(ip_transformed, "err tok-[redacted-ip]-tail end");
        let redacted = m.redact(&ip_transformed).expect("ip-split secret redacted");
        assert!(!redacted.contains("tok-"), "{redacted}");
        assert!(!redacted.contains("-tail"), "{redacted}");
        assert!(!m.contains("peer [redacted-ip] ok"));

        let cookie_transformed = "msg prefix99-cookie: [redacted-cookie]";
        let redacted = m
            .redact(cookie_transformed)
            .expect("cookie-split secret redacted");
        assert!(!redacted.contains("prefix99"), "{redacted}");
        assert!(!m.contains("Cookie: [redacted-cookie]"));
    }

    /// The memory estimate of a browser batch (`BROWSER_SECRET_EXPANSION` in `query.rs`, 128)
    /// covers the forms of hostile text: control characters (6-byte JSON escapes) and `/`.
    #[test]
    fn encoded_forms_stay_within_the_browser_estimate() {
        let n = 4096;
        let v = format!("{}{}", "\u{1f}".repeat(n - 4), " /?x");
        let forms: usize = all_encodings(&v).iter().map(String::len).sum();
        // Two builds of the forms (`encodings` and the short forms), the raw value and its cut
        // form, the extra hex copy, and two copies of the value.
        let peak = 2 * forms + 2 * n + 2 * n + 2 * n;
        assert!(peak <= 128 * n, "{} bytes per byte", peak / n);
    }
}
