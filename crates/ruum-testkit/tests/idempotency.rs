//! Refusals that the client repairs before it sends the same request again give the
//! `Idempotency-Key` up (card REVIEW-46): the retry with the same key runs. On the backend of the
//! suites (`RUUM_SUITE_BACKEND=memory|postgres`).

use axum::http::{Method, StatusCode};
use ruum_testkit::fixtures::{self, Backend, Target};
use ruum_testkit::{RequestSpec, Who, client};
use serde_json::json;

/// `completeUpload` says that a chunk is missing. The client sends the chunk and completes again with
/// the same key: the file is made. After that the key holds the answer.
#[tokio::test]
async fn a_missing_chunk_gives_the_key_of_the_completion_up() {
    let backend = Backend::start().await;
    let (state, db) = backend.world().await;
    let w = fixtures::seed(&state).await;
    assert!(w.seeded, "the fixture world must seed");
    let app = client::app(state.clone());
    let a = &w.a;
    let who = a.principal(Who::Member);
    let complete = RequestSpec::post(format!("/v1/uploads/{}/complete", a.upload_chunked))
        .tenant(a.id)
        .header("idempotency-key", "complete-again-0001");

    let refused = client::send(&app, &complete, who).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.text());
    assert_eq!(refused.error_code().as_deref(), Some("chunk_missing"));
    let chunk = client::send(
        &app,
        &RequestSpec::new(
            Method::PUT,
            format!("/v1/uploads/{}/chunks/{}", a.upload_chunked, a.chunk_hash()),
        )
        .tenant(a.id)
        .bytes(a.chunk.clone()),
        who,
    )
    .await;
    assert!(chunk.status.is_success(), "{}", chunk.text());
    let done = client::send(&app, &complete, who).await;
    assert!(done.status.is_success(), "{}", done.text());
    assert!(!done.headers.contains_key("idempotent-replayed"));
    let again = client::send(&app, &complete, who).await;
    assert_eq!(again.status, done.status, "{}", again.text());
    assert_eq!(again.headers["idempotent-replayed"], "true");
    assert_eq!(again.json(), done.json());

    if let Some(db) = db {
        db.finish().await;
    }
    backend.finish().await;
}

/// `copyNode` refuses a file that changed during the copy and says "copy again". The same request with
/// the same key then makes the copy, once. Only the Postgres store has this refusal.
#[tokio::test]
async fn a_copy_of_a_changed_file_gives_its_key_up() {
    let backend = Backend::start().await;
    let (state, db) = backend.world().await;
    let Some(db) = db else {
        return backend.finish().await;
    };
    let w = fixtures::seed(&state).await;
    assert!(w.seeded, "the fixture world must seed");
    let app = client::app(state.clone());
    let a = &w.a;
    let who = a.principal(Who::Owner);
    let copy = RequestSpec::post(format!("/v1/nodes/{}/copy", a.node(Target::Plan)))
        .tenant(a.id)
        .header("idempotency-key", "copy-again-0001")
        .json(json!({ "parent_id": a.node(Target::Archive), "name": "copied-again" }));

    // The marks of the chunks stay old, as when a save changed the file after they were made.
    sqlx::raw_sql(
        "create function old_marks() returns trigger language plpgsql as $$ begin \
           new.created_at := now() - interval '3 days'; \
           new.last_marked_at := now() - interval '3 days'; return new; end $$; \
         create trigger old_marks before insert or update on chunks \
           for each row execute function old_marks()",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let refused = client::send(&app, &copy, who).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.text());
    assert!(refused.text().contains("copy again"), "{}", refused.text());
    sqlx::raw_sql("drop trigger old_marks on chunks")
        .execute(db.pool())
        .await
        .unwrap();
    let done = client::send(&app, &copy, who).await;
    assert!(done.status.is_success(), "{}", done.text());
    assert!(!done.headers.contains_key("idempotent-replayed"));
    let again = client::send(&app, &copy, who).await;
    assert_eq!(again.headers["idempotent-replayed"], "true");
    assert_eq!(again.json(), done.json());

    db.finish().await;
    backend.finish().await;
}
