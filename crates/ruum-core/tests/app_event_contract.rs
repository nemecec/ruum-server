//! The contract of events between apps (card EVT-A, R-6a1): the body that an app receives, the claims
//! of its token and the journal entries, with their examples. What Ruum sends is checked against them
//! in `apps/bindings/tests/deliveries.rs`.

use jsonschema::{Registry, Validator};
use serde_json::{Value, json};
use std::path::PathBuf;

const NODE_TOPICS: [&str; 7] = [
    "node.created",
    "node.copied",
    "version.created",
    "node.renamed",
    "node.moved",
    "node.trashed",
    "node.restored",
];

fn read(path: &str) -> Value {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts")
        .join(path);
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The schema at `path` and its examples, each of them valid.
fn checked(path: &str) -> (Validator, Vec<Value>) {
    let schema = read(path);
    let v = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap_or_else(|e| panic!("{path}: {e}"));
    let examples = schema["examples"].as_array().expect("examples").clone();
    for e in &examples {
        let problems: Vec<String> = v.iter_errors(e).map(|p| p.to_string()).collect();
        assert!(problems.is_empty(), "{path}: {problems:?}\n{e}");
    }
    (v, examples)
}

/// `v` with `change` applied to it.
fn with(v: &Value, change: impl FnOnce(&mut Value)) -> Value {
    let mut v = v.clone();
    change(&mut v);
    v
}

fn without(v: &Value, key: &str) -> Value {
    with(v, |v| {
        v.as_object_mut().unwrap().remove(key);
    })
}

#[test]
fn each_event_that_an_app_receives_has_its_fields() {
    let (v, examples) = checked("apps/event.schema.json");
    let ruum: Vec<&Value> = examples.iter().filter(|e| e["source"] == "ruum").collect();
    for topic in NODE_TOPICS {
        let of_topic: Vec<&&Value> = ruum.iter().filter(|e| e["topic"] == topic).collect();
        assert!(!of_topic.is_empty(), "no example of {topic}");
        for e in of_topic {
            assert!(!v.is_valid(&with(e, |e| e["data"] = json!({}))), "{topic}");
            assert!(!v.is_valid(&without(e, "revision")), "{topic}");
            // A node that left the folder names neither its new place nor its name.
            if e["data"]["gone"] == true {
                for (key, value) in [
                    ("name", json!("a.pdf")),
                    ("parent_id", e["data"]["node_id"].clone()),
                ] {
                    assert!(
                        !v.is_valid(&with(e, |e| e["data"][key] = value)),
                        "{topic}: {key}"
                    );
                }
            } else {
                for key in ["node_id", "kind", "name"] {
                    let e = with(e, |e| {
                        e["data"].as_object_mut().unwrap().remove(key);
                    });
                    assert!(!v.is_valid(&e), "{topic}: {key}");
                }
            }
        }
    }
    let version = ruum
        .iter()
        .find(|e| e["topic"] == "version.created")
        .unwrap();
    assert!(!v.is_valid(&with(version, |e| {
        e["data"].as_object_mut().unwrap().remove("version_id");
    })));
    // Ruum has no other topics, and an event of an app has no revision.
    assert!(!v.is_valid(&with(ruum[0], |e| e["topic"] = json!("node.purged"))));
    let app = examples.iter().find(|e| e["source"] != "ruum").unwrap();
    assert!(!v.is_valid(&with(app, |e| e["revision"] = json!(4))));
    // A receiver gets the exact topic, never a pattern.
    assert!(!v.is_valid(&with(app, |e| e["topic"] = json!("orders.*"))));
    // Later releases add fields.
    assert!(v.is_valid(&with(app, |e| e["later"] = json!(1))));
}

#[test]
fn the_token_of_an_event_is_no_call_of_an_api() {
    let (v, examples) = checked("apps/user-token.schema.json");
    let event = examples.iter().find(|e| e["actor"] == "event").unwrap();
    assert!(!v.is_valid(&without(event, "event")));
    for (key, value) in [
        ("api", json!("orders")),
        ("scopes", json!(["orders.read"])),
        ("roles", json!(["admin"])),
        ("node_roles", json!({ "db": "edit" })),
        ("env", json!("preview")),
        ("sub", json!("pairwise:6f2c9a81d4")),
        ("event", json!("heartbeat")),
        (
            "event",
            json!({ "topic": "orders.created", "binding": "shop", "subscription": "orders.*",
                    "body_sha256": "0".repeat(64) }),
        ),
    ] {
        assert!(!v.is_valid(&with(event, |e| e[key] = value)), "{key}");
    }
    // Card EVTBIND: no token of an event without the digest of its body and its subscription.
    for key in ["id", "topic", "binding", "subscription", "body_sha256"] {
        let e = with(event, |e| {
            e["event"].as_object_mut().unwrap().remove(key);
        });
        assert!(!v.is_valid(&e), "{key}");
    }
    let digest = event["event"]["body_sha256"].as_str().unwrap();
    for bad in [&digest[1..], &digest.to_uppercase(), ""] {
        let e = with(event, |e| e["event"]["body_sha256"] = json!(bad));
        assert!(!v.is_valid(&e), "{bad}");
    }
    assert!(v.is_valid(&with(event, |e| e["event"]["subscription"] = json!("orders.*"))));
    assert!(v.is_valid(&with(event, |e| e["sub"] = json!("platform:ruum"))));
    // The other actors are as before, also with a claim of this name: unknown claims are allowed.
    let user = examples.iter().find(|e| e["actor"] == "user").unwrap();
    assert!(v.is_valid(&with(user, |e| e["event"] = json!("heartbeat"))));
    assert!(v.is_valid(&with(user, |e| {
        e["actor"] = json!("app");
        e["api"] = json!("orders");
        e["scopes"] = json!(["orders.read"]);
    })));
}

#[test]
fn the_journal_entries_of_event_actions_hold_counts_only() {
    let types = [
        "app.events_redelivered",
        "app.events_replayed",
        "app.events_discarded",
    ];
    let mut names = vec![
        "events/common.schema.json".to_owned(),
        "events/journal-entry.schema.json".to_owned(),
    ];
    let known = read(&names[1])["$defs"]["known_types"]["enum"].clone();
    names.extend(
        known
            .as_array()
            .unwrap()
            .iter()
            .map(|t| format!("events/{}.schema.json", t.as_str().unwrap())),
    );
    let mut registry = Registry::new();
    for name in &names {
        let schema = read(name);
        let id = schema["$id"].as_str().unwrap().to_owned();
        registry = registry.add(id, schema).unwrap();
    }
    let registry = registry.prepare().unwrap();
    let v = jsonschema::options()
        .with_registry(&registry)
        .build(&read(&names[1]))
        .unwrap();
    for t in types {
        let entry = read(&format!("events/examples/{t}.json"));
        assert_eq!(entry["type"], t);
        assert!(v.is_valid(&entry), "{t}");
        assert!(
            !v.is_valid(&with(&entry, |e| e["data"]["data"] = json!({ "x": 1 }))),
            "{t}: content"
        );
        assert!(
            !v.is_valid(&with(&entry, |e| e["data"]["count"] = json!("many"))),
            "{t}: count"
        );
    }
}

/// Each request of a delivery, also of a redelivery or a replay, is made by `Signer::request`, which makes
/// the token from the body that it sends (card EVTBIND). A second maker could send a body that its token
/// does not cover.
#[test]
fn only_one_place_makes_the_request_of_an_event() {
    fn rust_files(dir: &std::path::Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }
    let crates = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    let mut makers = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for name in ["EventRequest {", "EventBody("] {
            let made = text
                .lines()
                .filter(|l| l.contains(name) && !l.contains("struct ") && !l.contains("write!"))
                .filter(|l| !l.trim_start().starts_with("//") && !l.contains("-> EventRequest {"));
            let file = file.file_name().unwrap().to_str().unwrap();
            makers.extend(made.map(|l| format!("{file}: {}", l.trim())));
        }
    }
    assert_eq!(
        makers,
        [
            "delivery.rs: Ok(EventRequest {",
            "delivery.rs: Ok(EventBody(body))"
        ]
    );
}
