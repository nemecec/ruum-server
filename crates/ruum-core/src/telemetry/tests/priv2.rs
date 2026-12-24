//! Card PRIV-2 (review T-5, PV-2 and PV-3): the free-text scrubber on encoded text, national
//! numbers and letters of any script, one pseudonym per person, and browser routes.
use super::*;
use scrub::Pattern::{self, *};

/// The canonical text of the one person in `text`: its marker is that of `canonical`.
fn one_person(text: &str, canonical: &str) {
    let p = pz();
    let (out, counts) = scrub::scrub(text, &p);
    let marker = scrub::person_marker(canonical, &p);
    assert_eq!(counts.pseudonymized, 1, "{text:?}: {out}");
    assert!(
        out.contains(&marker),
        "{text:?} is not {canonical:?}: {out}"
    );
}

/// What a scrub of `text` leaves readable around the one person.
fn around(text: &str) -> String {
    let (out, _) = scrub::scrub(text, &pz());
    let (a, b) = out.split_once("<person ").expect("a person");
    format!("{a}*{}", b.split_once('>').expect("a marker").1)
}

/// The rows of PV-2. The encoded texts are the output of real encoders: `encodeURIComponent`,
/// `URLSearchParams`, `escape` (JavaScript) and `urllib.parse.quote` (Python).
#[test]
fn encoded_and_national_values_are_found() {
    let cases: &[(&str, &str, &str)] = &[
        // (text, canonical form, what stays)
        (
            "GET /users?email=mari%40acme.ee HTTP/1.1",
            "mari@acme.ee",
            "GET /users?email=* HTTP/1.1",
        ),
        ("/users/mari%40acme.ee", "mari@acme.ee", "/users/*"),
        (
            "/login?next=%2Fusers%2Fmari%2540acme.ee%2Fedit",
            "mari@acme.ee",
            "/login?next=%2Fusers%2F*%2Fedit",
        ),
        (
            "/u?e=j%C3%BCri.tamm%40acme.ee&x=1",
            "jüri.tamm@acme.ee",
            "/u?e=*&x=1",
        ),
        ("/u?e=j%FCri@acme.ee", "jüri@acme.ee", "/u?e=*"),
        // All of the raw match goes: `q` can be the first part of a name.
        ("q%20mari@acme.ee", "mari@acme.ee", "*"),
        ("e: mari%20tamm@acme.ee.", "tamm@acme.ee", "e: *."),
        ("tel%3D5123%2B4567", "+37251234567", "tel%3D*"),
        ("tel%253D5123%252B4567", "+37251234567", "tel%253D*"),
        ("tel=%2B3725551234;", "+3725551234", "tel=*;"),
        ("tel=%2B372%205123%204567", "+37251234567", "tel=*"),
        ("tel=%2B372+5123+4567&a=b", "+37251234567", "tel=*&a=b"),
        ("e=mari%2Btag%40acme.ee", "mari+tag@acme.ee", "e=*"),
        ("e=mari+tag%40acme.ee", "mari+tag@acme.ee", "e=*"),
        ("isikukood 38001085718.", "38001085718", "isikukood *."),
        (
            "serialNumber=PNOEE-38001085718",
            "38001085718",
            "serialNumber=*",
        ),
        ("id EE38001085718 ok", "38001085718", "id * ok"),
        (
            "/patients/38001085718/results",
            "38001085718",
            "/patients/*/results",
        ),
        ("call 5123 4567 now", "+37251234567", "call * now"),
        ("call 512 3456", "+3725123456", "call *"),
        ("call 5923-4567", "+37259234567", "call *"),
        // A quote before the number is not an access log.
        ("customer \" 5123 4567", "+37251234567", "customer \" *"),
        ("customer \" 512 3456", "+3725123456", "customer \" *"),
        // The version alone is no request line.
        (
            "customer \"HTTP/1.1\" 599 1234",
            "+3725991234",
            "customer \"HTTP/1.1\" *",
        ),
        (
            "customer \"GET HTTP/1.1\" 599 1234",
            "+3725991234",
            "customer \"GET HTTP/1.1\" *",
        ),
        (
            "customer HTTP/1.1\" 599 1234",
            "+3725991234",
            "customer HTTP/1.1\" *",
        ),
        (
            "\"GET /x HTTP/1.1\" 5123 4567",
            "+37251234567",
            "\"GET /x HTTP/1.1\" *",
        ),
        ("c=%22%205123%204567", "+37251234567", "c=%22%20*"),
        ("tel 51234567", "+37251234567", "tel *"),
        ("tel 37251234567", "+37251234567", "tel *"),
        (
            "{\n  \"phone\" :\n  \"51234567\"\n}",
            "+37251234567",
            "{\n  \"phone\" :\n  \"*\"\n}",
        ),
        (
            "to Mari@XN--E1AFMKFD.XN--P1AI",
            "mari@xn--e1afmkfd.xn--p1ai",
            "to *",
        ),
        ("tel nr: 5123456", "+3725123456", "tel nr: *"),
        (
            r#"{"phone_number":"51234567"}"#,
            "+37251234567",
            r#"{"phone_number":"*"}"#,
        ),
        (
            "telefoninumber: 51 234 567",
            "+37251234567",
            "telefoninumber: *",
        ),
        ("mail mari@õun.ee sent", "mari@õun.ee", "mail * sent"),
        (
            "mail jüri.tamm@acme.ee sent",
            "jüri.tamm@acme.ee",
            "mail * sent",
        ),
        ("почта иван@пример.рф.", "иван@пример.рф", "почта *."),
        (
            "to ivan@xn--e1afmkfd.xn--p1ai",
            "ivan@xn--e1afmkfd.xn--p1ai",
            "to *",
        ),
        ("to o'brien@acme.ie", "o'brien@acme.ie", "to *"),
        ("user='mari@acme.ee'", "mari@acme.ee", "user='*'"),
        (
            "call +372 5123 4567 2026-12-22 10:00",
            "+37251234567",
            "call * 2026-12-22 10:00",
        ),
        (
            "tel 5123 4567 2026-12-22 10:00",
            "+37251234567",
            "tel * 2026-12-22 10:00",
        ),
        (
            "tel 37251234567 2026-12-22",
            "+37251234567",
            "tel * 2026-12-22",
        ),
        (
            "tel 372 5123 4567 2026-12-22 10:00",
            "+37251234567",
            "tel * 2026-12-22 10:00",
        ),
        (
            "seen 5123 4567 2026-12-22 10:00",
            "+37251234567",
            "seen * 2026-12-22 10:00",
        ),
    ];
    for (text, canonical, rest) in cases {
        one_person(text, canonical);
        assert_eq!(&around(text), rest, "{text:?}");
    }
}

/// A secret in an encoded text is found too, and wins over a person that it overlaps.
#[test]
fn encoded_secrets_are_hidden_and_win() {
    let p = pz();
    let key = ["sk_", "live_", "abcdefgh1234"].concat();
    for text in [
        format!("k=%73k_live_{}", "abcdefgh1234"),
        "next=%2Fpay%3Fcard%3D4111%25201111%25201111%25201111".to_owned(),
        format!("{key}@acme.ee"),
        format!("x+{key}%40acme.ee"),
        // A long hex run or a card number as the name of an address.
        ["0123456789abcdef", "0123456789abcdef", "@acme.ee"].concat(),
        "4111111111111111@acme.ee".to_owned(),
        "bearer+abcdefgh1234@acme.ee".to_owned(),
    ] {
        let (out, counts) = scrub::scrub(&text, &p);
        assert!(counts.hidden >= 1, "{text:?}: {out}");
        for rest in ["abcdefgh1234", "4111", "0123456789abcdef", "acme"] {
            assert!(!out.contains(rest), "{text:?}: {out}");
        }
    }
}

/// Kimi review of PRIV-2, finding 1: an apostrophe right after `ü@` was looked up at the wrong
/// byte. Every short mix of the characters that the scanner treats in a special way passes, and
/// what stays readable is always whole characters.
#[test]
fn no_mix_of_characters_stops_the_scanner() {
    let p = pz();
    scrub::scrub("ü@'x@acme.ee", &p);
    let parts = [
        "ü",
        "@",
        "'",
        "x",
        ".ee",
        "%",
        "%4",
        "%40",
        "%C3",
        "%BC",
        "%25",
        "+",
        "5123",
        " ",
        "-",
        "\u{308}",
        "€",
        "EE",
        "38001085718",
    ];
    let mut r = Rng(0xD1B5_4A32_D192_ED03);
    for _ in 0..60_000 {
        let n = 1 + r.below(9);
        let text: String = (0..n)
            .map(|_| parts[r.below(parts.len() as u64) as usize])
            .collect();
        scrub::scrub(&text, &p);
        let _ = scrub::canonical_value(&text);
        let _ = scrub::percent_decoded(&text);
    }
}

/// One person has one pseudonym, however the value is written, in free text, in a field and in
/// a lookup.
#[test]
fn one_person_has_one_pseudonym() {
    let p = pz();
    let nfd = "ju\u{308}ri@acme.ee";
    let groups: &[&[&str]] = &[
        &[
            "Mari@Acme.EE",
            "mari@acme.ee",
            "MARI%40ACME.EE",
            " mari@acme.ee ",
        ],
        &["jüri@acme.ee", "JÜRI@acme.ee", nfd, "j%C3%BCri%40acme.ee"],
        &[
            "+372 5123 4567",
            "+37251234567",
            "+372-5123-4567",
            "%2B37251234567",
            "0037251234567",
            "372 5123 4567",
            "37251234567",
            "5123 4567",
            "51234567",
        ],
        &[
            "+1 415 555 2671",
            "4155552671",
            "415.555.2671",
            "14155552671",
        ],
        &["DE89 3704 0044 0532 0130 00", "DE89370400440532013000"],
        &[
            "38001085718",
            "380 0108 5718",
            "EE38001085718",
            "PNOEE-38001085718",
        ],
        &["LT38001085718", "PNOLT-38001085718"],
    ];
    let mut seen = std::collections::BTreeSet::new();
    for group in groups {
        let want = classify::person_pseudonym(&p, &AttrValue::Str(group[0].into()));
        assert!(seen.insert(want.id().to_owned()), "two people are one");
        for form in *group {
            assert_eq!(
                classify::person_pseudonym(&p, &AttrValue::Str((*form).into())),
                want,
                "the field {form:?}"
            );
            // A bare `51234567` in a text needs a word before it.
            let (out, _) = scrub::scrub(&format!("tel {} end", form.trim()), &p);
            assert_eq!(
                out,
                format!("tel <person {}> end", want.id().trim_start_matches("p_")),
                "the text {form:?}"
            );
        }
    }
    assert_eq!(
        classify::person_pseudonym(&p, &AttrValue::Int(51_234_567)),
        classify::person_pseudonym(&p, &AttrValue::Str("+372 5123 4567".into()))
    );
    // Any other value is hashed as it is: names and IDs keep their case and spaces.
    for v in [
        "Mari Tamm",
        "ORDER-17",
        " x",
        "",
        "mari@acme.ee, jaan@acme.ee",
    ] {
        assert_eq!(scrub::canonical_value(v), v);
    }
}

/// Every byte of `s` as a percent escape.
fn escaped(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
}

/// Kimi's last review of PRIV-2, finding 2: a long address with every byte escaped is longer than
/// any address, and is still the same person in a field, in a lookup and in free text.
#[test]
fn a_long_encoded_address_is_the_same_person() {
    let p = pz();
    for address in [
        format!("{}@{}.ee", "a".repeat(64), "b".repeat(132)),
        format!("{}@{}.ee", "õ".repeat(60), "b".repeat(100)),
    ] {
        let want = classify::person_pseudonym(&p, &AttrValue::Str(address.clone()));
        let marker = scrub::person_marker(&address, &p);
        assert_eq!(
            marker,
            format!("<person {}>", want.id().trim_start_matches("p_"))
        );
        let once = escaped(&address);
        let twice = once.replace('%', "%25");
        let most = escaped(&once);
        assert!(once.len() > 512 && most.len() == 9 * address.len());
        for form in [once, twice, most] {
            assert_eq!(
                classify::person_pseudonym(&p, &AttrValue::Str(form.clone())),
                want,
                "the field {form:?}"
            );
            let (out, _) = scrub::scrub(&format!("to {form} end"), &p);
            assert_eq!(out, format!("to {marker} end"), "the text {form:?}");
        }
    }
    // The limit is on the decoded text.
    let long = escaped(&format!("{}@acme.ee", "A".repeat(600)));
    assert_eq!(scrub::canonical_value(&long), long);
}

#[test]
fn personal_codes_need_a_date_and_the_check_digit() {
    for good in ["38001085718", "49403136515", "50001010006"] {
        assert!(scrub::personal_code_valid(good.as_bytes()), "{good}");
    }
    for bad in [
        "38001085719", // the check digit
        "38013085718", // month 13
        "38002305718", // 30 February
        "08001085718", // no such century
        "98001085718",
        "3800108571",
    ] {
        assert!(!scrub::personal_code_valid(bad.as_bytes()), "{bad}");
        assert!(
            scrub::find(&format!("id {bad}"))
                .iter()
                .all(|m| m.pattern != PersonalCode)
        );
    }
}

#[test]
fn numbers_that_are_no_person_stay() {
    for text in [
        "\"GET /x HTTP/1.1\" 500 5321",
        "\"GET /x HTTP/1.1\" 502 1570 12ms",
        "\"GET /x HTTP/1.1\" 520 1234",
        "\"GET /x HTTP/1.1\" 599 1234",
        "\"GET /x HTTP/2\" 599 1234 12ms",
        r#"{"log":"\"GET /x HTTP/1.1\" 599 1234"}"#,
        "%22GET%20/x%20HTTP/1.1%22%20599%201234",
        "\"GET /a%20b?q=c+d HTTP/1.1\" 599 1234",
        "\"GET /a b HTTP/1.1\" 599 1234",
        "status 522 1234",
        "ports 5000-5999",
        "bytes 5000-5999/9999",
        "rows 500-6000",
        "paid 5 123 456 EUR",
        "paid 51 234 567 EUR",
        "order 51234567 shipped",
        "/orders/51234567",
        "telemetry 5123456 bytes",
        "hotel 5123456",
        "took 51234567.5",
        "v 1.51234567",
        "100%25 done",
        "50% off + 20% more",
        "a+b+c=5",
        "id 38001085718x",
        "ratio 0.38001085718",
        "@õun.ee",
        "mari@õun",
    ] {
        assert!(
            scrub::find(text).is_empty(),
            "{text:?}: {:?}",
            scrub::find(text)
        );
    }
}

/// xorshift64: the same corpus on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Ordinary log lines without a person: access logs, IDs, sizes, durations, ranges, versions.
fn ordinary_line(r: &mut Rng) -> String {
    let n = |r: &mut Rng, digits: u32| 10u64.pow(digits - 1) + r.below(9 * 10u64.pow(digits - 1));
    let status = [200, 201, 204, 301, 304, 400, 404, 429, 500, 502, 503, 520][r.below(12) as usize];
    match r.below(10) {
        0 => format!(
            "10.0.{}.{} - - [22/Dec/2026:10:{:02}:{:02} +0200] \"GET /orders/{} HTTP/1.1\" {status} {}",
            r.below(256),
            r.below(256),
            r.below(60),
            r.below(60),
            n(r, 6),
            r.below(100_000)
        ),
        1 => format!("order {} shipped in {} ms", n(r, 8), r.below(10_000)),
        2 => format!(
            "GET /items?page={}&size=50&sort=name%20asc -> {status}",
            r.below(500)
        ),
        3 => format!("job {} read {} rows of {}", n(r, 7), n(r, 5), n(r, 7)),
        4 => {
            let from = n(r, 4);
            format!(
                "range {from}-{} of {}",
                from + r.below(10_000 - from),
                n(r, 6)
            )
        }
        5 => format!(
            "worker v{}.{}.{} started, pid {}",
            r.below(20),
            r.below(99),
            r.below(99),
            n(r, 5)
        ),
        6 => format!(
            "batch {:08x}-{:04x} took {}.{}s",
            r.below(1 << 32),
            r.below(1 << 16),
            r.below(99),
            n(r, 3)
        ),
        7 => format!(
            "2026-12-{:02}T10:{:02}:{:02}.{}Z cache miss {}",
            1 + r.below(28),
            r.below(60),
            r.below(60),
            n(r, 6),
            n(r, 9)
        ),
        8 => format!("image {}x{} is {} bytes", n(r, 4), n(r, 4), n(r, 8)),
        _ => format!("key a+b={}%2F{} at offset {}", n(r, 3), n(r, 4), n(r, 6)),
    }
}

/// The false matches of the corpus and of random 11-digit numbers stay under a bound. The
/// personal code accepts about 3 of 1000 random numbers of 11 digits (8 of 9 first digits, 12
/// of 100 months, about 30 of 100 days, one check digit of 11).
#[test]
fn false_matches_are_bounded() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let lines = 50_000;
    let mut wrong: std::collections::BTreeMap<Pattern, u32> = Default::default();
    for _ in 0..lines {
        let line = ordinary_line(&mut r);
        let access_ip = line.starts_with("10.0.");
        for m in scrub::find(&line) {
            // Case 0 starts with a real IPv4 address, which T-180 intentionally scrubs.
            if access_ip && m.pattern == Pattern::Ip && m.start == 0 {
                continue;
            }
            *wrong.entry(m.pattern).or_default() += 1;
        }
    }
    let total: u32 = wrong.values().sum();
    println!("false matches in {lines} ordinary lines: {wrong:?}");
    assert!(total <= lines / 1000, "{wrong:?}");

    let codes = (0..100_000)
        .filter(|_| {
            let n = 10_000_000_000 + r.below(90_000_000_000);
            scrub::personal_code_valid(n.to_string().as_bytes())
        })
        .count();
    println!("random 11-digit numbers taken as a personal code: {codes} of 100000");
    assert!((100..=450).contains(&codes), "{codes}");
}

/// The time per KiB, also of texts made to be slow, with every decoded view on. The bound is for
/// an unoptimised build on a busy machine; the printed numbers of a release build are in the
/// report of the card.
#[test]
fn the_cost_per_kib_is_bounded() {
    let p = pz();
    let mut r = Rng(7);
    let mut ordinary = String::new();
    while ordinary.len() < 31 * 1024 {
        ordinary.push_str(&ordinary_line(&mut r));
        ordinary.push('\n');
    }
    // This is a guard against a pattern that is much slower than the others, not a budget.
    let bound = std::time::Duration::from_millis(if cfg!(debug_assertions) { 40 } else { 2 });
    let mut texts = vec![("ordinary".to_owned(), ordinary)];
    for unit in [
        "%2540",
        "%40",
        "a%40b.ee+",
        "%C3%BC",
        "%25",
        "5123 ",
        "5123+4567+",
        "ü@",
        "ü.",
        "'a",
        "38001085718 ",
        "tel ",
        "%2B372+",
        "+372 ",
        "a+%40",
        "\u{308}@a.",
        "o'o'@a.ee ",
    ] {
        texts.push((unit.to_owned(), unit.repeat(32 * 1024 / unit.len())));
    }
    for (name, text) in texts {
        let t = std::time::Instant::now();
        scrub::scrub(&text, &p);
        let per_kib = t.elapsed() / 32;
        println!("{name:?}: {per_kib:?} per KiB");
        assert!(per_kib < bound, "{name:?}: {per_kib:?} per KiB");
    }
}

// ---------------------------------------------------------------------------- browser routes

/// What the store keeps of one browser record of `kind`, with `class` confirmed for the field
/// `url.path` (none: nobody classified it).
async fn browser_record(
    kind: &str,
    record: LogRecord,
    class: Option<FieldClassEntry>,
) -> StoredLog {
    let store = Arc::new(MemoryTelemetryStore::new());
    let classes = Arc::new(MemoryFieldClasses::new());
    let id = identity();
    if let Some(c) = class {
        classes.set(id.tenant, id.app, FieldKind::LogField, "url.path", c);
    }
    let ingest = PipelineIngest::new(
        store.clone(),
        classes,
        Arc::new(MemorySecretSource::new()),
        tenant_keys(),
        Arc::new(MemoryUsageSink::default()),
    );
    let key = "priv2-gateway-credential".to_owned();
    let proof = source::BrowserSourceAuthenticator::with_token(SecretValue::new(key.clone()))
        .authenticate(Some(&source::BearerToken::new(key)))
        .unwrap();
    let meta = BrowserMeta {
        app_host: Some("shop.example".into()),
        browser: None,
        visit: "v_1".into(),
        user: "anonymous:abcdefghijklmnopqrstuv".into(),
    };
    let input = BrowserBatchInput {
        logs: vec![BrowserLogInput {
            record,
            kind: kind.into(),
            route: Some("/clients/mari-tamm/orders/7".into()),
            trace_id: None,
        }],
        ..Default::default()
    };
    ingest
        .ingest_browser(&proof, &id, &meta, input)
        .await
        .unwrap();
    let mut out = store
        .read(id.tenant, &TelemetryFilter::app(id.app))
        .await
        .unwrap();
    out.logs.pop().expect("a stored record")
}

fn templated(template: &str, fields: Vec<Attribute>) -> LogRecord {
    LogRecord {
        body: LogBody::Template {
            template: template.into(),
            fields,
        },
        ..text_log("")
    }
}

/// PV-3: a route that nobody classified is personal: its unknown segments are stand-ins, also
/// while the row of the field waits for a person. A person's decision counts.
#[tokio::test]
async fn an_unclassified_browser_route_is_personal() {
    let entry = |class, confirmed| {
        Some(FieldClassEntry {
            class,
            confirmed,
            suggested: None,
        })
    };
    let path = |r: &StoredLog| attr(&r.attributes, "url.path").cloned().unwrap();
    for class in [None, entry(FieldClass::Normal, false)] {
        let r = browser_record("error", text_log("x"), class).await;
        let route = path(&r).as_text().unwrap().to_owned();
        assert!(
            route.starts_with("/clients/<person ") && route.contains(">/orders/<person "),
            "{route}"
        );
        assert!(!route.contains("mari"), "{route}");
    }
    let r = browser_record("error", text_log("x"), entry(FieldClass::Normal, true)).await;
    assert_eq!(path(&r).as_text(), Some("/clients/mari-tamm/orders/7"));
    let r = browser_record("error", text_log("x"), entry(FieldClass::Personal, true)).await;
    assert!(matches!(path(&r), StoredValue::Pseudonym(_)));
    let r = browser_record("error", text_log("x"), entry(FieldClass::Secret, true)).await;
    assert!(matches!(path(&r), StoredValue::Hidden(_)));
}

/// PV-3: a clicked label and the address of a failed request are fields, so nothing of them is
/// readable without a decision, whatever script sent them.
#[tokio::test]
async fn labels_and_addresses_are_personal() {
    let records = [
        // This script.
        (
            "breadcrumb",
            templated(
                "click a {label}",
                vec![Attribute::new("label", "Mari Tamm")],
            ),
        ),
        (
            "breadcrumb",
            templated(
                "navigate {route}",
                vec![Attribute::new("route", "/clients/mari")],
            ),
        ),
        (
            "failed_request",
            templated(
                "GET {url} -> 404",
                vec![Attribute::new(
                    "url",
                    "https://mari.example/api/clients/mari",
                )],
            ),
        ),
        // An older script, or a page that writes its own.
        ("breadcrumb", text_log("click a Mari Tamm")),
        ("breadcrumb", templated("click a Mari Tamm", vec![])),
        ("failed_request", text_log("GET /clients/mari -> 404")),
    ];
    for (kind, record) in records {
        let r = browser_record(kind, record, None).await;
        let stored = serde_json::to_string(&r).unwrap().to_lowercase();
        assert!(!stored.contains("mari"), "{kind}: {stored}");
    }
    // The record still says which request failed.
    let url = Attribute::new("url", "https://shop.example/api/clients/mari");
    let r = browser_record(
        "failed_request",
        templated("GET {url} -> 404", vec![url]),
        None,
    )
    .await;
    assert_eq!(r.template.as_deref(), Some("GET {url} -> 404"));
    let url = attr(&r.fields, "url")
        .and_then(StoredValue::as_text)
        .unwrap();
    assert!(
        url.starts_with("https://shop.example/api/clients/<person "),
        "{url}"
    );
}

/// A value with a secret in it never gets a raw copy, also when it looks like an address.
#[test]
fn an_address_with_a_secret_is_never_captured() {
    let hex = ["0123456789abcdef", "0123456789abcdef", "@acme.ee"].concat();
    for (value, kept) in [
        ("mari@acme.ee".to_owned(), true),
        ("bearer+abcdefgh1234@acme.ee".to_owned(), false),
        (hex, false),
    ] {
        let mut captured = raw_copy::CapturedBatch::default();
        classify::classify_batch(
            &identity(),
            Batch {
                logs: vec![text_log(&value)],
                ..Default::default()
            },
            &FieldClasses::new(),
            &pz(),
            &SecretMatcher::default(),
            &Limits::default(),
            Some(&mut captured),
        );
        assert_eq!(captured.logs[0].contains_key("text"), kept, "{value}");
    }
}
