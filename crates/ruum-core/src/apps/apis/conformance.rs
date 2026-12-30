//! Conformance suite of [`ApiKeyStore`]: [`memory::MemoryApiKeyStore`] and
//! [`postgres::PgApiKeyStore`] pass the same cases.

use super::*;
use crate::journal::{EventType, Journal};

#[async_trait]
pub(crate) trait Harness: Send + Sync {
    fn store(&self) -> &dyn ApiKeyStore;
    async fn tenant(&self) -> (TenantId, UserId);
    async fn app(&self, tenant: TenantId, user: UserId) -> NodeId;
    async fn journal_events(&self, tenant: TenantId, app: NodeId) -> Vec<(EventType, Value)>;
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn new_key(app: NodeId, user: UserId, name: &str, expires_days: i64) -> NewApiKey {
    let generated = generate_partner_key();
    let now = crate::now();
    NewApiKey {
        id: Uuid::now_v7(),
        app_id: app,
        name: name.into(),
        prefix: generated.prefix,
        key_hash: generated.key_hash,
        api: "orders".into(),
        scopes: vec!["orders.read".into()],
        rate_limit_per_minute: 60,
        created_at: now,
        expires_at: now + time::Duration::days(expires_days),
        created_by: user,
    }
}

pub(crate) async fn insert_list_revoke_and_journal(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);

    // 365 days hits the table's exact upper bound check (`expires_at <= created_at + 365 days`).
    let k1 = new_key(app, u, "partner one", 365);
    let k2 = new_key(app, u, "partner two", 30);
    let k3 = new_key(app, u, "partner three", 7);

    let w1 = s.insert(&c, k1.clone()).await.unwrap();
    assert!(w1.change.seq.is_some());
    assert_eq!(w1.value.name, "partner one");
    assert_eq!(w1.value.prefix, k1.prefix);
    assert_eq!(w1.value.key_hash, k1.key_hash);
    assert_eq!(w1.value.created_by, u);
    assert!(w1.value.last_used_at.is_none());
    assert!(w1.value.revoked_at.is_none());

    let w2 = s.insert(&c, k2.clone()).await.unwrap();
    let w3 = s.insert(&c, k3.clone()).await.unwrap();

    // `get` finds it by tenant and key ID.
    let got = s.get(t, w1.value.id).await.unwrap().unwrap();
    assert_eq!(got.id, w1.value.id);
    assert_eq!(got.prefix, w1.value.prefix);

    // Paged listing, oldest first.
    let p1 = s
        .list(
            t,
            app,
            PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(p1.items.len(), 2);
    assert_eq!(p1.items[0].id, w1.value.id);
    assert_eq!(p1.items[1].id, w2.value.id);
    assert!(p1.next_cursor.is_some());

    let p2 = s
        .list(
            t,
            app,
            PageRequest {
                cursor: p1.next_cursor,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.items[0].id, w3.value.id);
    assert!(p2.next_cursor.is_none());

    // Revoking writes `app.api_key_revoked` once; a second revoke is idempotent.
    let rev = s.revoke(&c, app, w2.value.id).await.unwrap();
    assert!(matches!(rev, Some(Some(_))));
    let rev_again = s.revoke(&c, app, w2.value.id).await.unwrap();
    assert!(matches!(rev_again, Some(None)));

    let after = s.get(t, w2.value.id).await.unwrap().unwrap();
    assert!(after.revoked_at.is_some());
    assert_eq!(after.revoked_by, Some(c.actor));

    // Journal holds three created events and one revoked event, never a secret.
    let events = h.journal_events(t, app).await;
    let created_count = events
        .iter()
        .filter(|(ty, _)| *ty == EventType::AppApiKeyCreated)
        .count();
    let revoked_count = events
        .iter()
        .filter(|(ty, _)| *ty == EventType::AppApiKeyRevoked)
        .count();
    assert_eq!(created_count, 3);
    assert_eq!(revoked_count, 1);
    let rev_ev = events
        .iter()
        .find(|(ty, _)| *ty == EventType::AppApiKeyRevoked)
        .unwrap();
    assert_eq!(rev_ev.1["credential_id"], w2.value.id.to_string());
    assert_eq!(rev_ev.1["api"], "orders");
}

pub(crate) async fn last_used_updates_at_most_once_a_minute(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    let w = s
        .insert(&c, new_key(app, u, "rate-check", 30))
        .await
        .unwrap();
    let t0 = crate::now();

    assert!(s.touch_last_used(t, w.value.id, t0).await.unwrap());
    let r = s.get(t, w.value.id).await.unwrap().unwrap();
    assert!(r.last_used_at.is_some());

    // 30 seconds later: must not update.
    let t1 = t0 + time::Duration::seconds(30);
    assert!(!s.touch_last_used(t, w.value.id, t1).await.unwrap());

    // 61 seconds later: updates.
    let t2 = t0 + time::Duration::seconds(61);
    assert!(s.touch_last_used(t, w.value.id, t2).await.unwrap());
    let r2 = s.get(t, w.value.id).await.unwrap().unwrap();
    assert!(r2.last_used_at.unwrap() >= t0 + time::Duration::seconds(60));
}

pub(crate) async fn tenant_and_app_isolation(h: &dyn Harness) {
    let s = h.store();
    let (ta, ua) = h.tenant().await;
    let (tb, ub) = h.tenant().await;
    let app_a1 = h.app(ta, ua).await;
    let app_a2 = h.app(ta, ua).await;
    let app_b = h.app(tb, ub).await;

    let ca = ctx(ta, ua);
    let cb = ctx(tb, ub);
    let ka = s
        .insert(&ca, new_key(app_a1, ua, "alpha", 30))
        .await
        .unwrap();
    let kb = s
        .insert(&cb, new_key(app_b, ub, "bravo", 30))
        .await
        .unwrap();

    // Tenant B cannot read, list, revoke, touch or purge tenant A's key.
    assert!(s.get(tb, ka.value.id).await.unwrap().is_none());
    assert_eq!(
        s.list(tb, app_a1, PageRequest::default())
            .await
            .unwrap()
            .items
            .len(),
        0
    );
    assert!(s.revoke(&cb, app_b, ka.value.id).await.unwrap().is_none());
    assert!(s.revoke(&cb, app_a1, ka.value.id).await.unwrap().is_none());
    assert!(
        !s.touch_last_used(tb, ka.value.id, crate::now())
            .await
            .unwrap()
    );
    assert_eq!(s.remove_app(tb, app_a1).await.unwrap(), 0);

    // Same tenant, another app: cannot revoke A1's key under A2.
    assert!(s.revoke(&ca, app_a2, ka.value.id).await.unwrap().is_none());
    assert!(
        s.get(ta, ka.value.id)
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_none()
    );

    // Purge of app A1 deletes only A1's keys; B's stay.
    assert_eq!(s.remove_app(ta, app_a1).await.unwrap(), 1);
    assert!(s.get(ta, ka.value.id).await.unwrap().is_none());
    assert!(s.get(tb, kb.value.id).await.unwrap().is_some());
}

pub(crate) async fn active_key_cap_per_app(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app1 = h.app(t, u).await;
    let app2 = h.app(t, u).await;
    let c = ctx(t, u);

    let mut first_id = None;
    for i in 0..MAX_ACTIVE_API_KEYS_PER_APP {
        let w = s
            .insert(&c, new_key(app1, u, &format!("partner-{i}"), 30))
            .await
            .unwrap();
        if first_id.is_none() {
            first_id = Some(w.value.id);
        }
    }
    // Over the active key cap on app1: creating another key is refused.
    let err = s
        .insert(&c, new_key(app1, u, "partner-over", 30))
        .await
        .unwrap_err();
    match err {
        Error::Api(api) => assert_eq!(api.code, ErrorCode::QuotaExceeded),
        other => panic!("expected QuotaExceeded, got {other:?}"),
    }
    // Another app in the same tenant keeps its own cap.
    s.insert(&c, new_key(app2, u, "partner-other-app", 30))
        .await
        .unwrap();
    // Revoking one active key on app1 frees a slot for a new key.
    let rev = s.revoke(&c, app1, first_id.unwrap()).await.unwrap();
    assert!(matches!(rev, Some(Some(_))));
    s.insert(&c, new_key(app1, u, "partner-replacement", 30))
        .await
        .unwrap();
}

pub(crate) async fn run_all(h: &dyn Harness) {
    insert_list_revoke_and_journal(h).await;
    last_used_updates_at_most_once_a_minute(h).await;
    tenant_and_app_isolation(h).await;
    active_key_cap_per_app(h).await;
}

mod runners {
    use super::*;
    use crate::journal::memory::MemoryJournal;

    struct Mem {
        store: memory::MemoryApiKeyStore,
        journal: Arc<MemoryJournal>,
    }

    #[async_trait]
    impl Harness for Mem {
        fn store(&self) -> &dyn ApiKeyStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            (TenantId::new(), UserId::new())
        }
        async fn app(&self, _: TenantId, _: UserId) -> NodeId {
            NodeId::new()
        }
        async fn journal_events(&self, tenant: TenantId, app: NodeId) -> Vec<(EventType, Value)> {
            let c = Context {
                tenant,
                actor: Actor::user(UserId::new()),
                scope: None,
                idempotency_key: None,
            };
            self.journal
                .node_entries(
                    &c,
                    app,
                    i64::MAX,
                    &[EventType::AppApiKeyCreated, EventType::AppApiKeyRevoked],
                    100,
                )
                .await
                .unwrap()
                .into_iter()
                .map(|e| (e.event, e.data))
                .collect()
        }
    }

    #[tokio::test]
    async fn memory_api_key_store_conforms() {
        let journal = Arc::new(MemoryJournal::default());
        let h = Mem {
            store: memory::MemoryApiKeyStore::new(Some(journal.clone())),
            journal,
        };
        run_all(&h).await;
    }

    struct Pg {
        pool: sqlx::PgPool,
        store: postgres::PgApiKeyStore,
    }

    async fn pg_tenant(pool: &sqlx::PgPool) -> (TenantId, UserId) {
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

    async fn pg_app(pool: &sqlx::PgPool, t: TenantId, u: UserId) -> NodeId {
        let (node, v) = (NodeId::new(), crate::ids::VersionId::new());
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(&serde_json::json!({}));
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
        crate::providers::postgres::insert_typed_node(
            &mut tx,
            &crate::providers::store::NewTypedNode {
                tenant_id: t,
                node_id: node,
                provider: crate::apps::PROVIDER_ID.into(),
                type_name: crate::apps::NODE_TYPE.into(),
                desired_version: v,
            },
        )
        .await
        .unwrap();
        sqlx::query("insert into apps (tenant_id, node_id, slug) values ($1, $2, $3)")
            .bind(t)
            .bind(node)
            .bind(format!("app-{}", &node.0.simple().to_string()[20..]))
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        node
    }

    #[async_trait]
    impl Harness for Pg {
        fn store(&self) -> &dyn ApiKeyStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            pg_tenant(&self.pool).await
        }
        async fn app(&self, tenant: TenantId, user: UserId) -> NodeId {
            pg_app(&self.pool, tenant, user).await
        }
        async fn journal_events(&self, tenant: TenantId, app: NodeId) -> Vec<(EventType, Value)> {
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            let rows: Vec<(String, Value)> = sqlx::query_as(
                "select type, data from journal \
                 where tenant_id = $1 and node_id = $2 \
                 and type in ('app.api_key_created', 'app.api_key_revoked') \
                 order by seq",
            )
            .bind(tenant)
            .bind(app)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            rows.into_iter()
                .map(|(ty, data)| (EventType::from_wire(&ty), data))
                .collect()
        }
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_api_key_store_conforms(pool: sqlx::PgPool) {
        let h = Pg {
            store: postgres::PgApiKeyStore::new(pool.clone()),
            pool,
        };
        run_all(&h).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_api_key_store_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
        sqlx::query("alter table app_api_keys no force row level security")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("alter table app_api_keys disable row level security")
            .execute(&pool)
            .await
            .unwrap();
        let h = Pg {
            store: postgres::PgApiKeyStore::new(pool.clone()),
            pool,
        };
        tenant_and_app_isolation(&h).await;
    }
}
