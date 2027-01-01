//! Card ALWAYSON2: the publish of an always-on app whose migrations ran finds the space busy. With the
//! Postgres stores, for the lock, and on the data cluster, because a server app needs a real database URL.
use super::automatic_rollback::{live, publish_ready};
use super::*;
use crate::apps::store::postgres::workspace_limit_key;

const SERVER: &[u8] = b"require('http').createServer((q,s)=>s.end('ok')).listen(process.env.PORT)";

/// A ready preview of a server app with the database bindings `bound`; `db` has the `migrations`.
async fn preview(
    w: &World,
    app: NodeId,
    min: u32,
    bound: &[(&str, NodeId)],
    migrations: &[(&str, &str)],
) -> AppDeployment {
    let mut yaml = format!(
        "runtime: node22\nstart: node server.js\nresources: {{ min_instances: {min} }}\n\
         migrations:\n  db: migrations/\nbindings:\n"
    );
    for (name, node) in bound {
        yaml += &format!("  {name}:\n    node: \"node:{node}\"\n    role: edit\n");
    }
    let mut files: Vec<(&str, &[u8])> = vec![("app.yaml", yaml.as_bytes()), ("server.js", SERVER)];
    files.extend(migrations.iter().map(|(name, sql)| (*name, sql.as_bytes())));
    let d = w.deploy_files(&w.a(), app, &files, None).await.unwrap();
    let d = w.settled(&w.a(), app, d.id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    d
}

/// The databases that the live app may use now.
async fn granted(w: &World, app: NodeId) -> Vec<(String, NodeId)> {
    let query = BindingQuery {
        principal: Some(app.0),
        active_only: true,
        limit: 500,
        ..Default::default()
    };
    let rows = w.s.apps.store().list_bindings(w.team.id, &query).await;
    let mut rows: Vec<_> = rows
        .unwrap()
        .into_iter()
        .map(|b| (b.name, b.target_node_id))
        .collect();
    rows.sort();
    rows
}

/// The database goes back, the grant that the new version drops is there again, the old version stays
/// live, and the same call goes live later.
#[sqlx::test(migrations = "../../migrations")]
async fn a_busy_space_undoes_the_migrations_of_a_publish(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        let Some(engine) = pg_engine().await else {
            return;
        };
        let mut s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
        use_engine(&mut s, engine);
        let w = world_on((s, crate::apps::AppParts::postgres(pool.clone())), true).await;
        w.s.apps.set_always_on(true);
        let shop = w.database(w.data, "Shop").await;
        let stock = w.database(w.data, "Stock").await;
        let app = w.app(w.data, "Shop app").await;
        let plants = ("migrations/0001_plants.sql", PLANTS);
        let beds = ("migrations/0002_beds.sql", BEDS);
        let both = [("db", shop), ("stock", stock)];
        let first = preview(&w, app, 0, &both, &[plants]).await;
        let mut made = vec![
            w.branch_of(first.id, "db").await,
            w.branch_of(first.id, "stock").await,
        ];
        let first = publish_ready(&w, app, first).await;
        let before = granted(&w, app).await;
        assert_eq!(before.len(), 2, "{before:?}");

        let next = preview(&w, app, 1, &both[..1], &[plants, beds]).await;
        made.extend([w.branch_of(next.id, "db").await, shop, stock]);
        let mut space = pool.begin().await.unwrap();
        sqlx::query("select pg_advisory_xact_lock($1)")
            .bind(workspace_limit_key("sandboxes", w.team.id))
            .execute(&mut *space)
            .await
            .unwrap();
        let (c, publish) = (w.a(), PublishDeployment::default());
        let busy =
            w.s.apps
                .publish_deployment(&c, app, next.id, publish, "https://ruum.test")
                .await
                .unwrap_err();
        assert!(busy.to_api().retry_after.is_some(), "{busy:?}");
        let (status, _, _, details) = refusal(&busy);
        assert_eq!((status, &details["reason"]), (409, &json!("space_busy")));
        assert_eq!(details["rollback"][0]["outcome"], "restored", "{details}");
        assert_eq!(w.tables(shop).await, ["plants"]);
        assert_eq!(granted(&w, app).await, before);
        assert_eq!(live(&w, app).await, first);

        space.rollback().await.unwrap();
        let second = publish_ready(&w, app, next).await;
        assert_eq!(live(&w, app).await, second);
        assert_eq!(w.tables(shop).await, ["beds", "plants"]);
        assert_eq!(granted(&w, app).await, before[..1]);
        pg_drop(&w, &made).await;
    })
    .await;
}
