//! The conformance suite of [`SecretStore`]: the memory store and the Postgres store pass the
//! same cases (the Postgres run needs `DATABASE_URL`).

use super::*;
use crate::ids::UserId;

/// What a case needs from a backend.
#[async_trait]
pub(crate) trait Harness: Send + Sync {
    fn store(&self) -> &dyn SecretStore;
    /// A new tenant and a user of it.
    async fn tenant(&self) -> (TenantId, UserId);
    /// A new web app (its node and `apps` row) in the tenant.
    async fn app(&self, tenant: TenantId, user: UserId) -> NodeId;
    /// The `data` of the app's journal entries of type `app.secret_changed`, oldest first.
    async fn entries(&self, tenant: TenantId, app: NodeId) -> Vec<Value>;
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn generated(name: &str, rotate: Option<i32>) -> Declared {
    Declared {
        name: name.into(),
        kind: SecretKind::Generated,
        generator: Some("random-32-bytes".into()),
        rotate_days: rotate,
        overlap_hours: None,
    }
}

fn value(
    env: Environment,
    version: i32,
    sealed: &[u8],
    previous_until: Option<OffsetDateTime>,
) -> Change {
    Change::Value {
        environment: env,
        sealed: sealed.to_vec(),
        version,
        previous_until,
        rotated: false,
        next_rotation_at: None,
    }
}

fn current<'a>(vs: &'a [SealedValue], name: &str, env: Environment) -> Vec<&'a SealedValue> {
    vs.iter()
        .filter(|v| v.name == name && v.environment == env && v.expires_at.is_none())
        .collect()
}

/// A value write makes the row, stores the sealed bytes as the current value and writes the
/// journal entry; a second value keeps the first as the previous one until the given time, a
/// third drops the oldest; the live version and `set_at` follow; a preview value leaves the
/// row's live state alone.
pub(crate) async fn values_rotate_through_current_and_previous(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    let d = Declared::entered("STRIPE_KEY");
    let row = s
        .write(
            &c,
            app,
            Write {
                declared: d.clone(),
                change: value(Environment::Live, 1, &[1; 40], None),
                event: Some(event_data("STRIPE_KEY", SecretKind::Entered, "entered")),
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(row.kind, SecretKind::Entered);
    assert_eq!(row.version, Some(1));
    assert!(row.set_at.is_some() && row.changed_at.is_some());
    assert_eq!(row.set_by, Some(c.actor));
    let later = crate::now() + time::Duration::days(7);
    let row = s
        .write(
            &c,
            app,
            Write {
                declared: d.clone(),
                change: value(Environment::Live, 2, &[2; 40], Some(later)),
                event: Some(event_data("STRIPE_KEY", SecretKind::Entered, "entered")),
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(row.version, Some(2));
    let vs = s.values(t, app).await.unwrap();
    assert_eq!(vs.len(), 2, "{vs:?}");
    assert_eq!(
        current(&vs, "STRIPE_KEY", Environment::Live)[0].sealed,
        vec![2; 40]
    );
    let prev = vs.iter().find(|v| v.expires_at.is_some()).unwrap();
    assert_eq!(prev.sealed, vec![1; 40]);
    assert_eq!(prev.version, 1);
    // A third value: the oldest goes, the second becomes the previous one.
    s.write(
        &c,
        app,
        Write {
            declared: d.clone(),
            change: value(Environment::Live, 3, &[3; 40], Some(later)),
            event: None,
            also_preview: None,
            if_due: None,
        },
    )
    .await
    .unwrap();
    let vs = s.values(t, app).await.unwrap();
    let mut seen: Vec<(i32, bool)> = vs
        .iter()
        .map(|v| (v.version, v.expires_at.is_none()))
        .collect();
    seen.sort();
    assert_eq!(seen, [(2, false), (3, true)]);
    // Without a time the current value goes at once.
    s.write(
        &c,
        app,
        Write {
            declared: d.clone(),
            change: value(Environment::Live, 4, &[4; 40], None),
            event: None,
            also_preview: None,
            if_due: None,
        },
    )
    .await
    .unwrap();
    let vs = s.values(t, app).await.unwrap();
    assert_eq!(vs.len(), 1);
    assert_eq!(vs[0].version, 4);
    // A preview value of a generated secret leaves the live state of its row alone.
    let g = generated("SESSION_KEY", None);
    let row = s
        .write(
            &c,
            app,
            Write {
                declared: g.clone(),
                change: value(Environment::Preview, 1, &[5; 40], None),
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(row.version, None);
    assert_eq!(row.set_at, None);
    let rows = s.rows(t, app).await.unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["SESSION_KEY", "STRIPE_KEY"]);
    let entries = h.entries(t, app).await;
    assert_eq!(entries.len(), 2, "{entries:?}");
    for e in &entries {
        assert_eq!(e, &event_data("STRIPE_KEY", SecretKind::Entered, "entered"));
    }
}

/// A write whose kind is not the stored one is a conflict and changes nothing; the preview
/// flag is for entered secrets only; a removal deletes every value and keeps the row.
pub(crate) async fn kinds_preview_and_removal(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    let g = generated("SESSION_KEY", Some(30));
    s.write(
        &c,
        app,
        Write {
            declared: g.clone(),
            change: value(Environment::Live, 1, &[7; 40], None),
            event: None,
            also_preview: None,
            if_due: None,
        },
    )
    .await
    .unwrap();
    let e = s
        .write(
            &c,
            app,
            Write {
                declared: Declared::entered("SESSION_KEY"),
                change: value(Environment::Live, 2, &[8; 40], None),
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::Conflict);
    let e = s
        .write(
            &c,
            app,
            Write {
                declared: g.clone(),
                change: Change::Preview(true),
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::Conflict);
    let vs = s.values(t, app).await.unwrap();
    assert_eq!(vs.len(), 1);
    assert_eq!(vs[0].sealed, vec![7; 40]);
    // The preview flag of an entered secret.
    let d = Declared::entered("STRIPE_KEY");
    let row = s
        .write(
            &c,
            app,
            Write {
                declared: d.clone(),
                change: Change::Preview(true),
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    assert!(row.preview);
    assert_eq!(row.version, None, "the flag alone sets no value");
    // A preview value and a live value, then a removal of both.
    s.write(
        &c,
        app,
        Write {
            declared: g.clone(),
            change: value(Environment::Preview, 2, &[9; 40], None),
            event: None,
            also_preview: None,
            if_due: None,
        },
    )
    .await
    .unwrap();
    let before = s.revision(t, app).await.unwrap();
    let row = s
        .write(
            &c,
            app,
            Write {
                declared: g.clone(),
                change: Change::Remove,
                event: Some(event_data("SESSION_KEY", SecretKind::Generated, "removed")),
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(row.version, None);
    assert_eq!(row.set_at, None);
    assert_eq!(row.next_rotation_at, None);
    assert!(row.changed_at.is_some());
    assert!(s.revision(t, app).await.unwrap() > before);
    assert!(
        s.values(t, app)
            .await
            .unwrap()
            .iter()
            .all(|v| v.name != "SESSION_KEY")
    );
    // The row goes too (second review of W-4, B); its counter stays in the app's floor, so a
    // new row of the name never takes an old version again.
    let rows = s.rows(t, app).await.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["STRIPE_KEY"]
    );
    assert_eq!(s.floor(t, app).await.unwrap(), 2);
    let after = s.revision(t, app).await.unwrap();
    for old in [1, 2] {
        let e = s
            .write(
                &c,
                app,
                Write::new(
                    g.clone(),
                    value(Environment::Live, old, &[5; 40], None),
                    None,
                ),
            )
            .await
            .unwrap_err();
        assert_eq!(e.to_api().hint.as_deref(), Some("secret_changed"));
    }
    let row = s
        .write(
            &c,
            app,
            Write::new(g.clone(), value(Environment::Live, 3, &[5; 40], None), None),
        )
        .await
        .unwrap();
    assert_eq!((row.version, row.max_version), (Some(3), 3));
    assert!(s.revision(t, app).await.unwrap() > after);
    // A removal of a row that is gone, and the other changes on it, do nothing.
    let gone = Declared::entered("NEVER_STORED");
    for change in [Change::Remove, Change::Unschedule, Change::Options] {
        s.write(&c, app, Write::new(gone.clone(), change, None))
            .await
            .unwrap();
    }
    assert!(
        s.rows(t, app)
            .await
            .unwrap()
            .iter()
            .all(|r| r.name != "NEVER_STORED")
    );
}

/// Rows, values, changes and due rotations of one tenant are never seen by another, and the
/// purge of an app deletes only its own rows.
pub(crate) async fn tenants_and_apps_stay_apart(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let app_a = h.app(a, ua).await;
    let other_a = h.app(a, ua).await;
    let app_b = h.app(b, ub).await;
    let past = crate::now() - time::Duration::minutes(1);
    for (t, u, app) in [(a, ua, app_a), (a, ua, other_a), (b, ub, app_b)] {
        s.write(
            &ctx(t, u),
            app,
            Write {
                declared: generated("SESSION_KEY", Some(1)),
                change: Change::Value {
                    environment: Environment::Live,
                    sealed: vec![1; 40],
                    version: 1,
                    previous_until: None,
                    rotated: false,
                    next_rotation_at: Some(past),
                },
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    }
    // Another tenant's ID with this app finds nothing.
    assert!(s.rows(b, app_a).await.unwrap().is_empty());
    assert!(s.values(b, app_a).await.unwrap().is_empty());
    assert_eq!(s.revision(b, app_a).await.unwrap(), 0);
    assert_eq!(s.values_revision(b, app_a).await.unwrap(), (0, 0));
    let due = s.due(crate::now(), 100).await.unwrap();
    for app in [(a, app_a), (a, other_a), (b, app_b)] {
        assert!(
            due.iter()
                .any(|(t, n, name, _)| (*t, *n) == app && name == "SESSION_KEY"),
            "{due:?}"
        );
    }
    assert!(
        s.due(past - time::Duration::minutes(1), 100)
            .await
            .unwrap()
            .iter()
            .all(|(_, n, _, _)| ![app_a, other_a, app_b].contains(n))
    );
    // A write under another tenant's context cannot reach the app (it does not exist there).
    let e = s
        .write(
            &ctx(b, ub),
            app_a,
            Write {
                declared: Declared::entered("STRIPE_KEY"),
                change: value(Environment::Live, 1, &[2; 40], None),
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await;
    if e.is_ok() {
        // The memory store has no app rows: the row lands in tenant B only.
        assert!(
            s.rows(a, app_a)
                .await
                .unwrap()
                .iter()
                .all(|r| r.name != "STRIPE_KEY")
        );
    }
    s.delete_app(a, app_a).await.unwrap();
    assert!(s.rows(a, app_a).await.unwrap().is_empty());
    assert!(s.values(a, app_a).await.unwrap().is_empty());
    assert_eq!(s.rows(a, other_a).await.unwrap().len(), 1);
    assert_eq!(s.rows(b, app_b).await.unwrap().len(), 1);
}

/// A value sealed for a version that another write took is refused and changes nothing; a
/// claim of a rotation slot that moved is refused; the preview flag goes with a value in one
/// write, with both entries.
pub(crate) async fn versions_claims_and_combined_writes(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    let g = generated("SESSION_KEY", Some(30));
    let due = crate::now() - time::Duration::minutes(5);
    s.write(
        &c,
        app,
        Write::new(
            g.clone(),
            Change::Value {
                environment: Environment::Live,
                sealed: vec![1; 40],
                version: 1,
                previous_until: None,
                rotated: false,
                next_rotation_at: Some(due),
            },
            None,
        ),
    )
    .await
    .unwrap();
    // A stale version (another write took 2 first is simulated by asking for 1 again).
    let e = s
        .write(
            &c,
            app,
            Write::new(g.clone(), value(Environment::Live, 1, &[2; 40], None), None),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("secret_changed"));
    let e = s
        .write(
            &c,
            app,
            Write::new(g.clone(), value(Environment::Live, 5, &[2; 40], None), None),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("secret_changed"));
    let vs = s.values(t, app).await.unwrap();
    assert_eq!(vs.len(), 1);
    assert_eq!(vs[0].sealed, vec![1; 40]);
    // The claim of the due slot: the first wins, a second with the same slot is refused.
    let at = s.rows(t, app).await.unwrap()[0].next_rotation_at.unwrap();
    let mut w = Write::new(
        g.clone(),
        Change::Value {
            environment: Environment::Live,
            sealed: vec![3; 40],
            version: 2,
            previous_until: Some(crate::now() + time::Duration::days(7)),
            rotated: true,
            next_rotation_at: Some(crate::now() + time::Duration::days(30)),
        },
        None,
    );
    w.if_due = Some(at);
    let row = s.write(&c, app, w.clone()).await.unwrap();
    assert!(row.rotated_at.is_some());
    if let Change::Value { version, .. } = &mut w.change {
        *version = 3;
    }
    let e = s.write(&c, app, w).await.unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("rotation_taken"));
    assert_eq!(s.values(t, app).await.unwrap().len(), 2);
    // Unschedule stops the rotation and keeps the values.
    let mut w = Write::new(
        Declared {
            rotate_days: None,
            ..g.clone()
        },
        Change::Unschedule,
        None,
    );
    w.if_due = s.rows(t, app).await.unwrap()[0].next_rotation_at;
    let row = s.write(&c, app, w).await.unwrap();
    assert_eq!(row.next_rotation_at, None);
    assert_eq!(s.values(t, app).await.unwrap().len(), 2);
    // A value and the preview flag in one write, two entries.
    let d = Declared::entered("STRIPE_KEY");
    let mut w = Write::new(
        d.clone(),
        value(Environment::Live, 1, &[4; 40], None),
        Some(event_data("STRIPE_KEY", SecretKind::Entered, "entered")),
    );
    let pdata = preview_event("STRIPE_KEY", true);
    w.also_preview = Some(true);
    let rev = s.revision(t, app).await.unwrap();
    let row = s.write(&c, app, w).await.unwrap();
    assert!(s.revision(t, app).await.unwrap() > rev);
    assert!(row.preview && row.version == Some(1));
    let entries = h.entries(t, app).await;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1], pdata);
    // The flag on a generated secret is refused, also combined, and changes nothing.
    let mut w = Write::new(g.clone(), value(Environment::Live, 3, &[5; 40], None), None);
    w.also_preview = Some(true);
    assert!(s.write(&c, app, w).await.is_err());
    // The same flag again with a new value: one entry (the value's), no flag entry.
    let mut w = Write::new(
        d.clone(),
        value(
            Environment::Live,
            2,
            &[6; 40],
            Some(crate::now() + time::Duration::days(7)),
        ),
        Some(event_data("STRIPE_KEY", SecretKind::Entered, "entered")),
    );
    w.also_preview = Some(true);
    s.write(&c, app, w).await.unwrap();
    assert_eq!(h.entries(t, app).await.len(), 3);
    // A preview value of a generated secret declared without `rotate` keeps the live schedule
    // (Kimi re-check of W-4, new finding 1).
    let r = generated("ROT_KEY", Some(30));
    let soon = crate::now() + time::Duration::days(30);
    s.write(
        &c,
        app,
        Write::new(
            r.clone(),
            Change::Value {
                environment: Environment::Live,
                sealed: vec![7; 40],
                version: 1,
                previous_until: None,
                rotated: false,
                next_rotation_at: Some(soon),
            },
            None,
        ),
    )
    .await
    .unwrap();
    let no_rotate = Declared {
        rotate_days: None,
        ..r.clone()
    };
    let row = s
        .write(
            &c,
            app,
            Write::new(
                no_rotate,
                value(Environment::Preview, 2, &[8; 40], None),
                None,
            ),
        )
        .await
        .unwrap();
    assert!(
        row.next_rotation_at.is_some(),
        "a preview write cleared the live schedule"
    );
    assert_eq!(row.rotate_days, Some(30));
    // A preview value changes no revision (no running instance holds a new value), but the
    // redaction must learn of it.
    let rev = s.revision(t, app).await.unwrap();
    let both = s.values_revision(t, app).await.unwrap();
    assert_eq!(both.0, rev);
    s.write(
        &c,
        app,
        Write::new(
            r,
            value(Environment::Preview, 3, &[9; 40], Some(soon)),
            None,
        ),
    )
    .await
    .unwrap();
    assert_eq!(s.revision(t, app).await.unwrap(), rev);
    assert_ne!(s.values_revision(t, app).await.unwrap(), both);
    assert_eq!(
        s.values(t, app)
            .await
            .unwrap()
            .iter()
            .filter(|v| v.name == "SESSION_KEY")
            .count(),
        2
    );
}

/// Review of W-4: a row without any value takes the declared kind and keeps its version
/// counter (finding 2); `Options` schedules from the last generation (finding 3); `Postpone`
/// moves a claimed schedule and compares no kind (finding 4); the first live value of an entered
/// secret takes one of the app's places (finding 5).
pub(crate) async fn empty_rows_options_postpone_and_places(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    // A generated row with a preview value only: an entered write is still a conflict.
    s.write(
        &c,
        app,
        Write::new(
            generated("STRIPE_KEY", None),
            value(Environment::Preview, 1, &[3; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    let e = s
        .write(
            &c,
            app,
            Write::new(
                Declared::entered("STRIPE_KEY"),
                value(Environment::Live, 2, &[4; 40], None),
                None,
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("deleteAppSecret"));
    s.write(
        &c,
        app,
        Write::new(generated("STRIPE_KEY", None), Change::Remove, None),
    )
    .await
    .unwrap();
    // The row is gone (second review of W-4, B); a new row of the name is entered and its
    // versions go on from the app's floor.
    let e = s
        .write(
            &c,
            app,
            Write::new(
                Declared::entered("STRIPE_KEY"),
                value(Environment::Live, 1, &[4; 40], None),
                None,
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("secret_changed"));
    let row = s
        .write(
            &c,
            app,
            Write::new(
                Declared::entered("STRIPE_KEY"),
                value(Environment::Live, 2, &[4; 40], None),
                None,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (row.kind, row.version, row.max_version, row.generator),
        (SecretKind::Entered, Some(2), 2, None)
    );
    assert_eq!(s.rows(t, app).await.unwrap()[0].kind, SecretKind::Entered);
    // A stored row without any value takes the declared kind of its next write (review of
    // W-4, finding 2), keeping its counter (from the floor of 1 that STRIPE_KEY's first row
    // left).
    s.write(
        &c,
        app,
        Write::new(Declared::entered("FLAGGED"), Change::Preview(true), None),
    )
    .await
    .unwrap();
    let row = s
        .write(
            &c,
            app,
            Write::new(
                generated("FLAGGED", None),
                value(Environment::Preview, 2, &[6; 40], None),
                None,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (row.kind, row.preview, row.max_version),
        (SecretKind::Generated, false, 2)
    );
    s.write(
        &c,
        app,
        Write::new(generated("FLAGGED", None), Change::Remove, None),
    )
    .await
    .unwrap();

    // The rest runs on an app without deleted rows, so its new names start at version 1;
    // STRIPE_KEY holds an entered place there too.
    let app = h.app(t, u).await;
    s.write(
        &c,
        app,
        Write::new(
            Declared::entered("STRIPE_KEY"),
            value(Environment::Live, 1, &[4; 40], None),
            None,
        ),
    )
    .await
    .unwrap();

    // Options on a generated value.
    s.write(
        &c,
        app,
        Write::new(
            generated("TOKEN", None),
            value(Environment::Live, 1, &[5; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    let row = s
        .write(
            &c,
            app,
            Write::new(generated("TOKEN", Some(30)), Change::Options, None),
        )
        .await
        .unwrap();
    let base = row.set_at.unwrap();
    assert_eq!(row.rotate_days, Some(30));
    assert_eq!(row.next_rotation_at, Some(base + time::Duration::days(30)));
    assert_eq!(row.version, Some(1));
    let stored = s
        .rows(t, app)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "TOKEN")
        .unwrap();
    assert_eq!(stored.next_rotation_at, row.next_rotation_at);
    let again = s
        .write(
            &c,
            app,
            Write::new(generated("TOKEN", Some(30)), Change::Options, None),
        )
        .await
        .unwrap();
    assert_eq!(again.next_rotation_at, row.next_rotation_at);
    let shorter = s
        .write(
            &c,
            app,
            Write::new(generated("TOKEN", Some(7)), Change::Options, None),
        )
        .await
        .unwrap();
    assert_eq!(
        shorter.next_rotation_at,
        Some(base + time::Duration::days(7))
    );
    // Postpone: only the claimed slot, any declared kind.
    let at = shorter.next_rotation_at.unwrap();
    let later = at + time::Duration::hours(1);
    let mut w = Write::new(Declared::entered("TOKEN"), Change::Postpone(later), None);
    w.if_due = Some(at - time::Duration::seconds(1));
    let e = s.write(&c, app, w.clone()).await.unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("rotation_taken"));
    w.if_due = Some(at);
    let row = s.write(&c, app, w).await.unwrap();
    assert_eq!(
        (row.kind, row.next_rotation_at, row.version),
        (SecretKind::Generated, Some(later), Some(1))
    );
    let none = s
        .write(
            &c,
            app,
            Write::new(generated("TOKEN", None), Change::Options, None),
        )
        .await
        .unwrap();
    // A removed `rotate` keeps the schedule; the sweeper stops it when due (Kimi re-check r1,
    // round 5).
    assert_eq!(
        (none.rotate_days, none.next_rotation_at),
        (None, Some(later))
    );

    // Places: STRIPE_KEY holds one; fill the rest.
    for i in 1..MAX_ENTERED_VALUES {
        s.write(
            &c,
            app,
            Write::new(
                Declared::entered(&format!("KEY_{i}")),
                value(Environment::Live, 1, &[6; 40], None),
                None,
            ),
        )
        .await
        .unwrap();
    }
    let e = s
        .write(
            &c,
            app,
            Write::new(
                Declared::entered("ONE_MORE"),
                value(Environment::Live, 1, &[6; 40], None),
                None,
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::QuotaExceeded);
    assert!(
        s.rows(t, app)
            .await
            .unwrap()
            .iter()
            .all(|r| r.name != "ONE_MORE"),
        "a refused write leaves no row"
    );
    // A new value of a secret that has one, and a generated value, take no place.
    s.write(
        &c,
        app,
        Write::new(
            Declared::entered("KEY_1"),
            value(Environment::Live, 2, &[7; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    s.write(
        &c,
        app,
        Write::new(
            generated("MORE_TOKEN", None),
            value(Environment::Live, 1, &[7; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    s.write(
        &c,
        app,
        Write::new(Declared::entered("KEY_2"), Change::Remove, None),
    )
    .await
    .unwrap();
    // A new name starts above the floor that KEY_2 left.
    assert_eq!(s.floor(t, app).await.unwrap(), 1);
    s.write(
        &c,
        app,
        Write::new(
            Declared::entered("ONE_MORE"),
            value(Environment::Live, 2, &[6; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
}

/// An app keeps at most `MAX_SECRET_NAMES` rows, with or without a value (second review of
/// W-4, B): a new name past it is refused by a preview flag and by a generated preview value
/// alike and leaves no row; a stored name stays usable; a removal frees a place.
pub(crate) async fn secret_names_have_a_limit_per_app(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let app = h.app(t, u).await;
    let c = ctx(t, u);
    for i in 0..MAX_SECRET_NAMES {
        // Half are value-less rows of a preview flag, half generated names of a preview.
        let w = if i % 2 == 0 {
            Write::new(
                Declared::entered(&format!("FLAG_{i}")),
                Change::Preview(true),
                None,
            )
        } else {
            Write::new(
                generated(&format!("TOKEN_{i}"), None),
                value(Environment::Preview, 1, &[1; 40], None),
                None,
            )
        };
        s.write(&c, app, w).await.unwrap();
    }
    let refused = [
        Write::new(Declared::entered("ONE_MORE"), Change::Preview(true), None),
        Write::new(
            generated("ONE_MORE", None),
            value(Environment::Preview, 1, &[1; 40], None),
            None,
        ),
        Write::new(
            Declared::entered("ONE_MORE"),
            value(Environment::Live, 1, &[1; 40], None),
            None,
        ),
    ];
    for w in refused {
        let e = s.write(&c, app, w).await.unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::QuotaExceeded);
    }
    let rows = s.rows(t, app).await.unwrap();
    assert_eq!(rows.len(), MAX_SECRET_NAMES);
    assert!(
        rows.iter().all(|r| r.name != "ONE_MORE"),
        "a refused write leaves no row"
    );
    // A stored name stays usable at the limit.
    s.write(
        &c,
        app,
        Write::new(
            generated("TOKEN_1", None),
            value(Environment::Preview, 2, &[2; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    s.write(
        &c,
        app,
        Write::new(Declared::entered("FLAG_0"), Change::Preview(false), None),
    )
    .await
    .unwrap();
    // A removal frees a place, of a value-less row too.
    s.write(
        &c,
        app,
        Write::new(Declared::entered("FLAG_0"), Change::Remove, None),
    )
    .await
    .unwrap();
    s.write(
        &c,
        app,
        Write::new(Declared::entered("ONE_MORE"), Change::Preview(true), None),
    )
    .await
    .unwrap();
    // Another app has its own places.
    let other = h.app(t, u).await;
    s.write(
        &c,
        other,
        Write::new(Declared::entered("FLAG_0"), Change::Preview(true), None),
    )
    .await
    .unwrap();
    // A prune (Kimi re-check r1, finding 3) leaves a row with a live value alone, and drops a
    // row without one (its preview values too), raising the app's revision; its counter goes
    // into the floor.
    s.write(
        &c,
        other,
        Write::new(
            Declared::entered("LIVE_KEY"),
            value(Environment::Live, 1, &[3; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    s.write(
        &c,
        other,
        Write::new(
            generated("OLD_TOKEN", None),
            value(Environment::Preview, 1, &[3; 40], None),
            None,
        ),
    )
    .await
    .unwrap();
    let revision = s.revision(t, other).await.unwrap();
    for w in [
        Write::new(Declared::entered("LIVE_KEY"), Change::Prune, None),
        Write::new(generated("OLD_TOKEN", None), Change::Prune, None),
        Write::new(Declared::entered("NEVER_STORED"), Change::Prune, None),
    ] {
        s.write(&c, other, w).await.unwrap();
    }
    let names: Vec<String> = s
        .rows(t, other)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, ["FLAG_0", "LIVE_KEY"]);
    assert!(
        s.values(t, other)
            .await
            .unwrap()
            .iter()
            .all(|v| v.name == "LIVE_KEY")
    );
    assert!(s.revision(t, other).await.unwrap() > revision);
    assert_eq!(s.floor(t, other).await.unwrap(), 1);
}

pub(crate) async fn run_all(h: &dyn Harness) {
    values_rotate_through_current_and_previous(h).await;
    versions_claims_and_combined_writes(h).await;
    kinds_preview_and_removal(h).await;
    tenants_and_apps_stay_apart(h).await;
    empty_rows_options_postpone_and_places(h).await;
    secret_names_have_a_limit_per_app(h).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::roles::conformance::tests::{pg_app, pg_tenant};
    use crate::journal::memory::MemoryJournal;
    use crate::journal::{EventType, Journal};

    struct Mem {
        store: memory::MemorySecretStore,
        journal: Arc<MemoryJournal>,
    }

    #[async_trait]
    impl Harness for Mem {
        fn store(&self) -> &dyn SecretStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            (TenantId::new(), UserId::new())
        }
        async fn app(&self, _: TenantId, _: UserId) -> NodeId {
            NodeId::new()
        }
        async fn entries(&self, tenant: TenantId, app: NodeId) -> Vec<Value> {
            let c = ctx(tenant, UserId::new());
            let mut e = self
                .journal
                .node_entries(&c, app, i64::MAX, &[EventType::AppSecretChanged], 100)
                .await
                .unwrap();
            e.reverse();
            e.into_iter().map(|e| e.data).collect()
        }
    }

    #[tokio::test]
    async fn memory_store_conforms() {
        let journal = Arc::new(MemoryJournal::default());
        run_all(&Mem {
            store: memory::MemorySecretStore::new(Some(journal.clone())),
            journal,
        })
        .await;
    }

    struct Pg {
        pool: sqlx::PgPool,
        store: postgres::PgSecretStore,
    }

    #[async_trait]
    impl Harness for Pg {
        fn store(&self) -> &dyn SecretStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            pg_tenant(&self.pool).await
        }
        async fn app(&self, t: TenantId, u: UserId) -> NodeId {
            pg_app(&self.pool, t, u).await
        }
        async fn entries(&self, tenant: TenantId, app: NodeId) -> Vec<Value> {
            let mut tx = self.pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query_scalar(
                "select data from journal where tenant_id = $1 and node_id = $2 \
                 and type = 'app.secret_changed' order by seq",
            )
            .bind(tenant)
            .bind(app)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
        }
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_conforms(pool: sqlx::PgPool) {
        let h = Pg {
            store: postgres::PgSecretStore::new(pool.clone()),
            pool,
        };
        run_all(&h).await;
    }

    /// Kimi re-check r1 of W-4, finding 1: a row made while a removal of the same name is open
    /// waits for it, and then starts its counter at the floor that the removal wrote (its
    /// insert read the floor before), so the removed version is never used again.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_row_made_during_a_removal_starts_above_it(pool: sqlx::PgPool) {
        let store = postgres::PgSecretStore::new(pool.clone());
        let (t, u) = pg_tenant(&pool).await;
        let app = pg_app(&pool, t, u).await;
        let c = ctx(t, u);
        let d = Declared::entered("STRIPE_KEY");
        store
            .write(
                &c,
                app,
                Write::new(d.clone(), value(Environment::Live, 1, &[2; 40], None), None),
            )
            .await
            .unwrap();
        // The statements of a removal (Change::Remove), held open.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        for stmt in [
            "delete from app_secret_values where tenant_id = $1 and app_node_id = $2",
            "delete from app_secrets where tenant_id = $1 and app_node_id = $2",
            "insert into app_secret_floors (tenant_id, app_node_id, max_version, revision) \
             values ($1, $2, 1, 2)",
        ] {
            sqlx::query(stmt)
                .bind(t)
                .bind(app)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let (s2, c2, d2) = (store.clone(), c.clone(), d.clone());
        let made = tokio::spawn(async move {
            s2.write(&c2, app, Write::new(d2, Change::Preview(true), None))
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!made.is_finished(), "the new row waits for the removal");
        tx.commit().await.unwrap();
        let row = made.await.unwrap().unwrap();
        assert_eq!(row.max_version, 1);
        assert_eq!(store.rows(t, app).await.unwrap()[0].max_version, 1);
        // The next value takes version 2; version 1 is refused.
        let e = store
            .write(
                &c,
                app,
                Write::new(d.clone(), value(Environment::Live, 1, &[3; 40], None), None),
            )
            .await
            .unwrap_err();
        assert_eq!(e.to_api().hint.as_deref(), Some("secret_changed"));
        store
            .write(
                &c,
                app,
                Write::new(d, value(Environment::Live, 2, &[3; 40], None), None),
            )
            .await
            .unwrap();
    }

    /// The table never holds a value in plain text: what the store writes is what it was given
    /// (the sealed bytes), and a write to an app of another tenant fails as a missing app.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_refuses_another_tenants_app(pool: sqlx::PgPool) {
        let store = postgres::PgSecretStore::new(pool.clone());
        let (a, ua) = pg_tenant(&pool).await;
        let (b, ub) = pg_tenant(&pool).await;
        let app = pg_app(&pool, a, ua).await;
        let e = store
            .write(
                &ctx(b, ub),
                app,
                Write {
                    declared: Declared::entered("STRIPE_KEY"),
                    change: value(Environment::Live, 1, &[2; 40], None),
                    event: None,
                    also_preview: None,
                    if_due: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::NotFound);
        assert!(store.rows(a, app).await.unwrap().is_empty());
    }
}
