//! Conformance suite for [`DomainStore`]: runs identically on [`memory::MemoryDomainStore`] and
//! [`postgres::PgDomainStore`] (Postgres tests need `DATABASE_URL`).

use super::*;
use crate::ids::UserId;
use serde_json::Value;

#[async_trait]
pub(crate) trait Harness: Send + Sync {
    fn store(&self) -> &dyn DomainStore;
    async fn tenant(&self) -> (TenantId, UserId);
    async fn app(&self, tenant: TenantId, user: UserId) -> NodeId;
    async fn entries(&self, tenant: TenantId, app: NodeId) -> Vec<(String, Value)>;
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn new_domain(app: NodeId, host: &str, now: OffsetDateTime) -> NewDomain {
    let (tok, hash) = generate_txt_token();
    NewDomain {
        id: Uuid::now_v7(),
        app_node_id: app,
        host: host.into(),
        txt_token_hash: hash,
        txt_token: tok,
        pending_expires_at: now + time::Duration::days(PENDING_EXPIRY_DAYS),
        created_at: now,
    }
}

pub(crate) async fn insert_list_remove_and_journal(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    let now = crate::now();

    assert!(s.list_for_app(t, app).await.unwrap().is_empty());

    let d = new_domain(app, "plants.example.ee", now);
    let id = d.id;
    let InsertOutcome::Inserted(row) = s.insert(&c, d).await.unwrap() else {
        panic!("expected Inserted");
    };
    assert_eq!(row.id, id);
    assert_eq!(row.host, "plants.example.ee");
    assert_eq!(row.state, DomainState::PendingDns);

    let list = s.list_for_app(t, app).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id);
    assert_eq!(
        s.get(t, app, id).await.unwrap().unwrap().host,
        "plants.example.ee"
    );

    // Duplicate host inside the same tenant is refused.
    assert_eq!(
        s.insert(&c, new_domain(app, "plants.example.ee", now))
            .await
            .unwrap(),
        InsertOutcome::ConflictTenantHost
    );

    // Removal deletes the row and appends app.domain_removed.
    let removed = s.remove(&c, app, id).await.unwrap().unwrap();
    assert_eq!(removed.id, id);
    assert!(s.list_for_app(t, app).await.unwrap().is_empty());
    assert!(s.remove(&c, app, id).await.unwrap().is_none());

    let entries = h.entries(t, app).await;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, "app.domain_added");
    assert_eq!(entries[0].1["domain_id"], id.to_string());
    assert_eq!(entries[0].1["host"], "plants.example.ee");
    assert_eq!(entries[1].0, "app.domain_removed");
    assert_eq!(entries[1].1["domain_id"], id.to_string());
    assert_eq!(entries[1].1["host"], "plants.example.ee");
}

pub(crate) async fn pending_does_not_block_other_tenant_but_active_does(h: &dyn Harness) {
    let s = h.store();
    let (ta, ua) = h.tenant().await;
    let (tb, ub) = h.tenant().await;
    let app_a = h.app(ta, ua).await;
    let app_b = h.app(tb, ub).await;
    let now = crate::now();

    // Tenant A adds a pending domain.
    let InsertOutcome::Inserted(ra) = s
        .insert(&ctx(ta, ua), new_domain(app_a, "shared.example.ee", now))
        .await
        .unwrap()
    else {
        panic!("tenant A insert");
    };

    // Tenant B is NOT blocked by tenant A's pending row.
    let InsertOutcome::Inserted(rb) = s
        .insert(&ctx(tb, ub), new_domain(app_b, "shared.example.ee", now))
        .await
        .unwrap()
    else {
        panic!("tenant B insert must not be blocked by pending row");
    };

    // Cross-tenant isolation: tenant B cannot see or remove tenant A's row.
    assert!(s.get(tb, app_a, ra.id).await.unwrap().is_none());
    assert!(
        s.remove(&ctx(tb, ub), app_a, ra.id)
            .await
            .unwrap()
            .is_none()
    );

    // Neither is eligible for tls_ask or active lookup yet (`pending_dns`).
    assert!(!s.tls_ask_known("shared.example.ee").await.unwrap());
    assert!(
        s.lookup_active("shared.example.ee")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.activate_pending("shared.example.ee", now)
            .await
            .unwrap()
            .is_none()
    );

    // Tenant A proves DNS -> pending_certificate.
    s.record_check(ta, ra.id, CheckUpdate::PendingVerified { now })
        .await
        .unwrap();
    assert!(s.tls_ask_known("shared.example.ee").await.unwrap());
    // Still NOT active in lookup_active until activated!
    assert!(
        s.lookup_active("shared.example.ee")
            .await
            .unwrap()
            .is_none()
    );

    // Activate on first TLS request -> active (only once).
    assert_eq!(
        s.activate_pending("shared.example.ee", now).await.unwrap(),
        Some((ta, app_a))
    );
    assert_eq!(
        s.activate_pending("shared.example.ee", now).await.unwrap(),
        None,
        "second activation is a no-op"
    );
    assert!(s.tls_ask_known("shared.example.ee").await.unwrap());
    assert_eq!(
        s.lookup_active("shared.example.ee").await.unwrap(),
        Some((ta, app_a))
    );
    assert!(
        s.is_active_for_app(ta, app_a, "shared.example.ee")
            .await
            .unwrap()
    );
    assert!(
        !s.is_active_for_app(tb, app_b, "shared.example.ee")
            .await
            .unwrap()
    );

    // Now tenant B trying to verify its pending row sees it fail because A holds it active.
    s.record_check(tb, rb.id, CheckUpdate::PendingVerified { now })
        .await
        .unwrap();
    let rb_after = s.get(tb, app_b, rb.id).await.unwrap().unwrap();
    assert_eq!(rb_after.state, DomainState::Failed);

    // A third tenant trying to add the active host gets ConflictActive.
    let (tc, uc) = h.tenant().await;
    let app_c = h.app(tc, uc).await;
    assert_eq!(
        s.insert(&ctx(tc, uc), new_domain(app_c, "shared.example.ee", now))
            .await
            .unwrap(),
        InsertOutcome::ConflictActive
    );
}

pub(crate) async fn pending_expires_after_seven_days_and_remove_app_cleans_up(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let now = crate::now();

    let InsertOutcome::Inserted(row) = s
        .insert(&ctx(t, u), new_domain(app, "expire.example.ee", now))
        .await
        .unwrap()
    else {
        panic!("insert");
    };

    // Before 7 days: not expired.
    assert_eq!(
        s.expire_pending(now + time::Duration::days(6), 100)
            .await
            .unwrap(),
        0
    );
    // At 7 days: transitions to failed with plain error.
    assert_eq!(
        s.expire_pending(now + time::Duration::days(7), 100)
            .await
            .unwrap(),
        1
    );
    let after = s.get(t, app, row.id).await.unwrap().unwrap();
    assert_eq!(after.state, DomainState::Failed);
    assert!(after.pending_expires_at.is_none());
    assert!(after.error.is_some());
    assert!(!s.tls_ask_known("expire.example.ee").await.unwrap());

    // remove_app cleans up all domains of the app.
    s.remove_app(t, app).await.unwrap();
    assert!(s.list_for_app(t, app).await.unwrap().is_empty());
}

/// Kimi review of W-5, finding 1: a stale DNS proof never takes a host. Tenant B (a former DNS
/// controller) verified first and left its row in `pending_certificate`; tenant A verifies later.
/// A's newer proof moves B's row back to `pending_dns`, the first request activates A, and B's
/// row fails. A proof older than `PROOF_FRESH_SECONDS` activates nothing, and a re-check that no
/// longer sees the records moves a `pending_certificate` row back to `pending_dns`.
pub(crate) async fn the_newest_fresh_proof_decides(h: &dyn Harness) {
    let s = h.store();
    let (ta, ua) = h.tenant().await;
    let (tb, ub) = h.tenant().await;
    let app_a = h.app(ta, ua).await;
    let app_b = h.app(tb, ub).await;
    let now = crate::now();
    let host = "contested.example.ee";

    let InsertOutcome::Inserted(rb) = s
        .insert(&ctx(tb, ub), new_domain(app_b, host, now))
        .await
        .unwrap()
    else {
        panic!("B inserts");
    };
    let InsertOutcome::Inserted(ra) = s
        .insert(&ctx(ta, ua), new_domain(app_a, host, now))
        .await
        .unwrap()
    else {
        panic!("A inserts");
    };
    let earlier = now - time::Duration::minutes(5);
    s.record_check(tb, rb.id, CheckUpdate::PendingVerified { now: earlier })
        .await
        .unwrap();
    assert_eq!(
        s.get(tb, app_b, rb.id).await.unwrap().unwrap().state,
        DomainState::PendingCertificate
    );
    s.record_check(ta, ra.id, CheckUpdate::PendingVerified { now })
        .await
        .unwrap();
    let rb_now = s.get(tb, app_b, rb.id).await.unwrap().unwrap();
    assert_eq!(rb_now.state, DomainState::PendingDns);
    assert_eq!(rb_now.error.as_deref(), Some(PROOF_SUPERSEDED_ERROR));
    // B's older proof committing late (a slow verification) never supersedes A's newer one.
    s.record_check(tb, rb.id, CheckUpdate::PendingVerified { now: earlier })
        .await
        .unwrap();
    assert_eq!(
        s.get(tb, app_b, rb.id).await.unwrap().unwrap().state,
        DomainState::PendingDns
    );
    assert_eq!(
        s.get(ta, app_a, ra.id).await.unwrap().unwrap().state,
        DomainState::PendingCertificate
    );
    assert_eq!(
        s.activate_pending(host, now).await.unwrap(),
        Some((ta, app_a))
    );
    let rb_end = s.get(tb, app_b, rb.id).await.unwrap().unwrap();
    assert_eq!(rb_end.state, DomainState::Failed);
    assert_eq!(s.lookup_active(host).await.unwrap(), Some((ta, app_a)));

    // A stale proof activates nothing; a lost record goes back to pending_dns.
    let stale_host = "stale.example.ee";
    let InsertOutcome::Inserted(rs) = s
        .insert(&ctx(ta, ua), new_domain(app_a, stale_host, now))
        .await
        .unwrap()
    else {
        panic!("stale inserts");
    };
    let old = now - time::Duration::seconds(PROOF_FRESH_SECONDS + 60);
    s.record_check(ta, rs.id, CheckUpdate::PendingVerified { now: old })
        .await
        .unwrap();
    assert_eq!(s.activate_pending(stale_host, now).await.unwrap(), None);
    assert!(s.tls_ask_known(stale_host).await.unwrap());
    s.record_check(
        ta,
        rs.id,
        CheckUpdate::CertificateLost {
            now,
            error: "gone".into(),
        },
    )
    .await
    .unwrap();
    let rs_now = s.get(ta, app_a, rs.id).await.unwrap().unwrap();
    assert_eq!(rs_now.state, DomainState::PendingDns);
    assert!(!s.tls_ask_known(stale_host).await.unwrap());
    // Leave no pending row behind for the expiry case of this shared store.
    s.remove(&ctx(ta, ua), app_a, rs.id).await.unwrap();
}

pub(crate) async fn run_all(h: &dyn Harness) {
    insert_list_remove_and_journal(h).await;
    the_newest_fresh_proof_decides(h).await;
    pending_does_not_block_other_tenant_but_active_does(h).await;
    pending_expires_after_seven_days_and_remove_app_cleans_up(h).await;
}

mod runner {
    use super::*;
    use crate::apps::roles::conformance::tests::{pg_app, pg_tenant};
    use crate::journal::memory::MemoryJournal;
    use crate::journal::{EventType, Journal};

    struct Mem {
        store: memory::MemoryDomainStore,
        journal: Arc<MemoryJournal>,
    }

    #[async_trait]
    impl Harness for Mem {
        fn store(&self) -> &dyn DomainStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            (TenantId::new(), UserId::new())
        }
        async fn app(&self, _: TenantId, _: UserId) -> NodeId {
            NodeId::new()
        }
        async fn entries(&self, tenant: TenantId, app: NodeId) -> Vec<(String, Value)> {
            let c = ctx(tenant, UserId::new());
            let mut e = self
                .journal
                .node_entries(
                    &c,
                    app,
                    i64::MAX,
                    &[EventType::AppDomainAdded, EventType::AppDomainRemoved],
                    100,
                )
                .await
                .unwrap();
            e.reverse();
            e.into_iter()
                .map(|e| (e.event.as_str().to_string(), e.data))
                .collect()
        }
    }

    #[tokio::test]
    async fn memory_domain_store_conforms() {
        let journal = Arc::new(MemoryJournal::default());
        run_all(&Mem {
            store: memory::MemoryDomainStore::new(Some(journal.clone())),
            journal,
        })
        .await;
    }

    struct Pg {
        pool: sqlx::PgPool,
        store: postgres::PgDomainStore,
    }

    #[async_trait]
    impl Harness for Pg {
        fn store(&self) -> &dyn DomainStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            pg_tenant(&self.pool).await
        }
        async fn app(&self, t: TenantId, u: UserId) -> NodeId {
            pg_app(&self.pool, t, u).await
        }
        async fn entries(&self, tenant: TenantId, app: NodeId) -> Vec<(String, Value)> {
            let mut tx = self.pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query_as(
                "select type, data from journal where tenant_id = $1 and node_id = $2 \
                 and type in ('app.domain_added', 'app.domain_removed') order by seq",
            )
            .bind(tenant)
            .bind(app)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
        }
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_domain_store_conforms(pool: sqlx::PgPool) {
        let h = Pg {
            store: postgres::PgDomainStore::new(pool.clone()),
            pool,
        };
        run_all(&h).await;
    }

    /// Kimi re-check 2 of W-5: verification, re-checks and activation of one host run at the
    /// same time without a deadlock (one lock order: the host lock, then rows) and end with one
    /// active row at most.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_concurrent_verification_and_activation_never_deadlock(pool: sqlx::PgPool) {
        let store = Arc::new(postgres::PgDomainStore::new(pool.clone()));
        let host = "busy.example.ee";
        let mut rows = Vec::new();
        for _ in 0..4 {
            let (t, u) = pg_tenant(&pool).await;
            let app = pg_app(&pool, t, u).await;
            let InsertOutcome::Inserted(r) = store
                .insert(&ctx(t, u), new_domain(app, host, crate::now()))
                .await
                .unwrap()
            else {
                panic!("insert");
            };
            rows.push(r);
        }
        let mut tasks = Vec::new();
        for round in 0..3 {
            for r in &rows {
                let (s, t, id) = (store.clone(), r.tenant_id, r.id);
                tasks.push(tokio::spawn(async move {
                    let now = crate::now() + time::Duration::milliseconds(round);
                    s.record_check(t, id, CheckUpdate::PendingVerified { now })
                        .await
                }));
                let (s, t, id) = (store.clone(), r.tenant_id, r.id);
                tasks.push(tokio::spawn(async move {
                    s.record_check(
                        t,
                        id,
                        CheckUpdate::CertificateStillVerified { now: crate::now() },
                    )
                    .await
                }));
                let s = store.clone();
                tasks.push(tokio::spawn(async move {
                    s.activate_pending(host, crate::now()).await.map(|_| ())
                }));
            }
        }
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let active: i64 = {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query_scalar(
                "select count(*) from app_domains where host = $1 and state = 'active'",
            )
            .bind(host)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
        };
        assert!(active <= 1, "{active} active rows for one host");
    }

    /// Mutation test target: even with FORCE RLS disabled on `app_domains`, every tenant query
    /// still filters by `tenant_id` so tenant B never reads tenant A's rows.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_domain_store_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
        let store = postgres::PgDomainStore::new(pool.clone());
        let (ta, ua) = pg_tenant(&pool).await;
        let (tb, _ub) = pg_tenant(&pool).await;
        let app_a = pg_app(&pool, ta, ua).await;
        let InsertOutcome::Inserted(row) = store
            .insert(
                &ctx(ta, ua),
                new_domain(app_a, "rls.example.ee", crate::now()),
            )
            .await
            .unwrap()
        else {
            panic!("insert");
        };
        sqlx::query("alter table app_domains no force row level security")
            .execute(&pool)
            .await
            .unwrap();
        assert!(store.get(tb, app_a, row.id).await.unwrap().is_none());
        assert!(store.list_for_app(tb, app_a).await.unwrap().is_empty());
    }
}
