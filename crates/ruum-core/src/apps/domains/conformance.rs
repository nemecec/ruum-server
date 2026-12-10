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
        Some(Activation {
            tenant_id: ta,
            app_node_id: app_a,
            first: true
        })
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
        s.is_active_for_app(ta, app_a, "shared.example.ee", now)
            .await
            .unwrap()
    );
    assert!(
        !s.is_active_for_app(tb, app_b, "shared.example.ee", now)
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
        s.activate_pending(host, now)
            .await
            .unwrap()
            .map(|a| (a.tenant_id, a.app_node_id)),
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
    // ... and gets no certificate either: `tls_ask` follows the activation rule (Kimi review of
    // W-5 round 2).
    assert!(!s.tls_ask_known(stale_host).await.unwrap());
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

/// Kimi review 2 of W-5, findings 3 and 5, and review of W-5 change 1 (b): an older DNS outcome
/// never overrides a newer one; an active row whose TXT is missing is still served but is no
/// sign-in target; a lost CNAME revokes at once; a row activated again is not `first`.
pub(crate) async fn older_outcomes_lose_and_reactivation_is_not_first(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let now = crate::now();
    let host = "ordered.example.ee";
    let InsertOutcome::Inserted(r) = s
        .insert(&ctx(t, u), new_domain(app, host, now))
        .await
        .unwrap()
    else {
        panic!("insert");
    };
    s.record_check(t, r.id, CheckUpdate::PendingVerified { now })
        .await
        .unwrap();
    assert_eq!(
        s.activate_pending(host, now).await.unwrap(),
        Some(Activation {
            tenant_id: t,
            app_node_id: app,
            first: true
        })
    );
    let first_activated = s.get(t, app, r.id).await.unwrap().unwrap().activated_at;
    assert!(first_activated.is_some());
    let at = |hours: i64| now + time::Duration::hours(hours);
    let state = || async { s.get(t, app, r.id).await.unwrap().unwrap() };

    // A newer success, then older outcomes that arrive late: none of them changes the row.
    s.record_check(t, r.id, CheckUpdate::ActiveVerified { now: at(2) })
        .await
        .unwrap();
    for older in [
        CheckUpdate::ActiveRevoked {
            now: at(1),
            pending_expires_at: at(200),
        },
        CheckUpdate::ActiveCnameLost {
            now: at(1),
            pending_expires_at: at(200),
        },
        CheckUpdate::ActiveTxtMissing {
            now: at(1),
            first_seen: at(1),
        },
    ] {
        s.record_check(t, r.id, older.clone()).await.unwrap();
        let row = state().await;
        assert_eq!(row.state, DomainState::Active, "{older:?}");
        assert!(row.txt_missing_since.is_none(), "{older:?}");
    }
    assert!(s.is_active_for_app(t, app, host, now).await.unwrap());

    // A newer TXT miss: still served, but no sign-in target.
    s.record_check(
        t,
        r.id,
        CheckUpdate::ActiveTxtMissing {
            now: at(3),
            first_seen: at(3),
        },
    )
    .await
    .unwrap();
    assert!(state().await.txt_missing_since.is_some());
    assert_eq!(s.lookup_active(host).await.unwrap(), Some((t, app)));
    assert!(!s.is_active_for_app(t, app, host, now).await.unwrap());
    s.record_check(t, r.id, CheckUpdate::ActiveVerified { now: at(4) })
        .await
        .unwrap();
    assert!(s.is_active_for_app(t, app, host, now).await.unwrap());

    // No answer: no state or proof change.
    let before = state().await;
    s.record_check(t, r.id, CheckUpdate::Unreachable { now: at(5) })
        .await
        .unwrap();
    let after = state().await;
    assert_eq!(after.state, DomainState::Active);
    assert_eq!(after.last_checked_at, before.last_checked_at);
    assert!(after.last_attempt_at.is_some());
    // ... but no sign-in target until an answer arrives (second review of W-5, T-196).
    assert!(!s.is_active_for_app(t, app, host, now).await.unwrap());

    // The CNAME is gone: back to pending_dns at once.
    s.record_check(
        t,
        r.id,
        CheckUpdate::ActiveCnameLost {
            now: at(6),
            pending_expires_at: at(6 + 24 * PENDING_EXPIRY_DAYS),
        },
    )
    .await
    .unwrap();
    let row = state().await;
    assert_eq!(row.state, DomainState::PendingDns);
    assert_eq!(row.error.as_deref(), Some(CNAME_LOST_ERROR));
    assert_eq!(s.lookup_active(host).await.unwrap(), None);
    assert!(!s.is_active_for_app(t, app, host, now).await.unwrap());

    // Verified and activated again: not the first activation (no new certificate charge).
    s.record_check(t, r.id, CheckUpdate::PendingVerified { now: at(7) })
        .await
        .unwrap();
    assert_eq!(
        s.activate_pending(host, at(7)).await.unwrap(),
        Some(Activation {
            tenant_id: t,
            app_node_id: app,
            first: false
        })
    );
    assert_eq!(state().await.activated_at, first_activated);
    s.remove(&ctx(t, u), app, r.id).await.unwrap();
}

/// Kimi re-check of the W-5 review fixes: a "records missing" outcome that is newer than the
/// proof wins also when it commits after an older proof moved the row on (verified, or even
/// activated): activation keeps the proof time, so the late loss still revokes.
pub(crate) async fn a_newer_loss_wins_over_an_older_advance(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let t0 = crate::now();
    let t1 = t0 + time::Duration::seconds(30);

    // Activated with the proof of t0; the loss seen at t1 commits after the activation.
    let host = "late-loss.example.ee";
    let InsertOutcome::Inserted(r) = s
        .insert(&ctx(t, u), new_domain(app, host, t0))
        .await
        .unwrap()
    else {
        panic!("insert");
    };
    s.record_check(t, r.id, CheckUpdate::PendingVerified { now: t0 })
        .await
        .unwrap();
    assert!(
        s.activate_pending(host, t0 + time::Duration::minutes(1))
            .await
            .unwrap()
            .is_some()
    );
    s.record_check(
        t,
        r.id,
        CheckUpdate::CertificateLost {
            now: t1,
            error: "gone".into(),
        },
    )
    .await
    .unwrap();
    let row = s.get(t, app, r.id).await.unwrap().unwrap();
    assert_eq!(row.state, DomainState::PendingDns);
    assert!(row.pending_expires_at.is_some());
    assert_eq!(s.lookup_active(host).await.unwrap(), None);
    assert!(!s.is_active_for_app(t, app, host, t1).await.unwrap());

    // Verified with the proof of t0; a newer "still waiting" at t1 commits afterwards.
    let host2 = "late-wait.example.ee";
    let InsertOutcome::Inserted(r2) = s
        .insert(&ctx(t, u), new_domain(app, host2, t0))
        .await
        .unwrap()
    else {
        panic!("insert 2");
    };
    s.record_check(t, r2.id, CheckUpdate::PendingVerified { now: t0 })
        .await
        .unwrap();
    s.record_check(
        t,
        r2.id,
        CheckUpdate::PendingStillWaiting {
            now: t1,
            error: "waiting".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        s.get(t, app, r2.id).await.unwrap().unwrap().state,
        DomainState::PendingDns
    );
    assert!(!s.tls_ask_known(host2).await.unwrap());
    s.remove_app(t, app).await.unwrap();
}

/// Kimi review 2 of W-5, finding 2: a row whose DNS gives no answer records only an attempt and
/// goes to the back of the due queue, so such rows cannot hold every batch.
pub(crate) async fn unanswered_rows_take_turns(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let base = crate::now() + time::Duration::hours(1);
    let mut ids = Vec::new();
    for (host, minutes) in [("turn-a.example.ee", 2), ("turn-b.example.ee", 1)] {
        let InsertOutcome::Inserted(r) = s
            .insert(&ctx(t, u), new_domain(app, host, crate::now()))
            .await
            .unwrap()
        else {
            panic!("insert {host}");
        };
        s.record_check(
            t,
            r.id,
            CheckUpdate::PendingVerified {
                now: base - time::Duration::minutes(minutes),
            },
        )
        .await
        .unwrap();
        ids.push(r.id);
    }
    let order = || async {
        s.due_for_verification(base, time::Duration::ZERO, time::Duration::days(1000), 1000)
            .await
            .unwrap()
            .into_iter()
            .filter(|r| ids.contains(&r.id))
            .map(|r| r.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(order().await, vec![ids[0], ids[1]]);
    let proof = s
        .get(t, app, ids[0])
        .await
        .unwrap()
        .unwrap()
        .last_checked_at;
    s.record_check(t, ids[0], CheckUpdate::Unreachable { now: base })
        .await
        .unwrap();
    assert_eq!(order().await, vec![ids[1], ids[0]]);
    let row = s.get(t, app, ids[0]).await.unwrap().unwrap();
    assert_eq!(row.state, DomainState::PendingCertificate);
    assert_eq!(row.last_checked_at, proof, "no answer is no proof");
    for id in ids {
        s.remove(&ctx(t, u), app, id).await.unwrap();
    }
}

/// Second review of W-5 (T-196): a re-check that gets no DNS answer never keeps an old proof
/// valid. The row is no sign-in target while its last attempt has no answer or its last answered
/// check is older than [`SIGN_IN_PROOF_MAX_HOURS`]; an unanswered row is due again after
/// [`UNANSWERED_RETRY_MINUTES`]; after [`TXT_MISSING_GRACE_DAYS`] without an answered check it
/// goes back to `pending_dns`, unless an answer arrived meanwhile.
pub(crate) async fn unanswered_active_rows_lose_sign_in_and_then_the_host(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    // Whole microseconds: Postgres keeps no more, and the test compares stored times.
    let now = crate::now();
    let now = now
        .replace_nanosecond(now.nanosecond() / 1000 * 1000)
        .unwrap();
    let host = "unanswered.example.ee";
    let InsertOutcome::Inserted(r) = s
        .insert(&ctx(t, u), new_domain(app, host, now))
        .await
        .unwrap()
    else {
        panic!("insert");
    };
    s.record_check(t, r.id, CheckUpdate::PendingVerified { now })
        .await
        .unwrap();
    assert!(s.activate_pending(host, now).await.unwrap().is_some());
    let at = |minutes: i64| now + time::Duration::minutes(minutes);
    let hour = 60;
    let state = || async { s.get(t, app, r.id).await.unwrap().unwrap() };
    let rid = r.id;
    let due = |when: OffsetDateTime| async move {
        s.due_for_verification(
            when,
            time::Duration::days(1000),
            time::Duration::hours(ACTIVE_RECHECK_HOURS),
            1000,
        )
        .await
        .unwrap()
        .iter()
        .any(|d| d.id == rid)
    };
    assert!(s.is_active_for_app(t, app, host, now).await.unwrap());

    // An answered check is a sign-in proof for SIGN_IN_PROOF_MAX_HOURS, no longer.
    s.record_check(t, r.id, CheckUpdate::ActiveVerified { now: at(hour) })
        .await
        .unwrap();
    let max = SIGN_IN_PROOF_MAX_HOURS * hour;
    assert!(
        s.is_active_for_app(t, app, host, at(hour + max))
            .await
            .unwrap()
    );
    assert!(
        !s.is_active_for_app(t, app, host, at(hour + max + 1))
            .await
            .unwrap(),
        "a stale answered check is no sign-in proof (queue backlog)"
    );

    // No answer: still served, no sign-in target, a warning, and due again within the hour.
    s.record_check(t, r.id, CheckUpdate::Unreachable { now: at(2 * hour) })
        .await
        .unwrap();
    let row = state().await;
    assert_eq!(row.state, DomainState::Active);
    assert_eq!(row.error.as_deref(), Some(NO_ANSWER_WARNING));
    assert_eq!(s.lookup_active(host).await.unwrap(), Some((t, app)));
    assert!(
        !s.is_active_for_app(t, app, host, at(2 * hour))
            .await
            .unwrap()
    );
    assert!(!due(at(2 * hour + UNANSWERED_RETRY_MINUTES - 1)).await);
    assert!(due(at(2 * hour + UNANSWERED_RETRY_MINUTES)).await);

    // An answer that sees both records: a sign-in target again, the warning gone.
    s.record_check(t, r.id, CheckUpdate::ActiveVerified { now: at(3 * hour) })
        .await
        .unwrap();
    assert!(
        s.is_active_for_app(t, app, host, at(3 * hour))
            .await
            .unwrap()
    );
    assert_eq!(state().await.error, None);
    assert!(!due(at(3 * hour + UNANSWERED_RETRY_MINUTES)).await);
    // A late, older "no answer" changes neither the sign-in proof nor the shown status.
    s.record_check(
        t,
        r.id,
        CheckUpdate::Unreachable {
            now: at(3 * hour - 1),
        },
    )
    .await
    .unwrap();
    assert!(
        s.is_active_for_app(t, app, host, at(3 * hour))
            .await
            .unwrap()
    );
    assert_eq!(state().await.error, None);

    // A late "no answer for 3 days" decided before that answer changes nothing.
    let grace = TXT_MISSING_GRACE_DAYS * 24 * hour;
    s.record_check(
        t,
        r.id,
        CheckUpdate::ActiveUnanswered {
            now: at(3 * hour + grace - 1),
            answered_before: at(3 * hour - 1),
            pending_expires_at: at(3 * hour + grace + 7 * 24 * hour),
        },
    )
    .await
    .unwrap();
    assert_eq!(state().await.state, DomainState::Active);

    // 3 days with no answered check: back to pending_dns, not served, no proof time recorded.
    s.record_check(t, r.id, CheckUpdate::Unreachable { now: at(4 * hour) })
        .await
        .unwrap();
    s.record_check(
        t,
        r.id,
        CheckUpdate::ActiveUnanswered {
            now: at(3 * hour + grace),
            answered_before: at(3 * hour),
            pending_expires_at: at(3 * hour + grace + 7 * 24 * hour),
        },
    )
    .await
    .unwrap();
    let row = state().await;
    assert_eq!(row.state, DomainState::PendingDns);
    assert_eq!(row.error.as_deref(), Some(NO_ANSWER_REVOKED_ERROR));
    assert_eq!(
        row.last_checked_at,
        Some(at(3 * hour)),
        "no answer is no proof"
    );
    assert_eq!(row.last_attempt_at, Some(at(3 * hour + grace)));
    assert_eq!(
        row.pending_expires_at,
        Some(at(3 * hour + grace + 7 * 24 * hour))
    );
    assert!(row.txt_missing_since.is_none());
    assert_eq!(s.lookup_active(host).await.unwrap(), None);
    assert!(
        !s.is_active_for_app(t, app, host, at(3 * hour + grace))
            .await
            .unwrap()
    );
    s.remove(&ctx(t, u), app, r.id).await.unwrap();
}

/// Kimi review 2 of W-5, finding 4: the store refuses the insert at the per-app limit.
pub(crate) async fn the_per_app_limit_holds(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let other = h.app(t, u).await;
    let now = crate::now();
    for i in 0..MAX_DOMAINS_PER_APP {
        assert!(matches!(
            s.insert(
                &ctx(t, u),
                new_domain(app, &format!("q{i}.example.ee"), now)
            )
            .await
            .unwrap(),
            InsertOutcome::Inserted(_)
        ));
    }
    assert_eq!(
        s.insert(&ctx(t, u), new_domain(app, "one-more.example.ee", now))
            .await
            .unwrap(),
        InsertOutcome::QuotaExceeded
    );
    assert!(matches!(
        s.insert(&ctx(t, u), new_domain(other, "one-more.example.ee", now))
            .await
            .unwrap(),
        InsertOutcome::Inserted(_)
    ));
    s.remove_app(t, app).await.unwrap();
    s.remove_app(t, other).await.unwrap();
}

/// Kimi review of W-5 round 2: the T-196 rule on the pending path. A `pending_certificate`
/// proof whose newer re-check got no answer is no proof: `tls_ask` refuses the host and
/// activation does not take it, so a former DNS controller cannot claim a host it lost minutes
/// ago. A late "no answer" older than the proof changes nothing, and a newer answered re-check
/// makes the proof usable again.
pub(crate) async fn a_newer_unanswered_attempt_blocks_a_pending_proof(h: &dyn Harness) {
    let s = h.store();
    let (ta, ua) = h.tenant().await;
    let (tb, ub) = h.tenant().await;
    let app_a = h.app(ta, ua).await;
    let app_b = h.app(tb, ub).await;
    let now = crate::now();
    let minute = time::Duration::minutes(1);
    let (t0, t1, t2) = (now - 4 * minute, now - 3 * minute, now - 2 * minute);

    // B alone: the proof, a late older no-answer, a newer no-answer, a newer answer.
    let host = "lame.example.ee";
    let InsertOutcome::Inserted(rb) = s
        .insert(&ctx(tb, ub), new_domain(app_b, host, now))
        .await
        .unwrap()
    else {
        panic!("B inserts");
    };
    s.record_check(tb, rb.id, CheckUpdate::PendingVerified { now: t0 })
        .await
        .unwrap();
    assert!(s.tls_ask_known(host).await.unwrap());
    s.record_check(tb, rb.id, CheckUpdate::Unreachable { now: t0 - minute })
        .await
        .unwrap();
    assert!(
        s.tls_ask_known(host).await.unwrap(),
        "a no-answer older than the proof changes nothing"
    );
    s.record_check(tb, rb.id, CheckUpdate::Unreachable { now: t1 })
        .await
        .unwrap();
    assert_eq!(
        s.get(tb, app_b, rb.id).await.unwrap().unwrap().state,
        DomainState::PendingCertificate
    );
    assert!(
        !s.tls_ask_known(host).await.unwrap(),
        "a newer unanswered attempt: no certificate"
    );
    assert_eq!(
        s.activate_pending(host, now).await.unwrap(),
        None,
        "a newer unanswered attempt: no activation"
    );
    s.record_check(tb, rb.id, CheckUpdate::CertificateStillVerified { now: t2 })
        .await
        .unwrap();
    assert!(s.tls_ask_known(host).await.unwrap());
    assert_eq!(
        s.activate_pending(host, now)
            .await
            .unwrap()
            .map(|a| (a.tenant_id, a.app_node_id)),
        Some((tb, app_b))
    );
    s.remove(&ctx(tb, ub), app_b, rb.id).await.unwrap();

    // The takeover of the review: B verified, then lost the zone to A (B's re-check gets no
    // answer). B cannot take the host before A verifies; A's newer proof then wins.
    let host = "handover.example.ee";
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
    s.record_check(tb, rb.id, CheckUpdate::PendingVerified { now: t0 })
        .await
        .unwrap();
    s.record_check(tb, rb.id, CheckUpdate::Unreachable { now: t1 })
        .await
        .unwrap();
    assert!(!s.tls_ask_known(host).await.unwrap());
    assert_eq!(s.activate_pending(host, now).await.unwrap(), None);
    assert!(s.lookup_active(host).await.unwrap().is_none());
    s.record_check(ta, ra.id, CheckUpdate::PendingVerified { now: t2 })
        .await
        .unwrap();
    assert_eq!(
        s.activate_pending(host, now)
            .await
            .unwrap()
            .map(|a| (a.tenant_id, a.app_node_id)),
        Some((ta, app_a))
    );
    assert_eq!(
        s.get(tb, app_b, rb.id).await.unwrap().unwrap().state,
        DomainState::Failed
    );
    s.remove(&ctx(ta, ua), app_a, ra.id).await.unwrap();
    s.remove(&ctx(tb, ub), app_b, rb.id).await.unwrap();
}

pub(crate) async fn run_all(h: &dyn Harness) {
    insert_list_remove_and_journal(h).await;
    the_newest_fresh_proof_decides(h).await;
    a_newer_unanswered_attempt_blocks_a_pending_proof(h).await;
    older_outcomes_lose_and_reactivation_is_not_first(h).await;
    a_newer_loss_wins_over_an_older_advance(h).await;
    unanswered_rows_take_turns(h).await;
    unanswered_active_rows_lose_sign_in_and_then_the_host(h).await;
    the_per_app_limit_holds(h).await;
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

    async fn system_exec(pool: &sqlx::PgPool, sql: &str, t: TenantId, id: NodeId) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
            .bind(t)
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Kimi review 2 of W-5, finding 1: the active domain of an app in the trash is still
    /// re-checked (its pending rows are not), so a lost proof revokes it, another space can then
    /// add the host, and a restore does not bring the host back.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_trashed_apps_keep_their_active_domains_checked(pool: sqlx::PgPool) {
        let store = postgres::PgDomainStore::new(pool.clone());
        let (ta, ua) = pg_tenant(&pool).await;
        let (tb, ub) = pg_tenant(&pool).await;
        let app_a = pg_app(&pool, ta, ua).await;
        let app_b = pg_app(&pool, tb, ub).await;
        let now = crate::now();
        let host = "trashed.example.ee";
        let InsertOutcome::Inserted(r) = store
            .insert(&ctx(ta, ua), new_domain(app_a, host, now))
            .await
            .unwrap()
        else {
            panic!("insert");
        };
        let InsertOutcome::Inserted(p) = store
            .insert(
                &ctx(ta, ua),
                new_domain(app_a, "trashed-pending.example.ee", now),
            )
            .await
            .unwrap()
        else {
            panic!("insert pending");
        };
        store
            .record_check(ta, r.id, CheckUpdate::PendingVerified { now })
            .await
            .unwrap();
        assert!(store.activate_pending(host, now).await.unwrap().is_some());
        system_exec(
            &pool,
            "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
            ta,
            app_a,
        )
        .await;
        assert_eq!(store.lookup_active(host).await.unwrap(), None);

        let later = now + time::Duration::hours(25);
        let due: Vec<Uuid> = store
            .due_for_verification(later, time::Duration::ZERO, time::Duration::hours(24), 100)
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert!(
            due.contains(&r.id),
            "the active row of a trashed app is due"
        );
        assert!(
            !due.contains(&p.id),
            "pending rows of a trashed app are not"
        );

        store
            .record_check(
                ta,
                r.id,
                CheckUpdate::ActiveRevoked {
                    now: later,
                    pending_expires_at: later + time::Duration::days(PENDING_EXPIRY_DAYS),
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .insert(&ctx(tb, ub), new_domain(app_b, host, now))
                .await
                .unwrap(),
            InsertOutcome::Inserted(_)
        ));
        system_exec(
            &pool,
            "update nodes set trashed_at = null, trash_root = null where tenant_id = $1 and id = $2",
            ta,
            app_a,
        )
        .await;
        assert_eq!(store.lookup_active(host).await.unwrap(), None);
        assert!(!store.tls_ask_known(host).await.unwrap());
    }

    /// Kimi review 2 of W-5, finding 4: concurrent adds to one app cannot pass the limit.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_concurrent_adds_keep_the_per_app_limit(pool: sqlx::PgPool) {
        let store = Arc::new(postgres::PgDomainStore::new(pool.clone()));
        let (t, u) = pg_tenant(&pool).await;
        let app = pg_app(&pool, t, u).await;
        let mut tasks = Vec::new();
        for i in 0..(MAX_DOMAINS_PER_APP + 10) {
            let s = store.clone();
            tasks.push(tokio::spawn(async move {
                s.insert(
                    &ctx(t, u),
                    new_domain(app, &format!("c{i}.example.ee"), crate::now()),
                )
                .await
            }));
        }
        let mut inserted = 0;
        for task in tasks {
            if matches!(task.await.unwrap().unwrap(), InsertOutcome::Inserted(_)) {
                inserted += 1;
            }
        }
        assert_eq!(inserted, MAX_DOMAINS_PER_APP);
        assert_eq!(
            store.list_for_app(t, app).await.unwrap().len(),
            MAX_DOMAINS_PER_APP
        );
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
