//! What an approval is bound to does not change by accident (backlog S-107): the stored `changes`,
//! the binding targets and the manifest hash of a request, for every kind of change, are compared
//! with `bound.json`. That file was written by the code from before `apps::changes`. When a card
//! changes it on purpose, it gives [`BOUND_VERSION`] a new number: approvals that wait then are stale.
//! The test prints the new content when it fails.

use super::*;
use std::collections::HashMap;

const SPEC: &[u8] = b"openapi: 3.1.0\ninfo:\n  title: Orders\n  version: 1.0.0\npaths: {}\n";
const PLANTS: &[u8] =
    b"-- ruum:classes public.plants.id=normal public.plants.owner_email=personal\n\
create table plants (id integer primary key, owner_email text)\n";
const PLANTS_2: &[u8] = b"alter table plants add column city text\n";
const DB: &str = "bindings:\n  db:\n    node: /Projects/garden\n    role: edit\n";

struct Case {
    name: &'static str,
    live: Option<&'static str>,
    next: &'static str,
    files: &'static [(&'static str, &'static [u8])],
}

fn cases() -> Vec<Case> {
    let case = |name, live, next, files| Case {
        name,
        live,
        next,
        files,
    };
    vec![
        case("first publish", None, "runtime: static\n", &[]),
        case(
            "only code",
            Some("runtime: static\n"),
            "runtime: static\n",
            &[],
        ),
        case(
            "binding added",
            Some("runtime: static\n"),
            "runtime: static\nbindings:\n  docs:\n    node: /Projects/Docs A\n    role: view\n",
            &[],
        ),
        case(
            "bindings changed, kept and removed",
            Some(
                "runtime: static\nbindings:\n  docs:\n    node: /Projects/Docs A\n    role: view\n  \
                 kept:\n    node: /Projects/Docs A\n    role: view\n  old:\n    node: /Projects/Docs B\n    \
                 role: view\n",
            ),
            "runtime: static\nbindings:\n  docs:\n    node: /Projects/Docs B\n    role: view\n  \
             kept:\n    node: /Projects/Docs A\n    role: view\n",
            &[],
        ),
        case(
            "API binding added",
            Some("runtime: static\n"),
            "runtime: static\nbindings:\n  shop:\n    node: /Projects/Orders\n    api: orders\n    \
             scopes: [orders.write, orders.read]\n",
            &[],
        ),
        case(
            "roles",
            Some(
                "runtime: static\nroles:\n  viewer:\n    description: View\n    default: true\n  \
                 legacy:\n    description: Old\n",
            ),
            "runtime: static\nroles:\n  viewer:\n    description: View\n    grants_roles: true\n  \
             editor:\n    description: Edit\n    default: true\n",
            &[],
        ),
        case(
            "offered API",
            Some("runtime: static\n"),
            "runtime: static\napis:\n  orders:\n    visibility: external\n    protocol: http\n    \
             spec: o.yaml\n    scopes: [orders.read]\n    audience: [users, partners]\n",
            &[("o.yaml", SPEC)],
        ),
        case(
            "secrets",
            Some("runtime: static\nsecrets: [OLD_KEY]\n"),
            "runtime: static\nsecrets: [NEW_KEY]\n",
            &[],
        ),
        case(
            "public",
            None,
            "runtime: static\naccess: public\npublic_role: guest\nroles:\n  guest:\n    \
             description: Visitor\n",
            &[],
        ),
    ]
}

/// `v` with the IDs of `names` by name and every other ID as `<id>`.
fn plain(v: &Value, names: &HashMap<Uuid, &str>) -> Value {
    match v {
        Value::String(s) => match s.parse::<Uuid>() {
            Ok(id) => json!(names.get(&id).map_or("<id>".into(), |n| format!("<{n}>"))),
            Err(_) => v.clone(),
        },
        Value::Array(a) => a.iter().map(|v| plain(v, names)).collect(),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), plain(v, names)))
            .collect(),
        _ => v.clone(),
    }
}

async fn postgres_database(w: &World, name: &str) -> NodeId {
    let id =
        w.s.databases
            .create(
                &w.o(),
                CreateDatabase {
                    parent_id: w.folder,
                    name: name.into(),
                    manifest: json!({
                        "engine": "postgres", "version": "17", "plan": "shared-small",
                    }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    for _ in 0..600 {
        let view = w.s.databases.get(&w.o(), id).await.unwrap();
        if view.status.state == ProviderState::Ready {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("database {id} is still provisioning");
}

async fn set_secret(w: &World, app: NodeId, name: &str) {
    let value = crate::runtime::SecretValue::new("a value that no request shows");
    let input = crate::apps::secrets::SetSecretInput {
        value: Some(value),
        preview: None,
    };
    w.s.apps
        .set_app_secret(&w.o(), app, name, input)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_approval_is_bound_to_the_same_as_before() {
    let w = world().await;
    crate::apps::install_database_bindings(&w.s, None);
    let docs_a = w.node(w.folder, "Docs A", NodeKind::Folder).await;
    let docs_b = w.node(w.folder, "Docs B", NodeKind::Folder).await;
    let db = postgres_database(&w, "garden").await;
    let orders = w.app("Orders").await;
    let site = w
        .site(
            "orders site",
            &[
                (
                    "app.yaml",
                    b"runtime: static\napis:\n  orders:\n    visibility: internal\n    protocol: http\n    spec: o.yaml\n    scopes: [orders.read, orders.write]\n",
                ),
                ("index.html", INDEX),
                ("o.yaml", SPEC),
            ],
        )
        .await;
    let dep = w.preview(&w.o(), orders, site).await;
    w.publish(&w.o(), orders, dep, None).await.unwrap();
    let agent = w.agent_with(w.owner, Role::Manage).await;
    let mut names: HashMap<Uuid, &str> = [
        (docs_a.0, "docs a"),
        (docs_b.0, "docs b"),
        (db.0, "database"),
        (orders.0, "orders"),
        (agent.actor.actor.id.0, "agent"),
        (w.owner.0, "owner"),
    ]
    .into();
    let mut got = serde_json::Map::new();
    let mut add = |name: &str, names: &HashMap<Uuid, &str>, r: Result<Requested>| {
        let v = match r {
            Ok(r) => json!({
                "changes": plain(&r.changes, names),
                "bound_bindings": plain(&r.bound_bindings, names),
                "manifest_hash": hex::encode(r.manifest_hash),
            }),
            Err(e) => json!({ "refused": hint(&e) }),
        };
        got.insert(name.into(), v);
    };
    let apps = &w.s.apps;
    let read = async |app: NodeId, dep: Uuid, force: bool, manifest: Option<Value>| {
        let row = apps.store().get_app(w.team.id, app).await.unwrap().unwrap();
        let mut d = apps
            .store()
            .get_deployment(w.team.id, app, dep)
            .await
            .unwrap()
            .unwrap();
        d.manifest = manifest.or(d.manifest);
        apps.requested(&agent, &row, &d, force).await
    };

    for c in cases() {
        let app = w.app(&format!("App {}", c.name)).await;
        for secret in ["OLD_KEY", "NEW_KEY"] {
            if c.live.unwrap_or_default().contains(secret) || c.next.contains(secret) {
                set_secret(&w, app, secret).await;
            }
        }
        if let Some(live) = c.live {
            let site = w
                .site(
                    &format!("live of {}", c.name),
                    &[("app.yaml", live.as_bytes()), ("index.html", INDEX)],
                )
                .await;
            names.insert(site.0, "live folder");
            let dep = w.preview(&w.o(), app, site).await;
            w.publish(&w.o(), app, dep, None).await.unwrap();
        }
        let mut files = vec![("app.yaml", c.next.as_bytes()), ("index.html", INDEX)];
        files.extend_from_slice(c.files);
        let site = w.site(&format!("next of {}", c.name), &files).await;
        names.insert(site.0, "new folder");
        let dep = w.preview(&agent, app, site).await;
        add(c.name, &names, read(app, dep, false, None).await);
    }

    // The tables of a database: the first migrations, one more, and the way back across it.
    let app = w.app("App tables").await;
    let yaml = format!("runtime: static\n{DB}");
    let with = format!("{yaml}migrations:\n  db: migrations\n");
    let bare = w
        .site(
            "no tables",
            &[("app.yaml", yaml.as_bytes()), ("index.html", INDEX)],
        )
        .await;
    let tables = w
        .site(
            "tables",
            &[("app.yaml", with.as_bytes()), ("index.html", INDEX)],
        )
        .await;
    names.insert(bare.0, "bare folder");
    names.insert(tables.0, "tables folder");
    let folder = w.node(tables, "migrations", NodeKind::Folder).await;
    let put = async |name: &str, sql: &'static [u8]| {
        let f = w.node(folder, name, NodeKind::File).await;
        w.s.transfers
            .put_content(&w.o(), f, bytes::Bytes::from_static(sql), None, None)
            .await
            .unwrap();
    };
    put("0001_plants.sql", PLANTS).await;
    let dep = w.preview(&w.o(), app, bare).await;
    let Published::Live(first) = w.publish(&w.o(), app, dep, None).await.unwrap() else {
        panic!("a person's publish goes live");
    };
    let dep = w.preview(&w.o(), app, tables).await;
    add("tables", &names, read(app, dep, false, None).await);
    w.publish(&w.o(), app, dep, None).await.unwrap();
    put("0002_city.sql", PLANTS_2).await;
    let dep = w.preview(&w.o(), app, tables).await;
    add(
        "one more table change",
        &names,
        read(app, dep, false, None).await,
    );
    add("rollback", &names, read(app, first.id, false, None).await);
    add(
        "forced rollback",
        &names,
        read(app, first.id, true, None).await,
    );

    // A server, its addresses and jobs, and what a request refuses: only the manifest counts.
    let app = w.app("App server").await;
    let site = w
        .site("server", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let dep = w.preview(&w.o(), app, site).await;
    w.publish(&w.o(), app, dep, None).await.unwrap();
    let dep = w.preview(&w.o(), app, site).await;
    let server = json!({
        "runtime": "node22",
        "egress": { "allow": ["b.example.test", "a.example.test"] },
        "jobs": { "nightly": { "schedule": "0 3 * * *", "path": "/nightly" } },
    });
    add("server", &names, read(app, dep, false, Some(server)).await);
    let events = json!({
        "runtime": "static",
        "events": { "subscribes": [{ "node": "/Projects/Orders", "api": "orders", "topics": ["a"] }] },
    });
    add("events", &names, read(app, dep, false, Some(events)).await);

    let got = Value::Object(got);
    // Shown when the test fails.
    println!("the new content of bound.json: {got}");
    let want: Value = serde_json::from_str(include_str!("bound.json")).unwrap();
    for (name, v) in got.as_object().unwrap() {
        assert_eq!(want.get(name), Some(v), "{name}");
    }
    assert_eq!(
        got.as_object().unwrap().len(),
        want.as_object().unwrap().len()
    );
}
