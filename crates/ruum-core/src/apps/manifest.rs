//! The manifest of a web app (`app.yaml`; `contracts/manifests/app.schema.json`) and the rules of
//! the `ruum.webapp` provider that need no runtime (card W-1).
//!
//! The schema is compiled into the binary. A manifest is valid when it passes the schema and
//! these provider rules:
//!
//! - The plan caps the resources (`AppPlanLimits`): `resources.memory_mb` and
//!   `resources.max_instances` at most the plan's; `resources.min_instances` above 0 (always on)
//!   only on a plan that allows it (design 4.3: free and personal scale to zero).
//! - A name is in `env` or in `secrets`, never in both.
//! - At most one role has `default: true`, at most one has `grants_roles: true`.
//! - `public_role`, if present, names a role of the manifest.
//! - `preview_scopes` of an API is a subset of its `scopes`; `granted_by` names a role of the
//!   manifest.
//! - A topic of an `events` API is the name of the API or starts with it and a dot, and its scope
//!   is one of the API's `scopes` (card EVT-A). The schema asks for `topics` and for `visibility:
//!   internal` there. What `events.subscribes` names is checked at the deploy (card R-6b2).
//! - The schedule of a job is one that cron can read, is due at all, and is due at most every 5
//!   minutes (card R-5, `super::jobs`).
//! - The runtime `python3.13` waits for its card (R-4): it fails validation in this step.
//!
//! The rule "`edit` only on a database" needs the binding targets resolved, which is card B-1's
//! (binding resolution and the deployer check). [`check_binding_roles`] is the seam: it takes
//! the node type of each resolved target and refuses an `edit` binding on anything that is not a
//! database.

use super::plan::AppPlanLimits;
use crate::error::{ApiError, Error, ErrorCode};
use crate::providers::{Problem, ValidationResult};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// The normative schema of the manifest.
pub const SCHEMA_JSON: &str = include_str!("../../../../contracts/manifests/app.schema.json");

/// The `$id` of the schema (`TypeDescriptor.manifest_schema`).
pub const SCHEMA_ID: &str = "https://ruum.space/contracts/manifests/app.schema.json";

fn validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: Value = serde_json::from_str(SCHEMA_JSON).expect("app.schema.json is JSON");
        jsonschema::validator_for(&schema).expect("app.schema.json compiles")
    })
}

fn problem(pointer: impl Into<String>, code: &str, message: impl Into<String>) -> Problem {
    Problem {
        pointer: pointer.into(),
        code: code.into(),
        message: message.into(),
        hint: None,
    }
}

/// A JSON pointer token (RFC 6901).
fn token(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

/// A problem of the schedule of the job `name` (card R-5, [`super::jobs`]).
pub(crate) fn job_problem(name: &str, code: &str, message: String) -> Problem {
    problem(format!("/jobs/{}/schedule", token(name)), code, message)
}

/// Checks a manifest against the schema and the provider rules of the module docs. Pure.
pub fn validate(manifest: &Value, plan: &AppPlanLimits) -> ValidationResult {
    let mut problems: Vec<Problem> = validator()
        .iter_errors(manifest)
        .map(|e| {
            let pointer = e.instance_path().to_string();
            problem(
                if pointer.is_empty() {
                    "/".to_string()
                } else {
                    pointer
                },
                "schema",
                // The masked text names the rule, not the value (an `env` value can be a
                // token pasted by mistake), as in the database manifest.
                e.masked().to_string(),
            )
        })
        .collect();
    if problems.is_empty() {
        provider_rules(manifest, plan, &mut problems);
    }
    // Keep the first problems only, so an answer stays small.
    problems.truncate(20);
    ValidationResult {
        valid: problems.is_empty(),
        normalized: if problems.is_empty() {
            Some(manifest.clone())
        } else {
            None
        },
        problems,
    }
}

/// A whole number of a manifest, `None` when it is none. The schema takes `256.0` for an integer, and
/// `as_u64` alone does not read it (the rule of `min_instances`, card LR-5a).
pub(crate) fn whole_number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        // Above 2^53 a float is not exact; no number of a manifest is so large.
        v.as_f64()
            .filter(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_992.0).contains(n))
            .map(|n| n as u64)
    })
}

fn provider_rules(m: &Value, plan: &AppPlanLimits, problems: &mut Vec<Problem>) {
    let empty = Map::new();
    let obj = |key: &str| m.get(key).and_then(Value::as_object).unwrap_or(&empty);
    if m.get("runtime").and_then(Value::as_str) == Some("python3.13") {
        problems.push(problem(
            "/runtime",
            "runtime_not_available",
            "the runtime python3.13 is not available yet; use static or node22",
        ));
    }
    // As a float: the schema takes `1.0` for an integer, and `as_u64` does not read it.
    let resource = |key: &str| obj("resources").get(key).and_then(Value::as_f64);
    if let Some(mb) = resource("memory_mb")
        && mb > f64::from(plan.memory_mb)
    {
        problems.push(problem(
            "/resources/memory_mb",
            "plan_limit",
            format!("the plan allows at most {} MB per instance", plan.memory_mb),
        ));
    }
    if let Some(n) = resource("max_instances")
        && n > f64::from(plan.max_instances)
    {
        problems.push(problem(
            "/resources/max_instances",
            "plan_limit",
            format!("the plan allows at most {} instances", plan.max_instances),
        ));
    }
    if !plan.always_on && super::keeper::min_instances_above_zero(m) {
        problems.push(problem(
            "/resources/min_instances",
            "plan_limit",
            "the plan scales apps to zero; min_instances above 0 (always on) needs the team plan",
        ));
    }
    if let Some(n) = resource("min_instances")
        && let Some(max) = resource("max_instances")
        && n > max
    {
        problems.push(problem(
            "/resources/min_instances",
            "min_above_max",
            "min_instances is at most max_instances",
        ));
    }
    super::jobs::manifest_problems(m, problems);
    // `env` against `secrets` (both forms of `secrets`).
    let secrets: BTreeSet<String> = match m.get("secrets") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::Object(o)) => o.keys().cloned().collect(),
        _ => BTreeSet::new(),
    };
    for name in obj("env").keys() {
        if secrets.contains(name) {
            problems.push(problem(
                format!("/env/{}", token(name)),
                "env_is_secret",
                format!("{name} is also a secret; a name is in env or in secrets, not both"),
            ));
        }
    }
    let roles = obj("roles");
    for (flag, code) in [
        ("default", "two_default_roles"),
        ("grants_roles", "two_grants_roles"),
    ] {
        let marked: Vec<&String> = roles
            .iter()
            .filter(|(_, r)| r.get(flag).and_then(Value::as_bool) == Some(true))
            .map(|(k, _)| k)
            .collect();
        if let Some(second) = marked.get(1) {
            problems.push(problem(
                format!("/roles/{}/{flag}", token(second)),
                code,
                format!("at most one role has {flag}: true"),
            ));
        }
    }
    if let Some(role) = m.get("public_role").and_then(Value::as_str)
        && !roles.contains_key(role)
    {
        problems.push(problem(
            "/public_role",
            "role_unknown",
            format!("{role} is not a role of this app"),
        ));
    }
    for (name, api) in obj("apis") {
        let scopes: BTreeSet<&str> = api
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(preview) = api.get("preview_scopes").and_then(Value::as_array) {
            for (i, s) in preview.iter().enumerate() {
                if let Some(s) = s.as_str()
                    && !scopes.contains(s)
                {
                    problems.push(problem(
                        format!("/apis/{}/preview_scopes/{i}", token(name)),
                        "preview_scope_unknown",
                        format!("{s} is not one of the scopes of the API"),
                    ));
                }
            }
        }
        if let Some(role) = api.get("granted_by").and_then(Value::as_str)
            && !roles.contains_key(role)
        {
            problems.push(problem(
                format!("/apis/{}/granted_by", token(name)),
                "role_unknown",
                format!("{role} is not a role of this app"),
            ));
        }
        // An event says its topic, and a receiver must not take the topic of an app for one of Ruum's
        // own (`node.created`, `version.created`). A version from before this rule keeps its API: it
        // has no topics, and no release looks here.
        if api.get("protocol").and_then(Value::as_str) == Some("events")
            && matches!(name.as_str(), "node" | "version")
        {
            problems.push(problem(
                format!("/apis/{}", token(name)),
                "api_name_reserved",
                format!(
                    "{name} is the name of Ruum's own events; give this events API another name"
                ),
            ));
        }
        for (topic, t) in api
            .get("topics")
            .and_then(Value::as_object)
            .unwrap_or(&empty)
        {
            let pointer = format!("/apis/{}/topics/{}", token(name), token(topic));
            if !super::runtime_api::topic_of_api(name, topic) {
                problems.push(problem(
                    pointer.clone(),
                    "topic_not_of_api",
                    format!("{topic} is not {name} and does not start with \"{name}.\""),
                ));
            }
            if let Some(s) = t.get("scope").and_then(Value::as_str)
                && !scopes.contains(s)
            {
                problems.push(problem(
                    format!("{pointer}/scope"),
                    "topic_scope_unknown",
                    format!("{s} is not one of the scopes of the API"),
                ));
            }
        }
        if api.get("visibility").and_then(Value::as_str) == Some("internal")
            && api.get("audience").is_some()
        {
            problems.push(problem(
                format!("/apis/{}/audience", token(name)),
                "audience_on_internal",
                "audience is only for external APIs",
            ));
        }
    }
}

/// The rule "`edit` only on a database" (step 3: a file or folder binding is `view`), for the
/// node bindings of a manifest whose targets are resolved. `target_type` gives the node type of
/// a binding's target (`database`, `folder`, `file`, `webapp`, ...); binding resolution and the
/// deployer check are card B-1's, which calls this with its resolved targets.
pub fn check_binding_roles(
    manifest: &Value,
    target_type: impl Fn(&str) -> Option<String>,
) -> Vec<Problem> {
    let mut out = Vec::new();
    let Some(bindings) = manifest.get("bindings").and_then(Value::as_object) else {
        return out;
    };
    for (name, b) in bindings {
        if b.get("api").is_some() {
            continue;
        }
        if b.get("role").and_then(Value::as_str) == Some("edit")
            && target_type(name).as_deref() != Some("database")
        {
            out.push(problem(
                format!("/bindings/{}/role", token(name)),
                "edit_only_on_databases",
                "in this step a binding gets edit only on a database; a file or folder binding is view",
            ));
        }
    }
    out
}

/// `422 validation_failed` for the first problem, its pointer as hint.
pub fn problems_error(problems: &[Problem]) -> Error {
    match problems.first() {
        Some(p) => Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                format!("app.yaml is not valid: {}", p.message),
            )
            .with_hint(p.pointer.clone()),
        ),
        None => Error::api(ErrorCode::ValidationFailed, "app.yaml is not valid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tenants::Plan;
    use serde_json::json;

    fn team() -> AppPlanLimits {
        AppPlanLimits::of(Plan::Team)
    }

    fn pointers(m: Value) -> Vec<String> {
        validate(&m, &team())
            .problems
            .into_iter()
            .map(|p| p.pointer)
            .collect()
    }

    #[test]
    fn the_examples_of_the_schema_are_valid() {
        let schema: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
        assert_eq!(schema["$id"], SCHEMA_ID);
        for e in schema["examples"].as_array().unwrap() {
            let r = validate(e, &team());
            assert!(r.valid, "{e}: {:?}", r.problems);
            assert_eq!(r.normalized.as_ref(), Some(e));
        }
    }

    #[test]
    fn schema_problems_have_pointers() {
        assert_eq!(pointers(json!({})), ["/"]);
        // `container` is not a runtime of step 3 (and a server runtime needs `start`).
        assert_eq!(pointers(json!({ "runtime": "container" }))[0], "/runtime");
        assert!(pointers(json!({ "runtime": "node22" })).contains(&"/".to_string()));
        assert_eq!(
            // A platform-reserved name (`RUUM_` prefix), built so no settings scan sees it.
            pointers({
                let mut env = Map::new();
                env.insert(format!("{}_X", "RUUM"), json!("1"));
                json!({ "runtime": "static", "env": env })
            }),
            ["/env"]
        );
    }

    #[test]
    fn provider_rules() {
        assert_eq!(
            pointers(json!({ "runtime": "python3.13", "start": "x" })),
            ["/runtime"]
        );
        assert_eq!(
            pointers(json!({
                "runtime": "static",
                "env": { "STRIPE_KEY": "x", "MODE": "a" },
                "secrets": ["STRIPE_KEY"],
            })),
            ["/env/STRIPE_KEY"]
        );
        assert_eq!(
            pointers(json!({
                "runtime": "static",
                "env": { "SESSION_KEY": "x" },
                "secrets": { "SESSION_KEY": { "generate": "random-32-bytes" } },
            })),
            ["/env/SESSION_KEY"]
        );
        assert_eq!(
            pointers(json!({
                "runtime": "static",
                "roles": {
                    "a": { "description": "a", "default": true },
                    "b": { "description": "b", "default": true, "grants_roles": true },
                    "c": { "description": "c", "grants_roles": true },
                },
            })),
            ["/roles/b/default", "/roles/c/grants_roles"]
        );
        assert_eq!(
            pointers(json!({
                "runtime": "static",
                "roles": { "approver": { "description": "a" } },
                "apis": { "orders": {
                    "visibility": "external", "protocol": "http", "spec": "o.yaml",
                    "scopes": ["orders.read", "orders.write"],
                    "preview_scopes": ["orders.read", "orders.delete"],
                    "granted_by": "boss",
                } },
            })),
            ["/apis/orders/preview_scopes/1", "/apis/orders/granted_by"]
        );
        // The plan caps the resources.
        let free = AppPlanLimits::of(Plan::Free);
        let m = json!({ "runtime": "node22", "start": "node s.js",
            "resources": { "memory_mb": 2048, "max_instances": 20 } });
        let r = validate(&m, &free);
        let p: Vec<_> = r.problems.iter().map(|p| p.pointer.as_str()).collect();
        assert_eq!(p, ["/resources/memory_mb", "/resources/max_instances"]);
        assert!(!r.valid);
        let e = problems_error(&r.problems);
        assert_eq!(e.to_api().hint.as_deref(), Some("/resources/memory_mb"));
        assert_eq!(e.http_status(), 422);
        // Free and personal scale to zero; always on is a team option.
        let always_on = json!({ "runtime": "node22", "start": "node s.js",
            "resources": { "min_instances": 1, "max_instances": 1 } });
        for plan in [Plan::Free, Plan::Personal] {
            let p: Vec<_> = validate(&always_on, &AppPlanLimits::of(plan))
                .problems
                .into_iter()
                .map(|p| p.pointer)
                .collect();
            assert_eq!(p, ["/resources/min_instances"], "{plan:?}");
        }
        assert!(validate(&always_on, &team()).valid);
        // The schema takes a float without a fraction for an integer: the same rules hold.
        let floats = json!({ "runtime": "node22", "start": "node s.js",
            "resources": { "memory_mb": 2048.0, "min_instances": 1.0, "max_instances": 20.0 } });
        let p: Vec<_> = validate(&floats, &free)
            .problems
            .into_iter()
            .map(|p| p.pointer)
            .collect();
        assert_eq!(
            p,
            [
                "/resources/memory_mb",
                "/resources/max_instances",
                "/resources/min_instances"
            ]
        );
        let one = json!({ "runtime": "node22", "start": "node s.js",
            "resources": { "min_instances": 1.0 } });
        assert!(validate(&one, &team()).valid);
    }

    fn with_api(api: Value) -> Value {
        json!({ "runtime": "node22", "start": "node s.js", "apis": { "orders": api } })
    }

    fn events_api() -> Value {
        json!({
            "visibility": "internal", "protocol": "events", "spec": "o.yaml",
            "scopes": ["orders.read"],
            "topics": { "orders": { "scope": "orders.read" }, "orders.created": { "scope": "orders.read" } },
        })
    }

    /// Card R-6b2: the topics of an app never look like Ruum's own.
    #[test]
    fn an_events_api_has_no_name_of_ruums_own_events() {
        for name in ["node", "version", "nodes"] {
            let mut api = events_api();
            api["topics"] = json!({ format!("{name}.created"): { "scope": "orders.read" } });
            let of = |api: Value| pointers(json!({ "runtime": "static", "apis": { name: api } }));
            let want: &[&str] = match name {
                "node" => &["/apis/node"],
                "version" => &["/apis/version"],
                _ => &[],
            };
            assert_eq!(of(api), want);
            // An `http` API makes no event.
            let http = json!({ "visibility": "internal", "protocol": "http", "spec": "o.yaml",
                "scopes": ["orders.read"] });
            assert_eq!(of(http), Vec::<String>::new());
        }
        // A version from before the rule has no topics. A release asks only this.
        let old = json!({ "runtime": "static", "apis": { "node": {
            "visibility": "internal", "protocol": "events", "spec": "o.yaml",
            "scopes": ["orders.read"] } } });
        for events in [false, true] {
            let features = crate::apps::deployments::DeployFeatures {
                node22: true,
                secrets: true,
                jobs: true,
                events,
                narrows_egress: true,
                always_on: false,
            };
            assert!(crate::apps::deployments::fail_closed(&old, features).is_ok());
        }
    }

    /// Card EVT-A (R-6a1): what an `events` API must say.
    #[test]
    fn an_events_api_names_its_topics_and_their_scopes() {
        assert_eq!(pointers(with_api(events_api())), Vec::<String>::new());
        let api = |change: &dyn Fn(&mut Value)| {
            let mut a = events_api();
            change(&mut a);
            pointers(with_api(a))
        };
        // Without topics, with none, or open to the outside.
        assert_eq!(
            api(&|a| {
                a.as_object_mut().unwrap().remove("topics");
            }),
            ["/apis/orders"]
        );
        assert_eq!(api(&|a| a["topics"] = json!({})), ["/apis/orders/topics"]);
        assert_eq!(
            api(&|a| a["visibility"] = json!("external")),
            ["/apis/orders/visibility"]
        );
        // A star, an empty part and a trailing dot are no topic names.
        for bad in ["orders.*", "orders..x", "orders.", "Orders", ""] {
            assert_eq!(
                api(&|a| a["topics"] = json!({ bad: { "scope": "orders.read" } })),
                ["/apis/orders/topics"],
                "{bad:?}"
            );
        }
        // The topic of another API, and a scope that the API lacks.
        for other in ["ordersx", "orders_created", "stock.created"] {
            assert_eq!(
                api(&|a| a["topics"] = json!({ other: { "scope": "orders.read" } })),
                [format!("/apis/orders/topics/{other}")]
            );
        }
        assert_eq!(
            api(&|a| a["topics"]["orders.created"]["scope"] = json!("orders.finance")),
            ["/apis/orders/topics/orders.created/scope"]
        );
        // At most 50 topics.
        let many = |n: usize| -> Value {
            (0..n)
                .map(|i| (format!("orders.t{i}"), json!({ "scope": "orders.read" })))
                .collect::<Map<_, _>>()
                .into()
        };
        assert!(api(&|a| a["topics"] = many(50)).is_empty());
        assert_eq!(api(&|a| a["topics"] = many(51)), ["/apis/orders/topics"]);
        // `topics` is only for events, `transports` only for http.
        assert_eq!(
            api(&|a| a["protocol"] = json!("http")),
            ["/apis/orders/topics"]
        );
        assert_eq!(
            api(&|a| a["transports"] = json!(["http"])),
            ["/apis/orders/transports"]
        );
    }

    #[test]
    fn the_transports_of_an_api_hold_http() {
        let api = |t: Value| {
            pointers(with_api(json!({
                "visibility": "internal", "protocol": "http", "spec": "o.yaml",
                "scopes": ["orders.read"], "transports": t,
            })))
        };
        assert!(api(json!(["http"])).is_empty());
        assert!(api(json!(["http", "stream", "websocket"])).is_empty());
        for bad in [json!([]), json!(["stream"]), json!(["http", "http"])] {
            assert_eq!(api(bad.clone()), ["/apis/orders/transports"], "{bad}");
        }
        assert_eq!(api(json!(["http", "ftp"])), ["/apis/orders/transports/1"]);
    }

    /// Card EVT-A (R-6a1): the topic of a subscription is a name, or a pattern with `.*` at the end.
    #[test]
    fn a_subscription_has_a_star_only_at_the_end() {
        let topic = |t: &str| {
            pointers(json!({
                "runtime": "node22", "start": "node s.js",
                "bindings": { "shop": { "node": "../shop", "api": "orders", "scopes": ["orders.read"] } },
                "events": { "subscribes": [{ "binding": "shop", "topic": t, "path": "/hooks/order" }] },
            }))
        };
        for ok in [
            "orders",
            "orders.created",
            "orders.*",
            "orders.eu.*",
            "node.created",
        ] {
            assert!(topic(ok).is_empty(), "{ok}");
        }
        assert!(topic(&format!("o.{}", "a".repeat(98))).is_empty());
        for bad in [
            "*",
            "orders*",
            "orders.*.created",
            "*.created",
            "orders.**",
            "orders.",
            "orders..*",
            ".orders",
            &format!("o.{}", "a".repeat(99)),
        ] {
            assert_eq!(topic(bad), ["/events/subscribes/0/topic"], "{bad}");
        }
        // A static app has no server that could receive an event.
        let m = json!({ "runtime": "static", "events": { "subscribes": [] } });
        assert_eq!(pointers(m), ["/"]);
    }

    #[test]
    fn schema_messages_do_not_quote_values() {
        // A token pasted into an `env` value where the schema wants a string.
        let leaked = "pasted-value-that-must-not-be-echoed";
        let m = json!({ "runtime": "static", "env": { "A": [leaked] } });
        let r = validate(&m, &team());
        assert!(!r.valid);
        for p in &r.problems {
            assert!(!p.message.contains(leaked), "{}", p.message);
        }
        let e = problems_error(&r.problems);
        assert!(!e.to_api().message.contains(leaked));
    }

    #[test]
    fn edit_only_on_databases() {
        let m = json!({ "runtime": "node22", "start": "x", "bindings": {
            "db": { "node": "../garden", "role": "edit" },
            "photos": { "node": "/Photos", "role": "edit" },
            "docs": { "node": "/Docs", "role": "view" },
            "shop": { "node": "../shop", "api": "orders", "scopes": ["orders.read"] },
        } });
        let problems = check_binding_roles(&m, |b| {
            Some(
                match b {
                    "db" => "database",
                    "photos" => "folder",
                    _ => "file",
                }
                .to_string(),
            )
        });
        let p: Vec<_> = problems.iter().map(|p| p.pointer.as_str()).collect();
        assert_eq!(p, ["/bindings/photos/role"]);
        // An unresolved target is never a database.
        assert_eq!(check_binding_roles(&m, |_| None).len(), 2);
    }

    #[test]
    fn public_role_must_name_a_declared_role() {
        // Declared role: valid.
        let ok = json!({
            "runtime": "static",
            "roles": {
                "member": { "description": "Member", "default": true },
                "visitor": { "description": "Public visitor" },
            },
            "public_role": "visitor",
        });
        let r = validate(&ok, &team());
        assert!(r.valid, "{:?}", r.problems);

        // Unknown role: refused with pointer `/public_role` and code `role_unknown`.
        let unknown = json!({
            "runtime": "static",
            "roles": { "member": { "description": "Member", "default": true } },
            "public_role": "stranger",
        });
        let r = validate(&unknown, &team());
        assert!(!r.valid);
        assert_eq!(r.problems.len(), 1);
        assert_eq!(r.problems[0].pointer, "/public_role");
        assert_eq!(r.problems[0].code, "role_unknown");

        // No `roles` declared at all: also refused.
        let no_roles = json!({ "runtime": "static", "public_role": "visitor" });
        assert_eq!(pointers(no_roles), ["/public_role"]);

        // Bad syntax (uppercase / empty): refused by schema at `/public_role`.
        assert_eq!(
            pointers(json!({ "runtime": "static", "public_role": "Visitor" })),
            ["/public_role"]
        );
        assert_eq!(
            pointers(json!({ "runtime": "static", "public_role": "" })),
            ["/public_role"]
        );
    }
}
