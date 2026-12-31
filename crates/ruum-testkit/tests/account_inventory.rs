//! Positive evidence from disposable suite worlds. No server route calls these scans.
#[path = "account_inventory/fixture.rs"]
mod fixture;
#[path = "account_inventory/postgres.rs"]
mod postgres;
#[path = "account_inventory/queue.rs"]
mod queue;

use ruum_core::databases::engine::{self, EngineKind, RoleKind, StatementMode};
use ruum_core::identity::idempotency::{Begin, KeyRef, StoredResponse};
use ruum_testkit::backend::{Backend, Kind};
use serde_json::{Value, json};

#[tokio::test]
async fn migrated_schema_has_exactly_the_classified_columns() {
    let backend = Backend::postgres().await;
    let (state, db) = backend.world().await;
    let db = db.unwrap();
    postgres::check_schema(db.pool()).await;
    drop(state);
    db.finish().await;
    backend.finish().await;
}

// The standard garden uses the SQLite memory engine. Exercise the separate PG data
// cluster as well when the suite requests one. A connection fallback must fail here.
async fn data_cluster(engine: &dyn engine::DatabaseEngine, people: &[fixture::Person]) {
    assert!(
        engine.has_lens(),
        "configured Postgres data cluster is unavailable"
    );
    let db = engine::conformance::Fixture::new(engine).await;
    let readback: Result<_, engine::EngineError> = async {
        db.migrate("create table fixture_people (marker text primary key)")
            .await?;
        for p in people {
            db.run(
                RoleKind::Owner,
                StatementMode::Write,
                "insert into fixture_people values ($1)",
                vec![engine::Value::Text(p.text.clone())],
            )
            .await?;
        }
        db.run(
            RoleKind::Owner,
            StatementMode::Read,
            "select marker from fixture_people",
            vec![],
        )
        .await
    }
    .await;
    engine
        .drop_database(db.db())
        .await
        .expect("close disposable data database");
    let rows = readback
        .expect("scan configured Postgres data cluster")
        .rows;
    for p in people {
        assert!(
            rows.contains(&vec![engine::Value::Text(p.text.clone())]),
            "missing data cluster marker"
        );
    }
}

async fn markers(backend: Backend) {
    let (state, db, handles) = match backend.kind() {
        Kind::Memory => {
            let (state, handles) = Backend::memory_world_with_handles();
            (state, None, Some(handles))
        }
        Kind::Postgres => {
            let (state, db) = backend.world().await;
            (state, db, None)
        }
    };
    let world = ruum_testkit::fixtures::seed(&state).await;
    assert!(world.seeded, "fixture principals failed to sign in");
    let pool = db.as_ref().map(|world| world.pool());
    let queue = queue::Queue::new(&state.services, pool);
    let people = fixture::plant(&state.services, &world, &queue).await;
    assert_eq!(people.len(), 2, "expected the account and its control");
    assert_ne!(people[0].user, people[1].user);
    assert_ne!(people[0].agent, people[1].agent);
    assert_ne!(people[0].email, people[1].email);
    assert_ne!(people[0].home, people[1].home);
    assert_ne!(people[0].text, people[1].text);
    let mut keys = Vec::new();
    for (p, team) in people.iter().zip([&world.a, &world.b]) {
        let key = KeyRef {
            tenant: team.id,
            actor: p.user.0,
            key: p.text.clone(),
        };
        let cache = &state.services.idempotency;
        assert_eq!(
            cache
                .begin(&key, "POST", "/fixture", [1; 32])
                .await
                .unwrap(),
            Begin::Fresh
        );
        let response = StoredResponse {
            status: 201,
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(&json!({"copies": [{"note": p.text}]})).unwrap(),
        };
        cache.finish(&key, &response).await.unwrap();
        keys.push(key);
    }
    for key in &keys {
        let body = if let Some(handles) = &handles {
            handles
                .idempotency
                .stored_response(key)
                .expect("missing cached response")
                .body
        } else {
            let mut tx = postgres::read_tx(pool.unwrap(), key.tenant)
                .await
                .expect("connect to idempotency store");
            let body: Vec<u8> = sqlx::query_scalar(
                "select response_body from idempotency_keys where tenant_id=$1 and actor=$2 and key=$3",
            ).bind(key.tenant).bind(key.actor).bind(&key.key).fetch_one(&mut *tx).await.expect("read cached response");
            tx.rollback().await.unwrap();
            body
        };
        let value: Value = serde_json::from_slice(&body).expect("decoded cached JSON response");
        assert_eq!(
            value.pointer("/copies/0/note").and_then(Value::as_str),
            Some(key.key.as_str())
        );
    }
    for (idx, (person, team)) in people.iter().zip([&world.a, &world.b]).enumerate() {
        let other_text = &people[1 - idx].text;
        if let Some(handles) = &handles {
            assert!(
                handles
                    .mailer
                    .sent()
                    .iter()
                    .any(|mail| mail.to == person.email
                        && mail.subject == "A new way to sign in was added to your Ruum account"
                        && mail.body.contains(&person.email)),
                "missing linked-identity mail"
            );
        }
        person
            .scan(&state.services, team, &world.b, other_text)
            .await;
        queue.scan(world.b.id, person).await;
        if let Some(pool) = pool {
            postgres::scan(pool, person, team, &world.b).await;
        }
    }
    queue.assert_missing_event_fails(world.b.id).await;
    if let Some(pool) = pool {
        postgres::scan_unplanted_must_fail(
            pool,
            &[world.a.id, world.b.id, people[0].home, people[1].home],
        )
        .await;
    }
    if pool.is_some() && std::env::var_os("RUUM_DBHOST_URL").is_some_and(|url| !url.is_empty()) {
        let engine = state
            .services
            .database_engines
            .get(EngineKind::Postgres)
            .expect("configured data engine");
        data_cluster(engine.as_ref(), &people).await;
    }
    drop(queue);
    drop(state);
    if let Some(db) = db {
        db.finish().await;
    }
    backend.finish().await;
}

#[tokio::test]
async fn both_markers_in_memory() {
    markers(Backend::memory()).await;
}

#[tokio::test]
async fn both_markers_in_postgres() {
    markers(Backend::postgres().await).await;
}
