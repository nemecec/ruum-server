//! The host lookup on Postgres (card G-1a; `docs/STEP3.md` "System lookups"; migration 0013):
//! `ruum_app_host_lookup` returns only `(tenant_id, app_id, deployment_id)` of the live deployment
//! or of a ready preview, runs with the system flag of its own body only, and is all that the
//! gateway's database role may use. `#[sqlx::test]`: one database per test (`DATABASE_URL`).

use ruum_core::actor::{Actor, Context};
use ruum_core::apps::settings::AppSettings;
use ruum_core::apps::store::postgres::PgAppStore;
use ruum_core::apps::store::{
    AppStore, Archive, DeploymentSource, DeploymentState, Environment, NewApp, NewDeployment,
};
use ruum_core::{NodeId, TenantId, UserId, VersionId};
use ruum_gateway::host::{AppHost, HostLookup, PgHostLookup, Resolved};
use sqlx::PgPool;
use uuid::Uuid;

/// A tenant with a root folder and a user, written as the system.
async fn tenant(pool: &PgPool) -> (TenantId, UserId) {
    let (t, u, root) = (TenantId::new(), UserId::new(), NodeId::new());
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "set constraints all deferred",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    sqlx::query(
        "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
         values ($1, 't', 'team', 'team', $2, 'user', $3)",
    )
    .bind(t)
    .bind(root)
    .bind(u.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into users (id, tenant_id, email, email_verified, display_name) \
         values ($1, $2, $3, true, 'x')",
    )
    .bind(u.0)
    .bind(t)
    .bind(format!("{}@example.test", u.0))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
         created_by, updated_kind, updated_by) \
         values ($1, $2, null, 'root', 'folder', $3, 'user', $3, 'user', $3)",
    )
    .bind(root)
    .bind(t)
    .bind(u.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (t, u)
}

/// A typed `webapp` node under the tenant root with its manifest version and `typed_nodes` row.
async fn app_node(pool: &PgPool, t: TenantId, u: UserId) -> NodeId {
    let (node, v) = (NodeId::new(), VersionId::new());
    let (bytes, hash) = ruum_core::nodes::typed_manifest_bytes(&serde_json::json!({}));
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "set constraints all deferred",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    sqlx::query(
        "insert into nodes (id, tenant_id, parent_id, name, kind, type, head_version, \
         owner_id, created_kind, created_by, updated_kind, updated_by) \
         select $1, $2, root_node_id, $3, 'typed', 'webapp', $4, $5, 'user', $5, 'user', $5 \
         from tenants where id = $2",
    )
    .bind(node)
    .bind(t)
    .bind(node.to_string())
    .bind(v)
    .bind(u.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
         content_hash, actor_kind, actor) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, \
         $6, 'user', $7)",
    )
    .bind(v)
    .bind(t)
    .bind(node)
    .bind(&bytes)
    .bind(bytes.len() as i64)
    .bind(hash.to_vec())
    .bind(u.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    ruum_core::providers::postgres::insert_typed_node(
        &mut tx,
        &ruum_core::providers::store::NewTypedNode {
            tenant_id: t,
            node_id: node,
            provider: ruum_core::apps::PROVIDER_ID.into(),
            type_name: ruum_core::apps::NODE_TYPE.into(),
            desired_version: v,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    node
}

fn deployment(app: NodeId, env: Environment, state: DeploymentState) -> NewDeployment {
    let archive = Uuid::now_v7().to_string();
    NewDeployment {
        image_digest: None,
        id: Uuid::now_v7(),
        app_node_id: app,
        environment: env,
        state,
        short_id: ruum_core::apps::slugs::short_id(),
        label: None,
        draft: None,
        new_chunks: Vec::new(),
        source: DeploymentSource {
            kind: "file".into(),
            node_id: None,
            version_id: None,
            files: None,
        },
        archive: Archive {
            content_hash: *blake3::hash(archive.as_bytes()).as_bytes(),
            size: archive.len() as i64,
            chunks: Vec::new(),
        },
        manifest: Some(serde_json::json!({ "static": { "root": "." } })),
        stages: serde_json::json!([]),
        migrations: serde_json::json!([]),
        published_from: None,
        expires_at: None,
    }
}

struct Seed {
    tenant: TenantId,
    user: UserId,
    garden: NodeId,
    live: Uuid,
    preview: Uuid,
    preview_short: String,
    failed_short: String,
    shed_preview_short: String,
    expired_short: String,
}

/// Tenant `acme` with the app `garden` (a live release, a ready preview, a failed preview, an
/// expired preview) and the app `shed` (a ready preview).
async fn seed(pool: &PgPool) -> Seed {
    let store = PgAppStore::new(pool.clone());
    let (t, u) = tenant(pool).await;
    store
        .ensure_tenant_settings(t, &["acme".to_string()])
        .await
        .unwrap();
    let ctx = Context {
        tenant: t,
        actor: Actor::user(u),
        scope: None,
        idempotency_key: None,
    };
    let mut apps = Vec::new();
    for slug in ["garden", "shed"] {
        let node = app_node(pool, t, u).await;
        store
            .insert_app(
                &ctx,
                NewApp {
                    node_id: node,
                    slug: slug.into(),
                    settings: AppSettings::default(),
                },
            )
            .await
            .unwrap()
            .unwrap();
        apps.push(node);
    }
    let (garden, shed) = (apps[0], apps[1]);
    let live = store
        .insert_deployment(
            &ctx,
            deployment(garden, Environment::Live, DeploymentState::Live),
        )
        .await
        .unwrap();
    let preview = store
        .insert_deployment(
            &ctx,
            deployment(garden, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    let failed = store
        .insert_deployment(
            &ctx,
            deployment(garden, Environment::Preview, DeploymentState::Failed),
        )
        .await
        .unwrap();
    let mut old = deployment(garden, Environment::Preview, DeploymentState::Ready);
    old.expires_at = Some(ruum_core::now() - time::Duration::minutes(1));
    let expired = store.insert_deployment(&ctx, old).await.unwrap();
    let shed_preview = store
        .insert_deployment(
            &ctx,
            deployment(shed, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    Seed {
        tenant: t,
        user: u,
        garden,
        live: live.id,
        preview: preview.id,
        preview_short: preview.short_id,
        failed_short: failed.short_id,
        shed_preview_short: shed_preview.short_id,
        expired_short: expired.short_id,
    }
}

fn host(app: &str, tenant: &str, short: Option<&str>) -> AppHost {
    AppHost {
        tenant_slug: tenant.into(),
        app_slug: app.into(),
        short_id: short.map(str::to_string),
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_lookup_finds_only_serving_deployments(pool: PgPool) {
    let s = seed(&pool).await;
    // The test's own connection: no tenant context and no system flag. The tables force
    // row-level security, so only the function's own system flag finds the rows.
    let lookup = PgHostLookup::new(pool.clone());
    let get = |h: AppHost| {
        let lookup = &lookup;
        async move { lookup.lookup(&h).await.unwrap() }
    };
    assert_eq!(
        get(host("garden", "acme", None)).await,
        Some(Resolved {
            tenant_id: s.tenant,
            app_id: s.garden,
            deployment_id: s.live,
        })
    );
    assert_eq!(
        get(host("garden", "acme", Some(&s.preview_short))).await,
        Some(Resolved {
            tenant_id: s.tenant,
            app_id: s.garden,
            deployment_id: s.preview,
        })
    );
    for (what, h) in [
        (
            "a failed preview",
            host("garden", "acme", Some(&s.failed_short)),
        ),
        (
            "an expired preview",
            host("garden", "acme", Some(&s.expired_short)),
        ),
        (
            "a preview of another app",
            host("garden", "acme", Some(&s.shed_preview_short)),
        ),
        (
            "an app without a live deployment",
            host("shed", "acme", None),
        ),
        ("an unknown app", host("nosuchapp", "acme", None)),
        ("an unknown tenant", host("garden", "nosuchtenant", None)),
        (
            "an unknown short ID",
            host("garden", "acme", Some("zzzzzzzz")),
        ),
        ("a reserved app slug", host("admin", "acme", None)),
        ("a reserved tenant slug", host("garden", "content", None)),
    ] {
        assert_eq!(get(h).await, None, "{what}");
    }
    // An app in the trash answers nothing.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
    )
    .bind(s.tenant)
    .bind(s.garden)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(get(host("garden", "acme", None)).await, None);
    assert_eq!(
        get(host("garden", "acme", Some(&s.preview_short))).await,
        None
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_function_returns_only_ids_and_runs_with_nothing_else(pool: PgPool) {
    let s = seed(&pool).await;
    // Exactly three result columns, all IDs.
    let cols: Vec<(String, String)> = sqlx::query_as(
        "select p.parameter_name::text, p.data_type::text \
         from information_schema.parameters p join information_schema.routines r \
         on r.specific_name = p.specific_name \
         where r.routine_name = 'ruum_app_host_lookup' and p.parameter_mode = 'OUT' \
         order by p.ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        cols,
        vec![
            ("tenant_id".to_string(), "uuid".to_string()),
            ("app_id".to_string(), "uuid".to_string()),
            ("deployment_id".to_string(), "uuid".to_string()),
        ]
    );
    // SECURITY DEFINER with a fixed search_path; the body turns the system flag on for itself
    // and puts the caller's value back.
    let (definer, config, body): (bool, Vec<String>, String) = sqlx::query_as(
        "select prosecdef, coalesce(proconfig, '{}'), prosrc from pg_proc \
         where proname = 'ruum_app_host_lookup'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(definer, "the lookup runs as its owner");
    assert!(
        config
            .iter()
            .any(|c| c == "search_path=pg_catalog, pg_temp"),
        "{config:?}"
    );
    assert!(body.contains("set_config('ruum.system', 'on', true)"));
    // Nobody but the gateway's role may execute it.
    let public: bool = sqlx::query_scalar(
        "select has_function_privilege('public', 'ruum_app_host_lookup(text, text, text)', \
         'execute')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!public, "PUBLIC may execute the lookup");
    // The flag does not leak: after a call, the same transaction reads no tenant row.
    let mut tx = pool.begin().await.unwrap();
    let found: Option<(Uuid, Uuid, Uuid)> =
        sqlx::query_as("select * from ruum_app_host_lookup('acme', 'garden', null)")
            .fetch_optional(&mut *tx)
            .await
            .unwrap();
    assert_eq!(found, Some((s.tenant.0, s.garden.0, s.live)));
    let flag: Option<String> = sqlx::query_scalar("select current_setting('ruum.system', true)")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_ne!(flag.as_deref(), Some("on"));
    let rows: i64 = sqlx::query_scalar("select count(*) from apps")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(rows, 0, "a transaction without a tenant reads no app row");
    tx.rollback().await.unwrap();
    // As the gateway's role: the lookup works, and no tenant table can be read. The role is
    // cluster-wide; the test role must be a member of it (CI grants it: `ruum_gateway` to
    // `ruum_test`). With RUUM_REQUIRE_GATEWAY_ROLE=1 (CI) a role that cannot be used fails the
    // test instead of skipping this part (review-g1a 1).
    let require = std::env::var("RUUM_REQUIRE_GATEWAY_ROLE").is_ok_and(|v| v == "1");
    let mut tx = pool.begin().await.unwrap();
    let set_role = sqlx::query("set local role ruum_gateway")
        .execute(&mut *tx)
        .await;
    match set_role {
        Ok(_) => {
            let found: Option<(Uuid, Uuid, Uuid)> =
                sqlx::query_as("select * from ruum_app_host_lookup('acme', 'garden', null)")
                    .fetch_optional(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(found, Some((s.tenant.0, s.garden.0, s.live)));
            for table in [
                "apps",
                "app_deployments",
                "tenant_app_settings",
                "app_sign_in_codes",
                "app_sessions",
                "nodes",
                "users",
                "tenants",
            ] {
                sqlx::query("savepoint t").execute(&mut *tx).await.unwrap();
                let read = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "select 1 from {table} limit 1"
                )))
                .execute(&mut *tx)
                .await;
                assert!(read.is_err(), "the gateway's role reads {table}");
                sqlx::query("rollback to savepoint t")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
        }
        Err(e) => {
            assert!(
                !require,
                "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
            );
            println!(
                "the role ruum_gateway is not usable on this cluster (no CREATEROLE for the \
                 migration, or no membership); the checks above stand alone"
            );
        }
    }
    tx.rollback().await.unwrap();
}

/// Card ADDR-1 (migration 0029): `ruum_app_moved_lookup` answers only the app slug of the
/// "moved" page of a former live address of the host's own tenant, never for a preview host, a
/// held slug, a trashed target or another tenant, and the gateway's role may execute it and
/// still read no table.
#[sqlx::test(migrations = "../../migrations")]
async fn the_moved_lookup_answers_only_the_new_slug(pool: PgPool) {
    let s = seed(&pool).await;
    let store = PgAppStore::new(pool.clone());
    let lookup = PgHostLookup::new(pool.clone());
    let ctx = |t: TenantId, u: UserId| Context {
        tenant: t,
        actor: Actor::user(u),
        scope: None,
        idempotency_key: None,
    };
    // Tenant acme deletes the app orchard; a second tenant beta has its own orchard.
    let user = s.user;
    let orchard = app_node(&pool, s.tenant, user).await;
    store
        .insert_app(
            &ctx(s.tenant, user),
            NewApp {
                node_id: orchard,
                slug: "orchard".into(),
                settings: AppSettings::default(),
            },
        )
        .await
        .unwrap()
        .unwrap();
    let moved = |h: AppHost| {
        let lookup = &lookup;
        async move { lookup.moved(&h).await.unwrap() }
    };
    // Held by an app: no page, even with a row pointing somewhere.
    assert_eq!(moved(host("orchard", "acme", None)).await, None);
    store.remove_app(s.tenant, orchard).await.unwrap();
    assert_eq!(moved(host("orchard", "acme", None)).await, None);
    store
        .set_moved_from(
            &ctx(s.tenant, user),
            s.garden,
            &ruum_core::apps::store::MovedChange {
                add: vec!["orchard".to_string()],
                remove: vec![],
            },
            &ruum_core::audit::memory::MemoryAuditLog::default(),
            ruum_core::audit::NewAuditEntry::new("app.address_moved"),
        )
        .await
        .unwrap();
    assert_eq!(
        moved(host("orchard", "acme", None)).await.as_deref(),
        Some("garden")
    );
    // The host lookup itself still finds nothing there.
    assert_eq!(
        lookup.lookup(&host("orchard", "acme", None)).await.unwrap(),
        None
    );
    for (what, h) in [
        ("a preview host", host("orchard", "acme", Some("k3m9q2xa"))),
        ("another tenant slug", host("orchard", "beta", None)),
        ("an unknown tenant", host("orchard", "nosuchtenant", None)),
        ("a live app", host("garden", "acme", None)),
        ("an unknown slug", host("nosuchapp", "acme", None)),
    ] {
        assert_eq!(moved(h).await, None, "{what}");
    }
    let (b, ub) = tenant(&pool).await;
    store
        .ensure_tenant_settings(b, &["beta".to_string()])
        .await
        .unwrap();
    let b_orchard = app_node(&pool, b, ub).await;
    store
        .insert_app(
            &ctx(b, ub),
            NewApp {
                node_id: b_orchard,
                slug: "orchard".into(),
                settings: AppSettings::default(),
            },
        )
        .await
        .unwrap()
        .unwrap();
    // B's own app does not change A's page, and A's page is not B's.
    assert_eq!(
        moved(host("orchard", "acme", None)).await.as_deref(),
        Some("garden")
    );
    assert_eq!(moved(host("orchard", "beta", None)).await, None);
    // The function returns one text column and runs as its owner with a fixed search_path.
    let cols: Vec<(String, String)> = sqlx::query_as(
        "select p.parameter_name::text, p.data_type::text \
         from information_schema.parameters p join information_schema.routines r \
         on r.specific_name = p.specific_name \
         where r.routine_name = 'ruum_app_moved_lookup' and p.parameter_mode = 'OUT' \
         order by p.ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(cols, vec![("app_slug".to_string(), "text".to_string())]);
    let (definer, config): (bool, Vec<String>) = sqlx::query_as(
        "select prosecdef, coalesce(proconfig, '{}') from pg_proc \
         where proname = 'ruum_app_moved_lookup'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(definer);
    assert!(
        config
            .iter()
            .any(|c| c == "search_path=pg_catalog, pg_temp"),
        "{config:?}"
    );
    let public: bool = sqlx::query_scalar(
        "select has_function_privilege('public', 'ruum_app_moved_lookup(text, text)', 'execute')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!public, "PUBLIC may execute the moved lookup");
    // As the gateway's role (when usable): the lookup works, the tables stay closed.
    let require = std::env::var("RUUM_REQUIRE_GATEWAY_ROLE").is_ok_and(|v| v == "1");
    let mut tx = pool.begin().await.unwrap();
    match sqlx::query("set local role ruum_gateway")
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {
            let slug: Option<String> =
                sqlx::query_scalar("select app_slug from ruum_app_moved_lookup('acme', 'orchard')")
                    .fetch_optional(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(slug.as_deref(), Some("garden"));
            sqlx::query("savepoint t").execute(&mut *tx).await.unwrap();
            let read = sqlx::query("select 1 from retired_app_slugs limit 1")
                .execute(&mut *tx)
                .await;
            assert!(read.is_err(), "the gateway's role reads retired_app_slugs");
            sqlx::query("rollback to savepoint t")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        Err(e) => assert!(
            !require,
            "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
        ),
    }
    tx.rollback().await.unwrap();
    // The target in the trash: no page.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
    )
    .bind(s.tenant)
    .bind(s.garden)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(moved(host("orchard", "acme", None)).await, None);
}

/// Card B-3a (migration 0034): `ruum_partner_key_lookup` returns only `(tenant_id, key_id)` for
/// an existing 32-byte SHA-256 key hash, runs with the system flag of its own body only, and is
/// executable by `ruum_gateway` without granting any direct read on `app_api_keys`.
#[sqlx::test(migrations = "../../migrations")]
async fn the_partner_key_lookup_returns_only_tenant_and_key_id(pool: PgPool) {
    use ruum_core::apps::apis::postgres::PgApiKeyStore;
    use ruum_core::apps::apis::{ApiKeyStore, NewApiKey, generate_partner_key};
    use ruum_gateway::partner::{PartnerKeyLookup, PgPartnerKeyLookup, ResolvedPartnerKey};

    let s = seed(&pool).await;
    let store = PgApiKeyStore::new(pool.clone());
    let ctx = Context {
        tenant: s.tenant,
        actor: Actor::user(s.user),
        scope: None,
        idempotency_key: None,
    };
    let generated = generate_partner_key();
    let now = ruum_core::now();
    let key_id = Uuid::now_v7();
    store
        .insert(
            &ctx,
            NewApiKey {
                id: key_id,
                app_id: s.garden,
                name: "ERP partner".into(),
                prefix: generated.prefix.clone(),
                key_hash: generated.key_hash,
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                created_at: now,
                expires_at: now + time::Duration::days(30),
                created_by: s.user,
            },
        )
        .await
        .unwrap();

    // The test connection has no tenant context and no system flag.
    let lookup = PgPartnerKeyLookup::new(pool.clone());
    assert_eq!(
        lookup.lookup(generated.key_hash).await.unwrap(),
        Some(ResolvedPartnerKey {
            tenant_id: s.tenant,
            key_id,
        })
    );
    assert_eq!(lookup.lookup([0u8; 32]).await.unwrap(), None);

    // Wrong-length bytea answers nothing.
    let short: Option<(Uuid, Uuid)> =
        sqlx::query_as("select tenant_id, key_id from ruum_partner_key_lookup($1)")
            .bind([1u8; 16].as_slice())
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(short, None);

    // Exactly two result columns, both UUIDs.
    let cols: Vec<(String, String)> = sqlx::query_as(
        "select p.parameter_name::text, p.data_type::text \
         from information_schema.parameters p join information_schema.routines r \
         on r.specific_name = p.specific_name \
         where r.routine_name = 'ruum_partner_key_lookup' and p.parameter_mode = 'OUT' \
         order by p.ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        cols,
        vec![
            ("tenant_id".to_string(), "uuid".to_string()),
            ("key_id".to_string(), "uuid".to_string()),
        ]
    );

    // SECURITY DEFINER with fixed search_path and its own scoped system flag.
    let (definer, config, body): (bool, Vec<String>, String) = sqlx::query_as(
        "select prosecdef, coalesce(proconfig, '{}'), prosrc from pg_proc \
         where proname = 'ruum_partner_key_lookup'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(definer, "the lookup runs as its owner");
    assert!(
        config
            .iter()
            .any(|c| c == "search_path=pg_catalog, pg_temp"),
        "{config:?}"
    );
    assert!(body.contains("set_config('ruum.system', 'on', true)"));

    // PUBLIC may not execute it.
    let public: bool = sqlx::query_scalar(
        "select has_function_privilege('public', 'ruum_partner_key_lookup(bytea)', 'execute')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!public, "PUBLIC may execute ruum_partner_key_lookup");

    // The system flag does not leak into the caller's transaction.
    let mut tx = pool.begin().await.unwrap();
    let found: Option<(Uuid, Uuid)> =
        sqlx::query_as("select tenant_id, key_id from ruum_partner_key_lookup($1)")
            .bind(generated.key_hash.as_slice())
            .fetch_optional(&mut *tx)
            .await
            .unwrap();
    assert_eq!(found, Some((s.tenant.0, key_id)));
    let flag: Option<String> = sqlx::query_scalar("select current_setting('ruum.system', true)")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_ne!(flag.as_deref(), Some("on"));
    let rows: i64 = sqlx::query_scalar("select count(*) from app_api_keys")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        rows, 0,
        "a transaction without a tenant reads no app_api_keys row"
    );
    tx.rollback().await.unwrap();

    // As ruum_gateway: the lookup works and app_api_keys stays closed.
    let require = std::env::var("RUUM_REQUIRE_GATEWAY_ROLE").is_ok_and(|v| v == "1");
    let mut tx = pool.begin().await.unwrap();
    match sqlx::query("set local role ruum_gateway")
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {
            let found: Option<(Uuid, Uuid)> =
                sqlx::query_as("select tenant_id, key_id from ruum_partner_key_lookup($1)")
                    .bind(generated.key_hash.as_slice())
                    .fetch_optional(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(found, Some((s.tenant.0, key_id)));
            sqlx::query("savepoint t").execute(&mut *tx).await.unwrap();
            let read = sqlx::query("select 1 from app_api_keys limit 1")
                .execute(&mut *tx)
                .await;
            assert!(read.is_err(), "the gateway's role reads app_api_keys");
            sqlx::query("rollback to savepoint t")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        Err(e) => assert!(
            !require,
            "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
        ),
    }
    tx.rollback().await.unwrap();
}

/// Card W-5 (migration 0035): `ruum_app_domain_lookup` answers only `(tenant_id, app_node_id)`
/// for a custom host in state `active` whose app is not in the trash, never for `pending_dns`,
/// `pending_certificate` or `failed`, and the gateway's role may execute it and still read no
/// table (including `app_domains`).
#[sqlx::test(migrations = "../../migrations")]
async fn the_custom_domain_lookup_answers_only_active_domains(pool: PgPool) {
    use ruum_core::apps::domains::postgres::PgDomainStore;
    use ruum_core::apps::domains::{
        CheckUpdate, DomainStore, InsertOutcome, NewDomain, generate_txt_token,
    };
    use ruum_gateway::domains::{CustomDomainLookup, PgCustomDomainLookup, ResolvedDomain};

    let s = seed(&pool).await;
    let store = PgDomainStore::new(pool.clone());
    let lookup = PgCustomDomainLookup::new(pool.clone());
    let ctx = Context {
        tenant: s.tenant,
        actor: Actor::user(s.user),
        scope: None,
        idempotency_key: None,
    };
    let now = ruum_core::now();
    let mk = |host: &str| {
        let (tok, hash) = generate_txt_token();
        NewDomain {
            id: Uuid::now_v7(),
            app_node_id: s.garden,
            host: host.into(),
            txt_token_hash: hash,
            txt_token: tok,
            pending_expires_at: now + time::Duration::days(7),
            created_at: now,
        }
    };

    let InsertOutcome::Inserted(pending_dns) = store
        .insert(&ctx, mk("pending-dns.example.ee"))
        .await
        .unwrap()
    else {
        panic!("insert pending_dns");
    };
    let InsertOutcome::Inserted(pending_cert) = store
        .insert(&ctx, mk("pending-cert.example.ee"))
        .await
        .unwrap()
    else {
        panic!("insert pending_cert");
    };
    store
        .record_check(
            s.tenant,
            pending_cert.id,
            CheckUpdate::PendingVerified { now },
        )
        .await
        .unwrap();
    let InsertOutcome::Inserted(active_row) =
        store.insert(&ctx, mk("active.example.ee")).await.unwrap()
    else {
        panic!("insert active");
    };
    store
        .record_check(
            s.tenant,
            active_row.id,
            CheckUpdate::PendingVerified { now },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .activate_pending("active.example.ee", now)
            .await
            .unwrap()
            .map(|a| (a.tenant_id, a.app_node_id)),
        Some((s.tenant, s.garden))
    );
    let _ = pending_dns;

    // Pending and unknown hosts MUST return None.
    assert_eq!(lookup.lookup("pending-dns.example.ee").await.unwrap(), None);
    assert_eq!(
        lookup.lookup("pending-cert.example.ee").await.unwrap(),
        None
    );
    assert_eq!(lookup.lookup("unknown.example.ee").await.unwrap(), None);
    // Active host returns ONLY (tenant_id, app_node_id).
    assert_eq!(
        lookup.lookup("active.example.ee").await.unwrap(),
        Some(ResolvedDomain {
            tenant_id: s.tenant,
            app_id: s.garden,
        })
    );

    // Function properties: SECURITY DEFINER, fixed search_path, PUBLIC has no execute.
    let (definer, config): (bool, Vec<String>) = sqlx::query_as(
        "select prosecdef, coalesce(proconfig, '{}') \
         from pg_proc where oid = 'ruum_app_domain_lookup(text)'::regprocedure",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(definer);
    assert!(
        config
            .iter()
            .any(|c| c == "search_path=pg_catalog, pg_temp"),
        "{config:?}"
    );
    let public: bool = sqlx::query_scalar(
        "select has_function_privilege('public', 'ruum_app_domain_lookup(text)', 'execute')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!public, "PUBLIC may execute the custom domain lookup");

    // The system flag does not leak out of the function.
    let mut tx = pool.begin().await.unwrap();
    let _: Option<(Uuid, Uuid)> =
        sqlx::query_as("select * from ruum_app_domain_lookup('active.example.ee')")
            .fetch_optional(&mut *tx)
            .await
            .unwrap();
    let flag: Option<String> = sqlx::query_scalar("select current_setting('ruum.system', true)")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_ne!(flag.as_deref(), Some("on"));
    tx.rollback().await.unwrap();

    // As ruum_gateway: may execute ruum_app_domain_lookup and still cannot read app_domains.
    let require = std::env::var("RUUM_REQUIRE_GATEWAY_ROLE").is_ok_and(|v| v == "1");
    let mut tx = pool.begin().await.unwrap();
    match sqlx::query("set local role ruum_gateway")
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {
            let found: Option<(Uuid, Uuid)> =
                sqlx::query_as("select * from ruum_app_domain_lookup('active.example.ee')")
                    .fetch_optional(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(found, Some((s.tenant.0, s.garden.0)));
            sqlx::query("savepoint t").execute(&mut *tx).await.unwrap();
            let read = sqlx::query("select 1 from app_domains limit 1")
                .execute(&mut *tx)
                .await;
            assert!(read.is_err(), "the gateway's role reads app_domains");
            sqlx::query("rollback to savepoint t")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        Err(e) => assert!(
            !require,
            "RUUM_REQUIRE_GATEWAY_ROLE=1, but the role ruum_gateway is not usable: {e}"
        ),
    }
    tx.rollback().await.unwrap();

    // Trashed app: custom domain lookup returns None.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
    )
    .bind(s.tenant)
    .bind(s.garden)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(lookup.lookup("active.example.ee").await.unwrap(), None);
}
