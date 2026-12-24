//! The free-text scrubber (design 9.6): a log message without a template, an exception
//! message, a span name or event name is `personal` and scrubbed with patterns only (no name
//! recognition in step 3).
//!
//! | Pattern | Becomes |
//! |---|---|
//! | Known token prefixes (`ruum_appkey_`, `sk_live_`, `sk_test_`, `rk_live_`, `ghp_`, `gho_`, `ghs_`, `github_pat_`, `xoxb-`, `xoxp-`, `glpat-`, `AKIA` + 16) | hidden |
//! | `Bearer <token>` (the token) | hidden |
//! | JWT shape (`eyJ...` with two dots) | hidden |
//! | Emails, with letters of any script (`jüri.tamm@acme.ee`, `mari@õun.ee`) | pseudonym |
//! | IBANs (mod-97 checked, with or without group spaces) | pseudonym |
//! | Payment card numbers (13 to 19 digits, Luhn checked, with spaces or dashes) | hidden |
//! | Phone numbers (E.164 `+` and 8 to 15 digits; national forms of 9 to 15 digits with spaces, dashes or an area code in parentheses, or with a leading `0`; North American numbers of 10 digits, or `1` and 10 digits, without separators or as `415.555.2671` or `1.415.555.2671`, with a valid area code and exchange, not part of a decimal number) | pseudonym |
//! | Personal codes of Estonia (and Lithuania, the same form): 11 digits, a real date and the check digit, also after `EE` or `LT` | pseudonym |
//! | Estonian mobile numbers without `+372`: 7 or 8 digits that start with 5, in two groups (`5123 4567`), or in any form after a word such as `tel` or `phone` | pseudonym |
//! | Long hex runs (32 or more, with a digit and a letter) | hidden |
//! | Long base64 runs (40 or more, with a digit, an upper and a lower case letter) | hidden |
//! | IPv4 and IPv6 addresses (excluding Rust/C++ code paths like `Self::default`, `Vec::decode`, `Abc::face`; a version of four numbers such as `120.0.0.0` is a valid address and goes too) | hidden |
//!
//! A hidden match becomes [`REDACTED`] (`<hidden secret>`), a pseudonym match becomes
//! `<person 8f3a91c2d4e5>` (the 12 hex characters of the pseudonym ID).
//!
//! # Encoded text
//!
//! A log line often holds a whole URL. The scanner also reads the text with its percent escapes
//! decoded (`%40`, `%2B`, `%C3%BC`; also escapes encoded once more, `%2540`; bytes that are not
//! UTF-8 count as Latin-1, as JavaScript's `escape` writes them) and, when the text has a `+`
//! between two letters or digits, with that `+` as the space of a form encoding. Each match is
//! mapped back to the bytes it came from ([`View`]). An escape encoded three times or more stays.
//!
//! # One canonical form per person
//!
//! The pseudonym is made from the canonical form of the match, so one person has one pseudonym:
//! an email in Unicode NFC and lower case, a phone number as `+` and digits when the country is
//! known (an Estonian mobile number and `+372`, a North American number and `+1`), an IBAN and a
//! personal code without separators. [`canonical_value`] gives the same form for the whole value
//! of a `personal` field and for a looked-up value (`computeAppPseudonym`).
//!
//! The scrubber is a hand-written scanner, linear in the input: each pass looks at each byte a
//! bounded number of times (every forward or backward walk stops at the previous match or at a
//! fixed length), and there is no backtracking regex on attacker text. A text longer than
//! [`MAX_TEXT_BYTES`] is not scanned: it becomes [`REDACTED`] as a whole (the pipeline drops
//! records with longer values before that).

use crate::privacy::HmacPseudonymizer;
use crate::runtime::redact::REDACTED;
use std::borrow::Cow;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// The longest text the scrubber scans.
pub const MAX_TEXT_BYTES: usize = 32 * 1024;

/// What a match becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Found {
    Hidden,
    Pseudonym,
}

/// The pattern that matched (for tests and counts).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pattern {
    TokenPrefix,
    Bearer,
    Jwt,
    Email,
    Iban,
    Card,
    PersonalCode,
    Phone,
    Ip,
    LongHex,
    LongBase64,
}

impl Pattern {
    pub fn found(self) -> Found {
        match self {
            Pattern::Email | Pattern::Iban | Pattern::PersonalCode | Pattern::Phone => {
                Found::Pseudonym
            }
            _ => Found::Hidden,
        }
    }
}

/// One match: a byte range of the text (at character boundaries) and its pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub pattern: Pattern,
}

/// The counts of one scrub.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub hidden: u64,
    pub pseudonymized: u64,
}

/// The scrubbed text and its counts.
pub fn scrub(text: &str, pseudonymizer: &HmacPseudonymizer) -> (String, Counts) {
    let mut counts = Counts::default();
    if text.len() > MAX_TEXT_BYTES {
        counts.hidden += 1;
        return (REDACTED.to_owned(), counts);
    }
    let hits = hits(text);
    if hits.is_empty() {
        return (text.to_owned(), counts);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for h in hits {
        out.push_str(&text[at..h.start]);
        match h.pattern.found() {
            Found::Hidden => {
                counts.hidden += 1;
                out.push_str(REDACTED);
            }
            Found::Pseudonym => {
                counts.pseudonymized += 1;
                out.push_str(&person_marker(&h.canonical, pseudonymizer));
            }
        }
        at = h.end;
    }
    out.push_str(&text[at..]);
    (out, counts)
}

/// The start of a person's marker in free text.
pub(crate) const PERSON_MARKER: &str = "<person ";

/// `<person 8f3a91c2d4e5>` for a canonical text.
pub(crate) fn person_marker(canonical: &str, pseudonymizer: &HmacPseudonymizer) -> String {
    let p = pseudonymizer.pseudonym_of_canonical(canonical);
    format!("{PERSON_MARKER}{}>", p.id().trim_start_matches("p_"))
}

/// The matches of all patterns in the text and in its decoded views, sorted, without overlaps.
/// Matches that overlap become one match over all their bytes: a secret wins over a person (only
/// a card number inside an IBAN does not count), then the longer one.
pub fn find(text: &str) -> Vec<Match> {
    hits(text)
        .into_iter()
        .map(|h| Match {
            start: h.start,
            end: h.end,
            pattern: h.pattern,
        })
        .collect()
}

/// The longest value that [`canonical_value`] looks at, counted after its escapes are decoded:
/// longer than any email address (254 bytes).
const MAX_PERSON_BYTES: usize = 512;

/// Two levels of percent escapes make at most nine bytes of one (`@`, `%40`, `%25%34%30`).
const MAX_ENCODED_PERSON_BYTES: usize = 9 * MAX_PERSON_BYTES;

/// The canonical form of a whole value: when the value (without spaces around it) is one email,
/// phone number, IBAN or personal code, the form that [`scrub`] hashes for it in free text, else
/// the value as it is. So a `personal` field, a match in free text and a lookup give one
/// pseudonym for one person. A whole value of 7 or 8 digits that starts with 5, also after `372`,
/// counts as an Estonian mobile number without a word before it: this only names the pseudonym.
pub fn canonical_value(value: &str) -> Cow<'_, str> {
    let v = value.trim();
    // An encoded address can be much longer than the address, so the limit is on the decoded text.
    if v.is_empty()
        || v.len() > MAX_ENCODED_PERSON_BYTES
        || (v.len() > MAX_PERSON_BYTES && percent_decoded(v).len() > MAX_PERSON_BYTES)
    {
        return Cow::Borrowed(value);
    }
    if let [h] = &hits(v)[..]
        && h.start == 0
        && h.end == v.len()
        && h.pattern.found() == Found::Pseudonym
    {
        return Cow::Owned(h.canonical.clone());
    }
    let digits: Vec<u8> = v.bytes().filter(u8::is_ascii_digit).collect();
    if (estonian_mobile(&digits) || estonian_with_code(&digits))
        && v.bytes().all(|c| c.is_ascii_digit() || phone_sep(c))
        && v.as_bytes()[0].is_ascii_digit()
    {
        return Cow::Owned(canonical_phone(v));
    }
    Cow::Borrowed(value)
}

/// A match with the canonical form of a person (empty for a hidden match).
#[derive(Clone, Debug)]
struct Hit {
    start: usize,
    end: usize,
    pattern: Pattern,
    canonical: String,
    /// A person read from text with an escape in it that a decoded view reads better: it only
    /// says which bytes go.
    weak: bool,
}

/// A decoded view of a text. For each byte of `text`, `map` has the byte range of the original
/// text that its character came from.
struct View {
    text: String,
    map: Vec<(u32, u32)>,
}

fn hex_pair(b: &[u8], i: usize) -> Option<u8> {
    let digit = |c: u8| (c as char).to_digit(16);
    if b.get(i) != Some(&b'%') {
        return None;
    }
    let (h, l) = (digit(*b.get(i + 1)?)?, digit(*b.get(i + 2)?)?);
    u8::try_from(h * 16 + l).ok()
}

fn has_escape(text: &str) -> bool {
    text.match_indices('%')
        .any(|(i, _)| hex_pair(text.as_bytes(), i).is_some())
}

/// Decodes one level of percent escapes (`plus`: also `+` as a space). `map` is the map of
/// `text` itself when it is a view already.
fn decode(text: &str, map: Option<&[(u32, u32)]>, plus: bool) -> View {
    let b = text.as_bytes();
    // The range in the original text of the bytes `i..j` of `text`.
    let origin = |i: usize, j: usize| match map {
        Some(m) => (m[i].0, m[j - 1].1),
        None => (i as u32, j as u32),
    };
    let mut out = View {
        text: String::with_capacity(text.len()),
        map: Vec::with_capacity(text.len()),
    };
    let mut put = |c: char, range: (u32, u32)| {
        out.text.push(c);
        out.map.extend(std::iter::repeat_n(range, c.len_utf8()));
    };
    let mut i = 0;
    while i < b.len() {
        if hex_pair(b, i).is_some() {
            let from = i;
            let mut bytes = Vec::new();
            while let Some(v) = hex_pair(b, i) {
                bytes.push(v);
                i += 3;
            }
            let mut k = 0;
            for chunk in bytes.utf8_chunks() {
                for c in chunk.valid().chars() {
                    let n = c.len_utf8();
                    put(c, origin(from + 3 * k, from + 3 * (k + n)));
                    k += n;
                }
                for &v in chunk.invalid() {
                    put(char::from(v), origin(from + 3 * k, from + 3 * (k + 1)));
                    k += 1;
                }
            }
            continue;
        }
        let c = text[i..].chars().next().expect("i is a character boundary");
        let n = c.len_utf8();
        put(if plus && c == '+' { ' ' } else { c }, origin(i, i + n));
        i += n;
    }
    out
}

/// A text with its percent escapes decoded, at most two levels (as [`find`] reads it).
pub(crate) fn percent_decoded(text: &str) -> Cow<'_, str> {
    if !has_escape(text) {
        return Cow::Borrowed(text);
    }
    let one = decode(text, None, false).text;
    Cow::Owned(if has_escape(&one) {
        decode(&one, None, false).text
    } else {
        one
    })
}

/// The matches of one text as it is, without overlaps.
fn scan(text: &str) -> Vec<Hit> {
    let b = text.as_bytes();
    let mut all = Vec::new();
    token_prefixes(text, &mut all);
    bearer(b, &mut all);
    jwt(text, &mut all);
    emails(text, &mut all);
    ibans(b, &mut all);
    cards(b, &mut all);
    personal_codes(b, &mut all);
    phones(b, &mut all);
    estonian_mobiles(b, &mut all);
    ips(text, &mut all);
    runs(b, &mut all);
    settle(
        all.into_iter()
            .filter(|m| m.end > m.start)
            .map(|m| Hit {
                canonical: canonical_match(&text[m.start..m.end], m.pattern),
                start: m.start,
                end: m.end,
                pattern: m.pattern,
                weak: false,
            })
            .collect(),
    )
}

/// Sorts matches and joins those that overlap (the rules of [`find`]).
fn settle(mut all: Vec<Hit>) -> Vec<Hit> {
    all.sort_by_key(|h| (h.start, std::cmp::Reverse(h.end), h.pattern));
    let mut out: Vec<Hit> = Vec::with_capacity(all.len());
    for h in all {
        match out.last_mut() {
            Some(c) if h.start < c.end => join(c, h),
            _ => out.push(h),
        }
    }
    out
}

/// Joins `h` into `c`; `h` starts inside `c`.
fn join(c: &mut Hit, h: Hit) {
    let inside = h.end <= c.end;
    let end = c.end.max(h.end);
    let takes = match (c.pattern.found(), h.pattern.found()) {
        (Found::Hidden, _) => false,
        // One IBAN in ten has digits that also pass as a card number.
        (Found::Pseudonym, Found::Hidden) => {
            !(inside && c.pattern == Pattern::Iban && h.pattern == Pattern::Card)
        }
        (Found::Pseudonym, Found::Pseudonym) if c.weak != h.weak => c.weak,
        (Found::Pseudonym, Found::Pseudonym) => match (c.pattern, h.pattern) {
            (Pattern::PersonalCode, Pattern::Phone) => false,
            (Pattern::Phone, Pattern::PersonalCode) => true,
            _ => h.end - h.start > c.end - c.start,
        },
    };
    if takes {
        c.pattern = h.pattern;
        c.canonical = h.canonical;
        c.weak = h.weak;
    }
    c.end = end;
}

/// Whether `h` overlaps one of the sorted, disjoint `others`; with `covered`, whether it lies
/// inside one.
fn meets(h: &Hit, others: &[Hit], covered: bool) -> bool {
    let k = others.partition_point(|o| o.end <= h.start);
    others.get(k).is_some_and(|o| {
        if covered {
            o.start <= h.start && h.end <= o.end
        } else {
            o.start < h.end
        }
    })
}

/// Whether the text has a `+` that can be a space of a form encoding.
fn has_form_space(text: &str) -> bool {
    let b = text.as_bytes();
    (1..b.len().saturating_sub(1))
        .any(|i| b[i] == b'+' && is_alnum(b[i - 1]) && (is_alnum(b[i + 1]) || b[i + 1] == b'%'))
}

/// The matches of a text and of its decoded views (see the module docs).
fn hits(text: &str) -> Vec<Hit> {
    let one = has_escape(text).then(|| decode(text, None, false));
    let two = one
        .as_ref()
        .filter(|v| has_escape(&v.text))
        .map(|v| decode(&v.text, Some(&v.map), false));
    // The percent escapes, the deepest first.
    let mut found = scan(text);
    if let Some(one) = &one {
        let mut deeper = original(one, scan(&one.text));
        if let Some(two) = &two {
            deeper = overlay(text, deeper, original(two, scan(&two.text)));
        }
        found = overlay(text, found, deeper);
    }
    // A form encoding, at each level: a person inside another match says nothing new
    // (`mari+tag@acme.ee`); a secret does.
    let levels = std::iter::once((text, None)).chain(
        one.iter()
            .chain(&two)
            .map(|v| (v.text.as_str(), Some(&v.map[..]))),
    );
    for (level, map) in levels {
        if !has_form_space(level) {
            continue;
        }
        let mut view = decode(level, map, true);
        if has_escape(&view.text) {
            view = decode(&view.text, Some(&view.map), false);
        }
        let mut more = original(&view, scan(&view.text));
        more.retain(|h| h.pattern.found() == Found::Hidden || !meets(h, &found, true));
        if !more.is_empty() {
            found.extend(more);
            found = settle(found);
        }
    }
    found
}

/// The matches of a view with the byte ranges of the original text.
fn original(view: &View, hits: Vec<Hit>) -> Vec<Hit> {
    settle(
        hits.into_iter()
            .map(|h| Hit {
                start: view.map[h.start].0 as usize,
                end: view.map[h.end - 1].1 as usize,
                ..h
            })
            .collect(),
    )
}

/// The matches of a text over those of its decoded view. A person found in the text whose bytes
/// hold an escape is read better in the view (`q%20mari@acme.ee` is not the person `q%20mari`),
/// so the view's match names the person, and all the bytes of both go.
fn overlay(text: &str, mut upper: Vec<Hit>, deeper: Vec<Hit>) -> Vec<Hit> {
    for h in &mut upper {
        h.weak = h.pattern.found() == Found::Pseudonym
            && has_escape(&text[h.start..h.end])
            && meets(h, &deeper, false);
    }
    upper.extend(deeper);
    settle(upper)
}

/// The canonical form of a match (see the module docs); empty for a hidden one.
fn canonical_match(matched: &str, pattern: Pattern) -> String {
    match pattern {
        Pattern::Email => matched.nfc().collect::<String>().to_lowercase(),
        Pattern::Iban => matched.chars().filter(|c| *c != ' ').collect(),
        // Two registers can give the same digits to two people; a code without a country is
        // read as an Estonian one.
        Pattern::PersonalCode => {
            let digits = &matched[matched.len() - 11..];
            if matched.len() > 11 && matched.contains("LT") {
                format!("LT{digits}")
            } else {
                digits.to_owned()
            }
        }
        Pattern::Phone => canonical_phone(matched),
        _ => String::new(),
    }
}

/// `+` and the digits when the country is known, else the digits as written.
fn canonical_phone(matched: &str) -> String {
    let digits: String = matched.chars().filter(char::is_ascii_digit).collect();
    let d = digits.as_bytes();
    if matched.starts_with('+') {
        return format!("+{digits}");
    }
    if personal_code_valid(d) {
        return digits;
    }
    if d.len() >= 10 && d.starts_with(b"00") {
        return format!("+{}", &digits[2..]);
    }
    if estonian_mobile(d) {
        return format!("+372{digits}");
    }
    let estonian = matches!(d.len(), 10 | 11) && d.starts_with(b"372");
    match (nanp(d), d.len()) {
        _ if estonian => format!("+{digits}"),
        (true, 10) => format!("+1{digits}"),
        (true, _) => format!("+{digits}"),
        _ => digits,
    }
}

fn is_alnum(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}

fn prev_is(b: &[u8], i: usize, f: impl Fn(u8) -> bool) -> bool {
    i > 0 && f(b[i - 1])
}

fn token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// The end of the run of `f` characters from `from`.
fn run_end(b: &[u8], from: usize, f: impl Fn(u8) -> bool) -> usize {
    let mut j = from;
    while j < b.len() && f(b[j]) {
        j += 1;
    }
    j
}

const PREFIXES: &[(&str, usize)] = &[
    ("ruum_appkey_", 16),
    ("sk_live_", 8),
    ("sk_test_", 8),
    ("rk_live_", 8),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghs_", 20),
    ("github_pat_", 20),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("glpat-", 16),
];

fn token_prefixes(text: &str, out: &mut Vec<Match>) {
    let b = text.as_bytes();
    for &(prefix, min) in PREFIXES {
        let mut last_end = 0;
        for (i, _) in text.match_indices(prefix) {
            if i < last_end || prev_is(b, i, is_alnum) {
                continue;
            }
            let end = run_end(b, i + prefix.len(), token_char);
            last_end = end;
            if end - (i + prefix.len()) >= min {
                out.push(Match {
                    start: i,
                    end,
                    pattern: Pattern::TokenPrefix,
                });
            }
        }
    }
    // AWS access key IDs: `AKIA` and 16 upper case letters or digits.
    for (i, _) in text.match_indices("AKIA") {
        if prev_is(b, i, is_alnum) {
            continue;
        }
        let end = run_end(b, i + 4, |c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if end - (i + 4) == 16 && !(end < b.len() && is_alnum(b[end])) {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::TokenPrefix,
            });
        }
    }
}

fn bearer(b: &[u8], out: &mut Vec<Match>) {
    let lower = b.to_ascii_lowercase();
    let text = String::from_utf8_lossy(&lower);
    // `to_ascii_lowercase` keeps every byte position, and the lossy text keeps every ASCII byte
    // position up to the first invalid byte; the input is valid UTF-8, so all positions hold.
    for (i, _) in text.match_indices("bearer") {
        if prev_is(b, i, is_alnum) {
            continue;
        }
        let mut j = i + 6;
        let spaces = run_end(b, j, |c| c == b' ' || c == b'\t');
        if spaces == j || spaces - j > 4 {
            continue;
        }
        j = spaces;
        let end = run_end(b, j, |c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
        });
        if end - j >= 8 {
            out.push(Match {
                start: j,
                end,
                pattern: Pattern::Bearer,
            });
        }
    }
}

fn jwt(text: &str, out: &mut Vec<Match>) {
    let b = text.as_bytes();
    let mut last_end = 0;
    for (i, _) in text.match_indices("eyJ") {
        if i < last_end || prev_is(b, i, token_char) {
            continue;
        }
        let end = run_end(b, i, |c| token_char(c) || c == b'.');
        last_end = end;
        let dots = b[i..end].iter().filter(|&&c| c == b'.').count();
        if end - i >= 20 && dots >= 2 {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::Jwt,
            });
        }
    }
}

/// A letter, digit or combining mark of any script.
fn word_char(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric()
    } else {
        c.is_alphanumeric() || is_combining_mark(c)
    }
}

fn local_char(c: char) -> bool {
    word_char(c) || matches!(c, '.' | '_' | '%' | '+' | '-')
}

fn domain_char(c: char) -> bool {
    word_char(c) || c == '.' || c == '-'
}

/// A top-level domain: two letters or more of any script, or its ASCII form (`xn--p1ai`).
fn is_tld(tld: &str) -> bool {
    let letters = tld.chars().count() >= 2
        && tld
            .chars()
            .all(|c| c.is_alphabetic() || is_combining_mark(c));
    let ascii_form = tld.split_at_checked(4).is_some_and(|(xn, rest)| {
        xn.eq_ignore_ascii_case("xn--")
            && !rest.is_empty()
            && rest.bytes().all(|c| is_alnum(c) || c == b'-')
    });
    letters || ascii_form
}

fn emails(text: &str, out: &mut Vec<Match>) {
    // Each walk stops at the previous `@` (left) or the next one (right), so every byte is
    // looked at a bounded number of times.
    let mut floor = 0;
    for (i, _) in text.match_indices('@') {
        let left = &text[floor..i];
        floor = i + 1;
        let mut start = i;
        let mut walk = left.char_indices().rev().peekable();
        while let Some((k, c)) = walk.next() {
            // An apostrophe only inside a name (`o'brien`), so a quote before it stays.
            let inner = c == '\''
                && left[k + 1..].chars().next().is_some_and(word_char)
                && walk.peek().is_some_and(|&(_, p)| word_char(p));
            if !local_char(c) && !inner {
                break;
            }
            start = i - left.len() + k;
        }
        while start < i && text.as_bytes()[start] == b'.' {
            start += 1;
        }
        let right = &text[i + 1..];
        let len = right.find(|c| !domain_char(c)).unwrap_or(right.len());
        let domain = right[..len].trim_end_matches(['.', '-']);
        if start == i || domain.is_empty() {
            continue;
        }
        let Some((name, tld)) = domain.rsplit_once('.') else {
            continue;
        };
        if name.is_empty() || !is_tld(tld) {
            continue;
        }
        out.push(Match {
            start,
            end: i + 1 + domain.len(),
            pattern: Pattern::Email,
        });
    }
}

/// An Estonian personal code (`isikukood`; the Lithuanian one has the same form): the first
/// digit 1 to 8 gives the century and the sex, then the birth date as `YYMMDD`, a serial number
/// and the check digit of two modulo 11 stages.
pub fn personal_code_valid(digits: &[u8]) -> bool {
    if digits.len() != 11 || !digits.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let d: Vec<u32> = digits.iter().map(|c| u32::from(c - b'0')).collect();
    if !(1..=8).contains(&d[0]) {
        return false;
    }
    let year = 1800 + (d[0] - 1) / 2 * 100 + d[1] * 10 + d[2];
    let date = (year, d[3] * 10 + d[4], d[5] * 10 + d[6]);
    let real = u8::try_from(date.1)
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .is_some_and(|m| time::Date::from_calendar_date(date.0 as i32, m, date.2 as u8).is_ok());
    if !real {
        return false;
    }
    let sum = |weights: [u32; 10]| -> u32 {
        weights.iter().zip(&d).map(|(w, v)| w * v).sum::<u32>() % 11
    };
    let mut check = sum([1, 2, 3, 4, 5, 6, 7, 8, 9, 1]);
    if check == 10 {
        check = sum([3, 4, 5, 6, 7, 8, 9, 1, 2, 3]) % 10;
    }
    check == d[10]
}

/// What a certificate writes before a personal code.
const COUNTRIES: &[&str] = &["PNOEE-", "PNOLT-", "EE", "LT"];

fn personal_codes(b: &[u8], out: &mut Vec<Match>) {
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let end = run_end(b, i, |c| c.is_ascii_digit());
        // The country before it, as in a certificate: `EE38001085718`, `PNOEE-38001085718`.
        let country = COUNTRIES.iter().find_map(|c| {
            let start = i.checked_sub(c.len())?;
            (b[start..i] == *c.as_bytes() && !prev_is(b, start, is_alnum)).then_some(start)
        });
        if end - i == 11
            && (country.is_some() || !prev_is(b, i, |p| is_alnum(p) || p == b'+'))
            && !(end < b.len() && is_alnum(b[end]))
            && !in_decimal(b, i, end)
            && personal_code_valid(&b[i..end])
        {
            out.push(Match {
                start: country.unwrap_or(i),
                end,
                pattern: Pattern::PersonalCode,
            });
        }
        i = end;
    }
}

/// mod-97 of an IBAN (ISO 13616): the first four characters moved to the end, letters as
/// 10..35.
pub fn iban_valid(alnum: &[u8]) -> bool {
    if !(15..=34).contains(&alnum.len()) {
        return false;
    }
    let mut rem: u32 = 0;
    for &c in alnum[4..].iter().chain(&alnum[..4]) {
        let v = match c {
            b'0'..=b'9' => u32::from(c - b'0'),
            b'A'..=b'Z' => u32::from(c - b'A') + 10,
            _ => return false,
        };
        rem = if v >= 10 {
            (rem * 100 + v) % 97
        } else {
            (rem * 10 + v) % 97
        };
    }
    rem == 1
}

fn iban_char(c: u8) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

fn ibans(b: &[u8], out: &mut Vec<Match>) {
    let mut i = 0;
    while i + 4 <= b.len() {
        let starts = b[i].is_ascii_uppercase()
            && b[i + 1].is_ascii_uppercase()
            && b[i + 2].is_ascii_digit()
            && b[i + 3].is_ascii_digit()
            && !prev_is(b, i, is_alnum);
        if !starts {
            i += 1;
            continue;
        }
        // Collect at most 34 characters, with single spaces between groups. Remember where
        // each group ends.
        let mut alnum = Vec::with_capacity(34);
        let mut ends: Vec<(usize, usize)> = Vec::new(); // (byte end, characters so far)
        let mut j = i;
        while j < b.len() && alnum.len() < 35 {
            if iban_char(b[j]) {
                alnum.push(b[j]);
                j += 1;
            } else if b[j] == b' ' && j + 1 < b.len() && iban_char(b[j + 1]) {
                ends.push((j, alnum.len()));
                j += 1;
            } else {
                break;
            }
        }
        if !(j < b.len() && is_alnum(b[j])) && alnum.len() <= 34 {
            ends.push((j, alnum.len()));
        }
        let hit = ends
            .iter()
            .rev()
            .find(|&&(_, n)| n <= 34 && iban_valid(&alnum[..n]))
            .copied();
        match hit {
            Some((end, _)) => {
                out.push(Match {
                    start: i,
                    end,
                    pattern: Pattern::Iban,
                });
                i = end;
            }
            None => i += 1,
        }
    }
}

/// The Luhn check of a card number.
pub fn luhn_valid(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    for (k, &d) in digits.iter().rev().enumerate() {
        let mut v = u32::from(d - b'0');
        if k % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum.is_multiple_of(10)
}

/// The digits from `i` with single separators between them, at most `max` digits. Returns the
/// digits, the byte end, and whether more digits follow (the number is longer than `max`).
fn digit_group(
    b: &[u8],
    i: usize,
    max: usize,
    sep: impl Fn(u8) -> bool,
) -> (Vec<u8>, usize, usize, bool) {
    let mut digits = Vec::with_capacity(max);
    let mut seps = 0;
    let mut j = i;
    let mut end = i;
    while j < b.len() {
        if b[j].is_ascii_digit() {
            if digits.len() == max {
                return (digits, end, seps, true);
            }
            digits.push(b[j]);
            j += 1;
            end = j;
        } else if sep(b[j]) && j + 1 < b.len() && b[j + 1].is_ascii_digit() && !digits.is_empty() {
            seps += 1;
            j += 1;
        } else {
            break;
        }
    }
    (digits, end, seps, false)
}

/// Whether position `i` continues a number (`1111 2222`: the `2` after a separator after a
/// digit). A number is only matched from its first digit.
fn continues_number(b: &[u8], i: usize) -> bool {
    i >= 2 && matches!(b[i - 1], b' ' | b'-') && b[i - 2].is_ascii_digit()
}

fn cards(b: &[u8], out: &mut Vec<Match>) {
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() || prev_is(b, i, is_alnum) || continues_number(b, i) {
            i += 1;
            continue;
        }
        let (digits, end, _, more) = digit_group(b, i, 19, |c| c == b' ' || c == b'-');
        let alnum_after = end < b.len() && is_alnum(b[end]);
        if !more && !alnum_after && (13..=19).contains(&digits.len()) && luhn_valid(&digits) {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::Card,
            });
            i = end;
        } else {
            i += 1;
        }
    }
}

/// Spaces and dashes; not dots, so decimal numbers and versions do not match.
fn phone_sep(c: u8) -> bool {
    matches!(c, b' ' | b'-')
}

/// A number of the North American plan: ten digits whose area code and exchange start with 2
/// to 9, or the country code `1` and such ten digits (`14155552671`, Kimi review of run 12,
/// finding 3). (Unix times in seconds have ten digits and start with `1` until 2033.)
fn nanp(digits: &[u8]) -> bool {
    let ten =
        |d: &[u8]| d.len() == 10 && (b'2'..=b'9').contains(&d[0]) && (b'2'..=b'9').contains(&d[3]);
    ten(digits) || (digits.len() == 11 && digits[0] == b'1' && ten(&digits[1..]))
}

/// Whether the number at `start..end` is part of a decimal number or a version
/// (`1.4155552671`, `4155552671.5`).
fn in_decimal(b: &[u8], start: usize, end: usize) -> bool {
    (end + 1 < b.len() && b[end] == b'.' && b[end + 1].is_ascii_digit())
        || (start >= 2 && b[start - 1] == b'.' && b[start - 2].is_ascii_digit())
}

/// `415.555.2671` or `1.415.555.2671` at `i`: the end, when it is a North American number
/// that stands alone.
fn dotted_nanp(b: &[u8], i: usize) -> Option<usize> {
    let at = if b.get(i..i + 2) == Some(b"1.") {
        i + 2
    } else {
        i
    };
    let end = at + 12;
    let s = b.get(at..end)?;
    let digit_at = |k: usize| s[k].is_ascii_digit();
    let shape = (0..3).all(digit_at)
        && s[3] == b'.'
        && (4..7).all(digit_at)
        && s[7] == b'.'
        && (8..12).all(digit_at);
    if !shape || (end < b.len() && is_alnum(b[end])) || in_decimal(b, i, end) {
        return None;
    }
    let digits: Vec<u8> = s.iter().copied().filter(u8::is_ascii_digit).collect();
    nanp(&digits).then_some(end)
}

/// The digits of an Estonian mobile number without its country code.
fn estonian_mobile(digits: &[u8]) -> bool {
    matches!(digits.len(), 7 | 8) && digits[0] == b'5' && digits.iter().all(u8::is_ascii_digit)
}

/// The digits of an Estonian mobile number with its country code and without the `+`.
fn estonian_with_code(digits: &[u8]) -> bool {
    digits.strip_prefix(b"372").is_some_and(estonian_mobile)
}

/// Whether the word before the number at `i` says that a phone number follows: `tel`, `mob`,
/// `gsm`, `sms`, `cell`, or a word with `phone`, `telef` or `mobii` (`phone_number`,
/// `telefoninumber`), with at most eight signs between (`"phone" : "`) and one word such as `nr`.
fn after_phone_word(b: &[u8], i: usize) -> bool {
    let mut end = i;
    for _ in 0..2 {
        let mut gap = 0;
        while end > 0
            && gap < 8
            && matches!(
                b[end - 1],
                b' ' | b'\t'
                    | b'\r'
                    | b'\n'
                    | b':'
                    | b'='
                    | b'.'
                    | b'"'
                    | b'\''
                    | b'('
                    | b'-'
                    | b'#'
            )
        {
            end -= 1;
            gap += 1;
        }
        let mut start = end;
        while start > 0 && end - start < 32 && (is_alnum(b[start - 1]) || b[start - 1] == b'_') {
            start -= 1;
        }
        if start == end {
            return false;
        }
        let word = b[start..end].to_ascii_lowercase();
        let has = |part: &[u8]| word.windows(part.len()).any(|w| w == part);
        if has(b"phone")
            || has(b"telef")
            || has(b"mobii")
            || word.starts_with(b"mobile")
            || word
                .split(|c| *c == b'_')
                .any(|w| matches!(w, b"tel" | b"mob" | b"gsm" | b"sms" | b"cell"))
        {
            return true;
        }
        if !matches!(&word[..], b"nr" | b"no" | b"num" | b"number") {
            return false;
        }
        end = start;
    }
    false
}

/// Whether two groups of digits are written as an Estonian mobile number: `5123 4567` and `512
/// 3456`, or `5123-4567` when it cannot be a range that goes up (`5000-5999`). A status
/// code in use (`500` to `511`, `520` to `530`) before the last group is a status and a size
/// (any other one in an access log: [`access_log_status`]), and `51 234 567` a number with
/// thousands, so they count only after a phone word.
fn mobile_groups(s: &[u8]) -> bool {
    let Some(at) = s.iter().position(|c| phone_sep(*c)) else {
        return false;
    };
    let (first, sep, second) = (&s[..at], s[at], &s[at + 1..]);
    if second.len() != 4 || !second.iter().all(u8::is_ascii_digit) {
        return false;
    }
    match first.len() {
        4 => sep == b' ' || first > second,
        3 => {
            let status = (*b"500"..=*b"511").contains(&[first[0], first[1], first[2]])
                || (*b"520"..=*b"530").contains(&[first[0], first[1], first[2]]);
            sep == b' ' && !status
        }
        _ => false,
    }
}

/// Whether the number at `i` is the status of an access log: three digits and a space right after
/// a quoted request line (`"GET /x HTTP/1.1" 599 1234`; the quotes can have a `\` in JSON). Any
/// other quote before a number says nothing (`customer " 5123 4567`). The walk stops at the
/// previous quote, so all walks together stay linear.
fn access_log_status(b: &[u8], i: usize) -> bool {
    let Some(line) = b[..i].strip_suffix(b"\" ") else {
        return false;
    };
    let line = line.strip_suffix(b"\\").unwrap_or(line);
    let Some(quote) = line.iter().rposition(|c| *c == b'"') else {
        return false;
    };
    request_line(&line[quote + 1..])
        && run_end(b, i, |c| c.is_ascii_digit()) == i + 3
        && b.get(i + 3) == Some(&b' ')
}

/// `GET /x HTTP/1.1`: a method, a target and a version. The target can hold spaces: a decoded view
/// has them for `%20`, and a web server logs a bad request line as it came.
fn request_line(s: &[u8]) -> bool {
    let rest = match s {
        [rest @ .., major, b'.', minor] if major.is_ascii_digit() && minor.is_ascii_digit() => rest,
        [rest @ .., major] if major.is_ascii_digit() => rest,
        _ => return false,
    };
    let Some(rest) = rest.strip_suffix(b" HTTP/") else {
        return false;
    };
    let method = run_end(rest, 0, |c| c.is_ascii_uppercase());
    method > 0
        && rest.get(method) == Some(&b' ')
        && rest.get(method + 1).is_some_and(|c| *c != b' ')
}

/// Whether ` 2026-12-22` follows at `i`.
fn date_follows(b: &[u8], i: usize) -> bool {
    b.get(i..i + 11).is_some_and(|s| {
        s.iter().enumerate().all(|(k, c)| match k {
            0 => *c == b' ',
            5 | 8 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
    })
}

fn estonian_mobiles(b: &[u8], out: &mut Vec<Match>) {
    let mut i = 0;
    while i < b.len() {
        if !matches!(b[i], b'5' | b'3')
            || prev_is(b, i, |p| is_alnum(p) || p == b'+')
            || continues_number(b, i)
        {
            i += 1;
            continue;
        }
        let (digits, end, _, more) = digit_group(b, i, 11, phone_sep);
        if !more
            && (estonian_mobile(&digits) || (estonian_with_code(&digits) && after_phone_word(b, i)))
            && !(end < b.len() && is_alnum(b[end]))
            && !in_decimal(b, i, end)
            && (after_phone_word(b, i) || (mobile_groups(&b[i..end]) && !access_log_status(b, i)))
        {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::Phone,
            });
        }
        i = end.max(i + 1);
    }
}

/// The end of the most whole groups at `i` that make `min` to `max` digits.
fn international_groups(b: &[u8], i: usize, min: usize, max: usize) -> Option<usize> {
    let (mut digits, mut j, mut fits) = (0, i, None);
    while digits <= max {
        let end = run_end(b, j, |c| c.is_ascii_digit());
        digits += end - j;
        if end == j || digits > max {
            break;
        }
        if digits >= min {
            fits = Some(end);
        }
        if !(end < b.len() && phone_sep(b[end])) {
            break;
        }
        j = end + 1;
    }
    fits
}

fn phones(b: &[u8], out: &mut Vec<Match>) {
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // E.164: `+` and 8 to 15 digits.
        if c == b'+' && i + 1 < b.len() && b[i + 1].is_ascii_digit() && !prev_is(b, i, is_alnum) {
            // An Estonian number has 7 or 8 digits after `+372`: groups that follow it are
            // another number (`+372 5123 4567 2026-12-22`).
            if b[i + 1..].starts_with(b"372")
                && let Some(end) = international_groups(b, i + 1, 10, 11)
                && !(end < b.len() && is_alnum(b[end]))
            {
                out.push(Match {
                    start: i,
                    end,
                    pattern: Pattern::Phone,
                });
                i = end;
                continue;
            }
            let (digits, end, _, more) = digit_group(b, i + 1, 15, phone_sep);
            if !more && (8..=15).contains(&digits.len()) && !(end < b.len() && is_alnum(b[end])) {
                out.push(Match {
                    start: i,
                    end,
                    pattern: Pattern::Phone,
                });
                i = end;
                continue;
            }
            // Other numbers follow (`+44 20 7946 0958 2026-12-22`): the groups that fit.
            if more && let Some(end) = international_groups(b, i + 1, 8, 15) {
                out.push(Match {
                    start: i,
                    end,
                    pattern: Pattern::Phone,
                });
                i = end;
                continue;
            }
            i += 1;
            continue;
        }
        // National forms: `(0xx) xxx xxxx`, `0xx-xxx-xxxx`, `0xxxxxxxxx`, `555 123 4567`.
        let paren =
            c == b'(' && i + 1 < b.len() && b[i + 1].is_ascii_digit() && !prev_is(b, i, is_alnum);
        let digit_start = c.is_ascii_digit()
            && !prev_is(b, i, |p| is_alnum(p) || p == b'+')
            && !continues_number(b, i);
        if digit_start && let Some(end) = dotted_nanp(b, i) {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::Phone,
            });
            i = end;
            continue;
        }
        // `tel 5123 4567 2026-12-22 10:00`: a mobile number before other groups. The rules below
        // take up to 15 digits as one number; here there are more.
        let code = b[i..].starts_with(b"372");
        let (min, max) = if code { (10, 11) } else { (7, 8) };
        if digit_start
            && (code || c == b'5')
            && digit_group(b, i, 15, phone_sep).3
            && let Some(end) = international_groups(b, i, min, max)
            && (after_phone_word(b, i) || (mobile_groups(&b[i..end]) && date_follows(b, end)))
        {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::Phone,
            });
            i = end;
            continue;
        }
        if paren || digit_start {
            let mut j = if paren { i + 1 } else { i };
            let (mut digits, mut end, mut seps, mut more) = digit_group(b, j, 15, phone_sep);
            if paren && !more && end < b.len() && b[end] == b')' {
                // `(020) 7946 0958`: the area code in parentheses, then the rest.
                j = end + 1;
                let k = run_end(b, j, |c| c == b' ');
                if k - j <= 1 && k < b.len() && b[k].is_ascii_digit() {
                    let (rest, e, s, m) = digit_group(b, k, 15 - digits.len().min(15), phone_sep);
                    digits.extend(rest);
                    end = e;
                    seps += s + 1;
                    more = m;
                }
            } else if paren {
                i += 1;
                continue;
            }
            let leading_zero = digits.first() == Some(&b'0');
            let ok = !more
                && !(end < b.len() && is_alnum(b[end]))
                && (9..=15).contains(&digits.len())
                && (seps >= 1
                    || leading_zero
                    || (nanp(&digits) && !paren && !in_decimal(b, i, end)));
            if ok {
                out.push(Match {
                    start: i,
                    end,
                    pattern: Pattern::Phone,
                });
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn b64_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'_' | b'-')
}

/// Long hex and base64 runs: maximal runs of base64 characters (and `=` padding) that stand
/// alone (no letter or digit around them).
fn runs(b: &[u8], out: &mut Vec<Match>) {
    let mut i = 0;
    while i < b.len() {
        if !b64_char(b[i]) {
            i += 1;
            continue;
        }
        let mut end = run_end(b, i, b64_char);
        let core_end = end;
        while end < b.len() && end - core_end < 2 && b[end] == b'=' {
            end += 1;
        }
        let run = &b[i..core_end];
        let has_digit = run.iter().any(u8::is_ascii_digit);
        let has_upper = run.iter().any(u8::is_ascii_uppercase);
        let has_lower = run.iter().any(u8::is_ascii_lowercase);
        let all_hex = run.iter().all(u8::is_ascii_hexdigit);
        let has_alpha = has_upper || has_lower;
        if all_hex && run.len() >= 32 && has_digit && has_alpha {
            out.push(Match {
                start: i,
                end: core_end,
                pattern: Pattern::LongHex,
            });
        } else if run.len() >= 40 && has_digit && has_upper && has_lower {
            out.push(Match {
                start: i,
                end,
                pattern: Pattern::LongBase64,
            });
        } else {
            // A long hex segment inside a longer run (`key-<hex>`): the letter and digit
            // segments between `-`, `_`, `+` and `/`.
            let mut s = i;
            while s < core_end {
                let e = run_end(b, s, is_alnum).min(core_end);
                let seg = &b[s..e];
                if seg.len() >= 32
                    && seg.iter().all(u8::is_ascii_hexdigit)
                    && seg.iter().any(u8::is_ascii_digit)
                    && seg.iter().any(u8::is_ascii_alphabetic)
                {
                    out.push(Match {
                        start: s,
                        end: e,
                        pattern: Pattern::LongHex,
                    });
                }
                s = e + 1;
            }
        }
        i = end.max(i + 1);
    }
}

/// What the app gateway puts in the place of an IP address ([`redact_ips`]).
pub const IP_MARKER: &str = "[redacted-ip]";
/// What the app gateway puts after a cookie header's name ([`redact_cookie_headers`]).
pub const COOKIE_MARKER: &str = " [redacted-cookie]";

/// Replaces the value of every `Cookie:` or `Set-Cookie:` header (and `cookie=` assignment) in
/// `raw` with `[redacted-cookie]`, to the end of its line: whatever the cookie names are
/// (independent review of G-2, finding 3). Linear in the input.
pub fn redact_cookie_headers(raw: &str) -> String {
    // ASCII lower case keeps every byte position.
    let lower = raw.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0;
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
            let end = lower[k..].find(['\n', '\r']).map_or(b.len(), |e| k + e);
            out.push_str(&raw[pos..=k]);
            out.push_str(COOKIE_MARKER);
            pos = end;
            search = end;
        } else {
            search = at + "cookie".len();
        }
    }
    out.push_str(&raw[pos..]);
    out
}

/// Whether an IPv6 address of the public internet or of a private network can start with this
/// group: the ranges in use (`2001`, `2400` to `2fff`, `3ffe`), private, link-local and multicast
/// addresses. `a256` of `Sha256::default` and `2048` are none.
fn starts_an_address(group: &str) -> bool {
    let g = group.to_ascii_lowercase();
    let b = g.as_bytes();
    b.len() == 4
        && match b[0] {
            b'2' => g.starts_with("200") || b[1] >= b'4',
            b'3' => g.starts_with("3ff"),
            b'f' => matches!(b[1], b'c' | b'd' | b'f') || (b[1] == b'e' && b[2] >= b'8'),
            _ => false,
        }
}

/// Whether a private address (`fc00::/7`) starts with this group.
fn is_private(group: &str) -> bool {
    group.len() == 4
        && matches!(
            group.as_bytes()[..2],
            [b'f' | b'F', b'c' | b'd' | b'C' | b'D']
        )
}

/// Whether `cand` (bounded by `prev` and `next` in the surrounding text) is an IPv6 address and
/// not a piece of a code path such as `Self::default`, `Sha256::decode`, `f64::add`, `std::fmt` or
/// `Vec::new` (backlog T-176, T-180).
///
/// A path of two names is the hard case: `name::name`, where the second name starts with a letter
/// (no name starts with a digit). Such a run is an address only when its first group is one that
/// addresses in use start with, or when it stands alone with two groups of four.
pub fn is_ipv6_candidate(cand: &str, prev: Option<char>, next: Option<char>) -> bool {
    let colons = cand.matches(':').count();
    if colons < 2 || !cand.bytes().any(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    if Ipv6Addr::from_str(cand).is_err() {
        return false;
    }
    let groups: Vec<&str> = cand.split([':', '.']).filter(|g| !g.is_empty()).collect();
    let has_digit = cand.bytes().any(|b| b.is_ascii_digit());
    let lettered = cand.bytes().any(|b| b.is_ascii_alphabetic());
    let one_case = !cand.bytes().any(|b| b.is_ascii_uppercase())
        || !cand.bytes().any(|b| b.is_ascii_lowercase());
    let touched = [prev, next]
        .iter()
        .any(|c| c.is_some_and(|c| c.is_ascii_alphanumeric()));
    let path = cand.split_once("::").filter(|(a, b)| {
        colons == 2 && !a.is_empty() && b.starts_with(|c: char| c.is_alphabetic())
    });
    if let Some((first, second)) = path {
        let alone = !touched && first.len() == 4 && second.len() == 4;
        let shape = starts_an_address(first) || alone;
        // Without a digit a word like `Buffed::default` holds such a group too (`ffed`); no word ends
        // like a private address (`fdab`, `fcde`), so there any mix of cases is an address too.
        return shape && (has_digit || is_private(first) || (one_case && !touched));
    }
    if lettered && touched {
        // A run that a letter or digit touches (`x2001:db8::1`, `ec::` of `Vec::new`).
        return groups.len() >= 3
            || (groups.len() == 2 && has_digit && groups.iter().any(|g| g.len() >= 3));
    }
    // `fdab::` is an address, `face::` and `::add` are pieces of a path.
    has_digit
        || groups.len() > 2
        || colons > 2
        || (!cand.starts_with(':')
            && starts_an_address(groups[0])
            && (one_case || is_private(groups[0])))
}

/// Scans maximal ASCII runs matching `in_run` and invokes `on_match(start, end)` for the first
/// matching candidate in each run. Linear in `raw`: runs without the required delimiter count
/// are skipped immediately, and each qualifying run tries a bounded number of slices.
fn scan_ip_runs(
    raw: &str,
    in_run: impl Fn(char) -> bool,
    min_delim: (u8, usize),
    is_ip: impl Fn(&str, Option<char>, Option<char>) -> bool,
    mut on_match: impl FnMut(usize, usize),
) {
    let mut chars = raw.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !in_run(c) {
            continue;
        }
        let mut end = i + c.len_utf8();
        while let Some(&(j, d)) = chars.peek() {
            if !in_run(d) {
                break;
            }
            end = j + d.len_utf8();
            chars.next();
        }
        let run = &raw[i..end];
        if run.as_bytes().iter().filter(|&&b| b == min_delim.0).count() < min_delim.1 {
            continue;
        }
        let mut cands: Vec<(usize, usize)> = Vec::with_capacity(31);
        let trims: [&[char]; 3] = [&[], &['.'], &[':', '.']];
        for t in trims {
            let lead = run.len() - run.trim_start_matches(t).len();
            let len = run.trim_matches(t).len();
            cands.push((lead, lead + len));
        }
        let (core_start, core_end) = cands[2];
        let core = &run[core_start..core_end];
        let first = core.find([':', '.']).unwrap_or(core.len());
        let last = core.len() - core.rfind([':', '.']).map_or(0, |k| k + 1);
        if first < core.len() {
            for a in (first.saturating_sub(4)..first).filter(|&a| first - a <= 4) {
                for b in (last.saturating_sub(4)..last).filter(|&b| last - b <= 4) {
                    for (sa, sb) in [(a, 0), (0, b), (a, b)] {
                        if sa > 0 || sb > 0 {
                            cands.push((core_start + sa, core_end - sb));
                        }
                    }
                }
            }
        }
        // A word or a port joined with one `:` to a full address (`remote:2001:...`,
        // `2001:...:1234:51234`) is one group too many: try without the first group, without the
        // last one, and without both.
        let single = |k: usize| {
            core.as_bytes().get(k + 1) != Some(&b':') && (k == 0 || core.as_bytes()[k - 1] != b':')
        };
        let head = core.find(':').filter(|&k| single(k)).map(|k| k + 1);
        let tail = core.rfind(':').filter(|&k| single(k));
        for (from, to) in [(head, None), (None, tail), (head, tail)] {
            if from.is_some() || to.is_some() {
                cands.push((
                    core_start + from.unwrap_or(0),
                    core_start + to.unwrap_or(core.len()),
                ));
            }
        }
        for (start, stop) in cands {
            if start >= stop {
                continue;
            }
            let cand = &run[start..stop];
            let prev = raw[..i + start].chars().next_back();
            let next = raw[i + stop..].chars().next();
            if is_ip(cand, prev, next) {
                on_match(i + start, i + stop);
                break;
            }
        }
    }
}

/// Replaces every IPv4 and IPv6 address inside `raw` with `[redacted-ip]`, while preserving
/// code paths ([`is_ipv6_candidate`]; backlog T-176, T-180).
pub fn redact_ips(raw: &str) -> String {
    let apply = |text: &str,
                 in_run: fn(char) -> bool,
                 min_delim: (u8, usize),
                 is_ip: fn(&str, Option<char>, Option<char>) -> bool|
     -> String {
        let mut ranges = Vec::new();
        scan_ip_runs(text, in_run, min_delim, is_ip, |s, e| ranges.push((s, e)));
        if ranges.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (s, e) in ranges {
            out.push_str(&text[at..s]);
            out.push_str(IP_MARKER);
            at = e;
        }
        out.push_str(&text[at..]);
        out
    };
    let v6 = apply(
        raw,
        |c| c.is_ascii_hexdigit() || c == ':' || c == '.',
        (b':', 2),
        is_ipv6_candidate,
    );
    apply(
        &v6,
        |c| c.is_ascii_digit() || c == '.',
        (b'.', 3),
        |cand, _, _| Ipv4Addr::from_str(cand).is_ok(),
    )
}

/// Finds IPv4 and IPv6 addresses in `text` for the core free-text scrubber (backlog T-180).
fn ips(text: &str, out: &mut Vec<Match>) {
    scan_ip_runs(
        text,
        |c| c.is_ascii_hexdigit() || c == ':' || c == '.',
        (b':', 2),
        is_ipv6_candidate,
        |start, end| {
            out.push(Match {
                start,
                end,
                pattern: Pattern::Ip,
            });
        },
    );
    scan_ip_runs(
        text,
        |c| c.is_ascii_digit() || c == '.',
        (b'.', 3),
        |cand, _, _| Ipv4Addr::from_str(cand).is_ok(),
        |start, end| {
            out.push(Match {
                start,
                end,
                pattern: Pattern::Ip,
            });
        },
    );
}
