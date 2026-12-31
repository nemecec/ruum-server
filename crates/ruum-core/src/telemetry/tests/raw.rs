//! O-3b privacy cases. The same record and hold cases run on memory, on
//! PostgreSQL keys, and in the existing dev-stack LGTM privacy suite.
use super::*;
use crate::apps::settings::AppSettings;
use crate::apps::store::conformance::tests::{pg_app_node, pg_tenant};
use crate::apps::store::{AppStore, NewApp, memory::MemoryAppStore, postgres::PgAppStore};
use crate::identity::app_sign_in::pairwise;
use crate::identity::tests::{Area, ctx};
use crate::ids::UserId;
use crate::privacy::keys::PgTenantKeyStore;
use crate::telemetry::raw_copy::{RawCopies, RecordId, Visit};
use crate::tenants::MemberRole;
use sqlx::PgPool;
use time::Duration;

struct Fixture {
    pool: Option<PgPool>,
    apps: Arc<dyn AppStore>,
    copies: Arc<RawCopies>,
    ingest: PipelineIngest,
    store: Arc<dyn TelemetryStore>,
}

impl Fixture {
    fn new(store: Arc<dyn TelemetryStore>, pool: Option<PgPool>) -> Self {
        let keys = match &pool {
            Some(p) => TenantKeys::new(
                Arc::new(PgTenantKeyStore::new(p.clone())),
                Arc::new(LocalKekWrapper::from_bytes(&[7; 32])),
            ),
            None => tenant_keys(),
        };
        let apps: Arc<dyn AppStore> = match &pool {
            Some(p) => Arc::new(PgAppStore::new(p.clone())),
            None => Arc::new(MemoryAppStore::new(None)),
        };
        let days: Arc<dyn raw_copy::DayKeys> = match &pool {
            Some(p) => Arc::new(raw_copy::PgDayKeys(p.clone())),
            None => {
                let d = Arc::new(raw_copy::MemoryDayKeys::default());
                let hook = d.clone();
                apps.set_raw_retention_hook(Arc::new(move |t, a, days| hook.set_days(t, a, days)));
                d
            }
        };
        let copies =
            Arc::new(RawCopies::new(days, keys.clone(), store.clone()).with_apps(apps.clone()));
        let mut ingest = PipelineIngest::new(
            store.clone(),
            Arc::new(MemoryFieldClasses::new()),
            Arc::new(MemorySecretSource::new()),
            keys,
            Arc::new(MemoryUsageSink::default()),
        );
        ingest.visit_keys = Some((copies.clone(), apps.clone()));
        Self {
            pool,
            apps,
            copies,
            ingest,
            store,
        }
    }

    async fn app(&self, tenant: TenantId, owner: UserId, days: u32) -> SourceIdentity {
        let app = match &self.pool {
            Some(p) => pg_app_node(p, tenant, owner).await,
            None => NodeId::new(),
        };
        let row = NewApp {
            node_id: app,
            slug: format!("app-{}", app.0.simple()),
            settings: AppSettings {
                raw_copy_days: days,
                ..Default::default()
            },
        };
        self.apps
            .insert_app(&ctx(tenant, owner), row)
            .await
            .unwrap()
            .unwrap();
        SourceIdentity {
            tenant,
            app,
            ..identity()
        }
    }

    async fn subject(&self, source: &SourceIdentity, user: UserId) -> String {
        let root = self.copies.keys.tenant_key(source.tenant).await.unwrap();
        pairwise(root.as_bytes(), source.app, user.0)
    }

    async fn put(&self, source: &SourceIdentity, subject: &str, visit: Uuid) -> Vec<RecordId> {
        let visit = Visit::new(*source, subject, visit).unwrap();
        let batch = Batch {
            logs: vec![text_log("sample")],
            ..Default::default()
        };
        self.ingest
            .ingest_visit(source, &visit, batch)
            .await
            .unwrap()
            .1
    }

    async fn can_read(&self, source: &SourceIdentity, subject: &str, records: &[RecordId]) -> bool {
        self.copies
            .reveal_into_issue(
                source.tenant,
                source.app,
                subject,
                records,
                &["text".into()],
            )
            .await
            .is_ok()
    }
}

pub(super) async fn record_cases(store: Arc<dyn TelemetryStore>, pool: Option<PgPool>) {
    let (t, u) = match &pool {
        Some(p) => pg_tenant(p).await,
        None => (TenantId::new(), UserId::new()),
    };
    let mut f = Fixture::new(store, pool);
    let src = f.app(t, u, 1).await;
    let a = src.app;
    let subject = f.subject(&src, u).await;
    let vid = Uuid::now_v7();
    let visit = Visit::new(src, &subject, vid).unwrap();
    let report = raw_copy::ReportVisit {
        visit: vid,
        report: Uuid::now_v7(),
        filed_at: crate::now(),
    };
    let classes = Arc::new(MemoryFieldClasses::new());
    for kind in [FieldKind::LogField, FieldKind::SpanAttribute] {
        classes.set(
            t,
            a,
            kind,
            "restricted",
            FieldClassEntry::confirmed(FieldClass::Secret),
        );
        classes.set(
            t,
            a,
            kind,
            "password",
            FieldClassEntry::confirmed(FieldClass::Normal),
        );
    }
    f.ingest.classes = classes;
    let secrets = Arc::new(MemorySecretSource::new());
    let marker = conformance::fixture_secrets().remove(0);
    secrets.set(t, a, vec![SecretValue::new(marker.clone())]);
    f.ingest.secrets = secrets;
    let attrs = vec![
        Attribute::new("contact", "visitor@example.test"),
        Attribute::new("restricted", "restricted value"),
        Attribute::new("password", "deny-listed value"),
        Attribute::new("matched", marker),
        Attribute::new("second", "x".repeat(4096)),
        Attribute::new(raw_copy::RAW, "forged-envelope"),
    ];
    let mut batch = conformance::batch_with(Signal::Traces, attrs.clone());
    batch.logs.push(LogRecord {
        time: crate::now(),
        severity: Severity::Info,
        body: LogBody::Text("sample".into()),
        attributes: attrs,
    });
    let (_, ids) = f
        .ingest
        .ingest_visit(&src, &visit, batch.clone())
        .await
        .unwrap();
    assert_eq!(ids.len(), 2);
    // Collector ingestion and Tempo indexing can lag a successful OTLP write.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let ordinary = loop {
        let page = f.store.read(t, &TelemetryFilter::app(a)).await.unwrap();
        if !page.logs.is_empty() && !page.spans.is_empty() {
            break page;
        }
        assert!(
            std::time::Instant::now() < until,
            "visit records did not reach both stores"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    };
    let serialized = serde_json::to_string(&ordinary).unwrap();
    assert!(!serialized.contains(raw_copy::RAW) && !serialized.contains(raw_copy::RECORD));
    for attrs in [&ordinary.logs[0].attributes, &ordinary.spans[0].attributes] {
        assert!(attr(attrs, "contact").unwrap().as_pseudonym().is_some());
        assert!(attr(attrs, "restricted").unwrap().is_hidden_secret());
        assert!(attr(attrs, "password").unwrap().is_hidden_secret());
        assert!(attr(attrs, "matched").unwrap().is_hidden_secret());
    }
    for id in &ids {
        let payload = f.store.raw_record(t, a, id).await.unwrap().unwrap();
        assert!(!payload.contains("visitor@example.test") && !payload.contains("forged-envelope"));
        assert!(!serialized.contains(&payload));
        // Card PRIV-2: the source decides the key of a revealed value's stand-in.
        let source = f.store.raw_record_source(t, a, id).await.unwrap();
        assert_eq!(source, Some(src));
    }
    let chosen = ["attributes[0].contact".into()];
    let revealed = f
        .copies
        .reveal_into_issue(t, a, &subject, &ids[..1], &chosen)
        .await
        .unwrap();
    assert_eq!(revealed.len(), 1);
    assert_eq!(revealed[&ids[0].id].len(), 1);
    assert_eq!(
        revealed[&ids[0].id][&chosen[0]].as_str(),
        Some("visitor@example.test")
    );
    for id in &ids {
        for field in [
            "attributes[1].restricted",
            "attributes[2].password",
            "attributes[3].matched",
        ] {
            assert!(
                f.copies
                    .reveal_into_issue(t, a, &subject, std::slice::from_ref(id), &[field.into()])
                    .await
                    .is_err()
            );
        }
    }
    let long_field = ["attributes[4].second".to_owned()];
    let value = f
        .copies
        .reveal_into_issue(t, a, &subject, &ids[1..], &long_field)
        .await
        .unwrap();
    assert!(
        value[&ids[1].id][&long_field[0]]
            .as_str()
            .is_some_and(|s| s.len() == 4096)
    );
    let stranger = f.subject(&src, UserId::new()).await;
    assert!(
        f.copies
            .reveal_into_issue(t, a, &stranger, &ids, &chosen)
            .await
            .is_err()
    );
    // The records of a visit (`read_visit_logs`): each with the ID of its own raw copy, also when
    // two have the same time, without the private attributes, and only by the attributes of the
    // visit and the trace: text that names them makes no record one of the visit.
    {
        let same_time = crate::now();
        let rec_id = Uuid::now_v7();
        let trace_id = format!("{:032x}", Uuid::now_v7().as_u128());
        let visit_hash = format!("v_{}", Uuid::now_v7().simple());
        let base_attrs = || {
            vec![
                StoredAttribute::text(ATTR_TENANT, t.0.hyphenated().to_string()),
                StoredAttribute::text(ATTR_APP, a.as_uuid().hyphenated().to_string()),
                StoredAttribute::text(ATTR_DEPLOYMENT, src.deployment.hyphenated().to_string()),
                StoredAttribute::text(ATTR_ENVIRONMENT, src.environment.as_str()),
            ]
        };
        let mut no_raw_attrs = base_attrs();
        no_raw_attrs.push(StoredAttribute::text(ATTR_SOURCE, "browser"));
        no_raw_attrs.push(StoredAttribute::text(ATTR_VISIT, visit_hash.as_str()));
        no_raw_attrs.push(StoredAttribute::text(ATTR_USER, subject.as_str()));
        let mut with_raw_attrs = no_raw_attrs.clone();
        with_raw_attrs.push(StoredAttribute::text(raw_copy::RECORD, rec_id.to_string()));
        with_raw_attrs.push(StoredAttribute::text(raw_copy::RAW, "visit-raw-envelope"));
        let mut backend_attrs = base_attrs();
        backend_attrs.push(StoredAttribute::text(LOG_TRACE_ID, trace_id.as_str()));
        // A record of another visit and trace whose text, field and attribute name this one's.
        let as_stored = format!(
            r#"{trace_id} {visit_hash} "k":"trace_id","v":{{"s":"{trace_id}"}} "k":"ruum.visit","v":{{"s":"{visit_hash}"}}"#
        );
        let mut other_browser = base_attrs();
        other_browser.push(StoredAttribute::text(ATTR_SOURCE, "browser"));
        other_browser.push(StoredAttribute::text(ATTR_VISIT, "v_other"));
        other_browser.push(StoredAttribute::text(LOG_TRACE_ID, trace_id.as_str()));
        other_browser.push(StoredAttribute::text("note", as_stored.as_str()));
        let mut other_backend = base_attrs();
        other_backend.push(StoredAttribute::text(LOG_TRACE_ID, "f".repeat(32)));
        other_backend.push(StoredAttribute::text("note", as_stored.as_str()));
        let other = |attributes: Vec<StoredAttribute>| StoredLog {
            source: src,
            time: same_time,
            severity: Severity::Info,
            template: Some("of another visit".into()),
            text: Some(as_stored.clone()),
            fields: vec![StoredAttribute::text(LOG_TRACE_ID, trace_id.as_str())],
            attributes,
        };
        f.store
            .write(
                &src,
                ClassifiedBatch {
                    logs: vec![
                        other(other_browser),
                        other(other_backend),
                        StoredLog {
                            source: src,
                            time: same_time,
                            severity: Severity::Info,
                            template: Some("plain breadcrumb".into()),
                            text: None,
                            fields: vec![],
                            attributes: no_raw_attrs,
                        },
                        StoredLog {
                            source: src,
                            time: same_time,
                            severity: Severity::Error,
                            template: Some("error with raw copy".into()),
                            text: None,
                            fields: vec![],
                            attributes: with_raw_attrs,
                        },
                        StoredLog {
                            source: src,
                            time: same_time + Duration::milliseconds(1),
                            severity: Severity::Error,
                            template: Some("backend trace log".into()),
                            text: None,
                            fields: vec![],
                            attributes: backend_attrs,
                        },
                    ],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let vq = VisitLogsQuery {
            app: a,
            environment: src.environment,
            from: same_time - Duration::minutes(5),
            to: same_time + Duration::minutes(5),
            visit: visit_hash,
            trace_ids: vec![trace_id],
            limit: 50,
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(90);
        let visit_logs = loop {
            let got = f.store.read_visit_logs(t, &vq).await.unwrap();
            if got.logs.len() >= 3 {
                assert!(got.complete);
                break got.logs;
            }
            assert!(
                std::time::Instant::now() < until,
                "visit logs did not reach store"
            );
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        };
        assert_eq!(visit_logs.len(), 3, "{visit_logs:?}");
        let newest = VisitLogsQuery { limit: 1, ..vq };
        let newest = f.store.read_visit_logs(t, &newest).await.unwrap();
        assert!(!newest.complete, "the visit has more than one record");
        assert_eq!(
            newest.logs[0].log.template.as_deref(),
            Some("backend trace log")
        );
        let plain = visit_logs
            .iter()
            .find(|v| v.log.template.as_deref() == Some("plain breadcrumb"))
            .expect("plain breadcrumb");
        let with_raw = visit_logs
            .iter()
            .find(|v| v.log.template.as_deref() == Some("error with raw copy"))
            .expect("error with raw copy");
        let backend = visit_logs
            .iter()
            .find(|v| v.log.template.as_deref() == Some("backend trace log"))
            .expect("backend trace log");
        assert_eq!(plain.raw_record_id, None);
        assert_eq!(with_raw.raw_record_id, Some(rec_id));
        assert_eq!(backend.raw_record_id, None);
        let shown =
            serde_json::to_string(&visit_logs.iter().map(|v| &v.log).collect::<Vec<_>>()).unwrap();
        assert!(!shown.contains(raw_copy::RAW), "{shown}");
        assert!(!shown.contains(raw_copy::RECORD), "{shown}");
        assert!(!shown.contains(&rec_id.to_string()), "{shown}");
        assert!(!shown.contains("visit-raw-envelope"), "{shown}");
    }
    // Card X-2: the issue border (`telemetry/issue_reveal.rs`) asks each record only for the
    // fields it carries, gives the pseudonym that the stored record shows, and says "gone" for
    // another subject.
    {
        use crate::issues::reports::{RawCopy, ReportRawCopy};
        let border = ReportRawCopy {
            tenant: t,
            app: a,
            subject: subject.clone(),
            visit: report,
            records: ids.clone(),
            generation: 0,
        };
        assert!(RawCopy::exists(f.copies.as_ref(), &border).await.unwrap());
        let asked = [chosen[0].clone(), "attributes[9].absent".to_owned()];
        let opened = RawCopy::reveal(f.copies.as_ref(), &border, &asked)
            .await
            .unwrap();
        assert_eq!(opened.keys().collect::<Vec<_>>(), vec![&chosen[0]]);
        let shown = attr(&ordinary.logs[0].attributes, "contact")
            .unwrap()
            .as_pseudonym()
            .unwrap()
            .id()
            .to_owned();
        for e in &opened[&chosen[0]] {
            assert_eq!(e.value, serde_json::json!("visitor@example.test"));
            assert_eq!(e.pseudonym.id(), shown);
        }
        let foreign = ReportRawCopy {
            subject: stranger.clone(),
            ..border.clone()
        };
        assert!(!RawCopy::exists(f.copies.as_ref(), &foreign).await.unwrap());
        assert!(
            RawCopy::reveal(f.copies.as_ref(), &foreign, &chosen)
                .await
                .is_err()
        );
        let empty = ReportRawCopy {
            records: vec![],
            ..border
        };
        assert!(!RawCopy::exists(f.copies.as_ref(), &empty).await.unwrap());
    }
    assert!(Visit::new(src, &u.to_string(), vid).is_err());
    assert!(
        f.copies
            .hold_raw_copy(
                t,
                a,
                &subject,
                report,
                Some(crate::now() + Duration::days(31))
            )
            .await
            .is_err()
    );
    // Kimi review of G-4, round 4, finding 2: another person on the same visit (one browser,
    // two accounts). The report holds only the reporter's keys.
    let bystander = f.put(&src, &stranger, vid).await;
    assert_eq!(bystander.len(), 1);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while !f.can_read(&src, &stranger, &bystander).await {
        assert!(
            std::time::Instant::now() < until,
            "the other person's record did not arrive"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    f.copies
        .hold_raw_copy(
            t,
            a,
            &subject,
            report,
            Some(crate::now() + Duration::days(4)),
        )
        .await
        .unwrap();
    // A second visit on the same day gets no protection from the report.
    let other = f.put(&src, &subject, Uuid::now_v7()).await;
    assert_eq!(other.len(), 1);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while !f.can_read(&src, &subject, &other).await {
        assert!(
            std::time::Instant::now() < until,
            "unheld record did not arrive"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let enabled = f.apps.get_app(t, a).await.unwrap().unwrap().settings;
    let off = AppSettings {
        raw_copy_days: 0,
        ..enabled.clone()
    };
    for (before, after) in [(&enabled, &off), (&off, &enabled)] {
        let data = crate::apps::store::settings_changed_data(&["raw_copy_days"], after);
        f.apps
            .update_settings(&ctx(t, u), a, before, after, data)
            .await
            .unwrap()
            .unwrap();
        assert!(f.store.raw_record(t, a, &other[0]).await.unwrap().is_some());
        assert!(!f.can_read(&src, &subject, &other).await);
        assert!(
            f.copies
                .reveal_into_issue(t, a, &subject, &ids, &chosen)
                .await
                .is_ok()
        );
    }
    let expired = crate::now() + Duration::days(2);
    // The unheld key of the second visit and the other person's key of the held visit go.
    assert_eq!(f.copies.days.sweep(t, expired).await.unwrap(), 2);
    assert!(!f.can_read(&src, &stranger, &bystander).await);
    assert!(
        f.copies
            .reveal_into_issue(t, a, &subject, &ids, &chosen)
            .await
            .is_ok()
    );
    assert!(!f.can_read(&src, &subject, &other).await);
    // Closing one report preserves a second report's hold until its own deadline.
    let second = raw_copy::ReportVisit {
        report: Uuid::now_v7(),
        ..report
    };
    f.copies
        .hold_raw_copy(t, a, &subject, second, Some(expired + Duration::hours(1)))
        .await
        .unwrap();
    f.copies
        .hold_raw_copy(t, a, &subject, report, None)
        .await
        .unwrap();
    assert_eq!(f.copies.days.sweep(t, expired).await.unwrap(), 0);
    assert_eq!(
        f.copies
            .days
            .sweep(t, expired + Duration::hours(1))
            .await
            .unwrap(),
        1
    );
    assert!(
        f.copies
            .reveal_into_issue(t, a, &subject, &ids, &chosen)
            .await
            .is_err()
    );

    // The disabled and anonymous paths still write classified records.
    let disabled = f.app(t, u, 0).await;
    assert!(
        f.ingest
            .ingest_visit(&disabled, &visit, batch.clone())
            .await
            .is_err()
    );
    let disabled_subject = f.subject(&disabled, u).await;
    let off_visit = Visit::new(disabled, &disabled_subject, vid).unwrap();
    let off = f
        .ingest
        .ingest_visit(&disabled, &off_visit, batch.clone())
        .await
        .unwrap();
    assert_eq!(off.0.stored_logs, 1);
    assert!(off.1.is_empty());
    assert_eq!(f.ingest.ingest(&src, batch).await.unwrap().stored_logs, 1);
    assert_eq!(
        f.copies
            .shred_end_user(t, disabled.app, &disabled_subject)
            .await
            .unwrap(),
        0
    );

    // Reuse the same visit/day. The replacement key cannot open the old records.
    let replaced = f.put(&src, &subject, vid).await;
    assert_eq!(replaced.len(), 1);
    // The LGTM store can lag a successful write.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while !f.can_read(&src, &subject, &replaced).await {
        assert!(
            std::time::Instant::now() < until,
            "the replacement record did not arrive"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(
        f.copies
            .reveal_into_issue(t, a, &subject, &ids, &chosen)
            .await
            .is_err()
    );
    assert_eq!(f.copies.shred_end_user(t, a, &subject).await.unwrap(), 1);
    // The ciphertext stays in the store, but nothing can open it after the shred.
    assert!(
        f.store
            .raw_record(t, a, &replaced[0])
            .await
            .unwrap()
            .is_some()
    );
    assert!(!f.can_read(&src, &subject, &replaced).await);
    // An erased end user gets no new key: a delayed batch or a later visit keeps no raw copy
    // (Kimi review finding 1). The classified records are still written.
    assert!(f.put(&src, &subject, vid).await.is_empty());
    assert!(f.put(&src, &subject, Uuid::now_v7()).await.is_empty());
    assert_eq!(f.copies.shred_end_user(t, a, &subject).await.unwrap(), 0);
    // Another end user of the same app is not affected.
    let other_user = f.subject(&src, UserId::new()).await;
    assert_eq!(f.put(&src, &other_user, Uuid::now_v7()).await.len(), 1);
}

async fn erasure_cases(area: Area) {
    let pool = area.pool.clone();
    let f = Fixture::new(Arc::new(MemoryTelemetryStore::new()), pool.clone());
    area.tenants.set_raw_copy_cleanup(f.copies.clone());
    let owner = crate::identity::tests::user(&area, "owner").await.id;
    let member = crate::identity::tests::user(&area, "member").await;
    let mut sources = Vec::new();
    for count in [2, 1] {
        let team = area
            .tenants
            .create_team(&crate::Actor::user(owner), "Test team".into())
            .await
            .unwrap();
        let (_, token) = area
            .tenants
            .invite(
                &ctx(team.id, owner),
                member.email.clone(),
                MemberRole::Member,
                None,
            )
            .await
            .unwrap();
        area.tenants
            .accept_invitation(&crate::Actor::user(member.id), &token)
            .await
            .unwrap();
        for _ in 0..count {
            let src = f.app(team.id, owner, 1).await;
            let subject = f.subject(&src, member.id).await;
            let records = f.put(&src, &subject, Uuid::now_v7()).await;
            assert_eq!(records.len(), 1);
            assert!(f.can_read(&src, &subject, &records).await);
            sources.push((src, subject, records));
        }
    }
    let tenant = sources[0].0.tenant;
    let owner_subject = f.subject(&sources[0].0, owner).await;
    let owner_records = f.put(&sources[0].0, &owner_subject, Uuid::now_v7()).await;
    assert_eq!(owner_records.len(), 1);
    // Backlog T-183: an app of the tenant where the member has no key yet, and a team where
    // nobody has a key row at all. The erasure must mark the member in both.
    let keyless = f.app(tenant, owner, 1).await;
    let keyless_subject = f.subject(&keyless, member.id).await;
    let empty_team = area
        .tenants
        .create_team(&crate::Actor::user(owner), "Team without keys".into())
        .await
        .unwrap();
    let (_, token) = area
        .tenants
        .invite(
            &ctx(empty_team.id, owner),
            member.email.clone(),
            MemberRole::Member,
            None,
        )
        .await
        .unwrap();
    area.tenants
        .accept_invitation(&crate::Actor::user(member.id), &token)
        .await
        .unwrap();
    let empty_src = f.app(empty_team.id, owner, 1).await;
    let empty_subject = f.subject(&empty_src, member.id).await;
    area.tenants
        .remove_member(&ctx(tenant, owner), member.id)
        .await
        .unwrap();
    area.tenants
        .remove_member(&ctx(empty_team.id, owner), member.id)
        .await
        .unwrap();
    if let Some(p) = &pool {
        assert!(!erasure::process_jobs(p, &f.copies, tenant).await.unwrap());
        assert!(
            !erasure::process_jobs(p, &f.copies, empty_team.id)
                .await
                .unwrap()
        );
    }
    // A delayed first batch of the removed member (a visit issued before the removal) gets no
    // key in the app without keys, nor in the team without key rows (T-183).
    assert!(
        f.put(&keyless, &keyless_subject, Uuid::now_v7())
            .await
            .is_empty(),
        "an app without keys was not marked"
    );
    assert!(
        f.put(&empty_src, &empty_subject, Uuid::now_v7())
            .await
            .is_empty(),
        "a tenant without key rows was not marked"
    );
    // The marker is per person: the owner still gets a raw copy in those apps.
    let keyless_owner = f.subject(&keyless, owner).await;
    assert_eq!(
        f.put(&keyless, &keyless_owner, Uuid::now_v7()).await.len(),
        1
    );
    assert!(
        f.can_read(&sources[0].0, &owner_subject, &owner_records)
            .await
    );
    for (src, sub, records) in &sources {
        assert_eq!(f.can_read(src, sub, records).await, src.tenant != tenant);
        // A removed member's later batches start no new raw copy in that tenant.
        if src.tenant == tenant {
            assert!(f.put(src, sub, Uuid::now_v7()).await.is_empty());
        }
        assert!(
            f.store
                .raw_record(src.tenant, src.app, &records[0])
                .await
                .unwrap()
                .is_some()
        );
    }
    if let Some(p) = &pool {
        // The account model uses users.deleted_at. Its home job walks the ID directory.
        let mut tx = crate::journal::postgres::begin_tenant(p, member.home_tenant_id)
            .await
            .unwrap();
        sqlx::query("update users set deleted_at=now() where tenant_id=$1 and id=$2")
            .bind(member.home_tenant_id)
            .bind(member.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // One job step walks many target tenants (review O-3b item 1): this
        // database has at least four (two homes and two teams), and a single
        // call finishes the walk and removes the job.
        let tenants_in_directory: i64 = {
            let mut tx = p.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            let n = sqlx::query_scalar("select count(*) from tenants")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            n
        };
        assert!(tenants_in_directory >= 4);
        assert!(tenants_in_directory < erasure::TARGETS_PER_STEP as i64);
        // A step that runs out of budget keeps the job and its durable cursor.
        assert!(
            erasure::process_jobs_within(p, &f.copies, member.home_tenant_id, 1)
                .await
                .unwrap()
        );
        let mut tx = crate::journal::postgres::begin_tenant(p, member.home_tenant_id)
            .await
            .unwrap();
        let cursor: Option<Uuid> = sqlx::query_scalar("select after_tenant from telemetry_erasure_jobs where tenant_id=$1 and user_id=$2 and all_tenants")
            .bind(member.home_tenant_id).bind(member.id).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        assert!(cursor.is_some(), "the cursor moved by one target tenant");
        let unfinished = erasure::process_jobs(p, &f.copies, member.home_tenant_id)
            .await
            .unwrap();
        assert!(!unfinished, "one step covers the whole directory");
        let mut tx = crate::journal::postgres::begin_tenant(p, member.home_tenant_id)
            .await
            .unwrap();
        let pending: bool = sqlx::query_scalar("select exists(select 1 from telemetry_erasure_jobs where tenant_id=$1 and user_id=$2 and all_tenants)")
            .bind(member.home_tenant_id).bind(member.id).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        assert!(!pending, "the finished account job is removed");
        let (src, sub, records) = &sources[2];
        assert!(!f.can_read(src, sub, records).await);
        assert!(
            f.can_read(&sources[0].0, &owner_subject, &owner_records)
                .await
        );
    }
}

#[tokio::test]
async fn removal_shreds_every_app_in_one_tenant() {
    erasure_cases(crate::identity::tests::memory()).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_raw_copy_privacy(pool: PgPool) {
    record_cases(Arc::new(MemoryTelemetryStore::new()), Some(pool.clone())).await;
    erasure_cases(crate::identity::tests::postgres(pool)).await;
}

fn log_with(attributes: Vec<Attribute>) -> LogRecord {
    LogRecord {
        time: crate::now(),
        severity: Severity::Info,
        body: LogBody::Text("sample".into()),
        attributes,
    }
}

/// Review O-3b item 2: the envelope is capped per record. A record over the cap
/// is stored without a raw copy and counted; the rest of the batch keeps theirs.
#[tokio::test]
async fn an_oversized_raw_copy_keeps_the_record() {
    let store = Arc::new(MemoryTelemetryStore::new());
    let f = Fixture::new(store.clone(), None);
    let (t, u) = (TenantId::new(), UserId::new());
    let src = f.app(t, u, 1).await;
    let subject = f.subject(&src, u).await;
    let visit = Visit::new(src, &subject, Uuid::now_v7()).unwrap();
    let largest = "x".repeat(crate::telemetry::scrub::MAX_TEXT_BYTES);

    // One value of the largest allowed size always fits (the measurement behind
    // the doc of `MAX_RAW_ENVELOPE`).
    let batch = Batch {
        logs: vec![log_with(vec![Attribute::new("first", largest.as_str())])],
        ..Default::default()
    };
    let (report, ids) = f.ingest.ingest_visit(&src, &visit, batch).await.unwrap();
    assert_eq!((ids.len(), report.raw_copies_skipped), (1, 0));
    let envelope = store
        .raw_record(t, src.app, &ids[0])
        .await
        .unwrap()
        .unwrap();
    assert!(
        (42 * 1024..44 * 1024).contains(&envelope.len()),
        "envelope of one 32 KiB value: {} bytes",
        envelope.len()
    );
    assert!(envelope.len() < raw_copy::MAX_RAW_ENVELOPE);

    // Two such values go over the cap. That record is stored without a raw
    // copy; the small record of the same batch keeps its raw copy.
    let batch = Batch {
        logs: vec![
            log_with(vec![
                Attribute::new("first", largest.as_str()),
                Attribute::new("second", largest.as_str()),
            ]),
            log_with(vec![Attribute::new("contact", "visitor@example.test")]),
        ],
        ..Default::default()
    };
    let (report, ids) = f.ingest.ingest_visit(&src, &visit, batch).await.unwrap();
    assert_eq!(report.stored_logs, 2);
    assert_eq!(report.raw_copies_skipped, 1);
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].available_fields.len(), 2, "contact and text");
    assert!(f.can_read(&src, &subject, &ids).await);
    let page = store.read(t, &TelemetryFilter::app(src.app)).await.unwrap();
    assert_eq!(page.logs.len(), 3);
}

/// Review O-3b item 2, backstop in the LGTM store: a log line that is over the
/// Loki limit only because of its raw copy is written without it. The batch is
/// never refused as a whole.
#[test]
fn a_loki_line_over_the_limit_loses_only_its_raw_copy() {
    let log = |text_len: usize| StoredLog {
        source: identity(),
        time: crate::now(),
        severity: Severity::Info,
        template: None,
        text: Some("t".repeat(text_len)),
        fields: vec![],
        attributes: vec![
            StoredAttribute::text(raw_copy::RECORD, Uuid::now_v7().to_string()),
            StoredAttribute::text(raw_copy::RAW, "e".repeat(raw_copy::MAX_RAW_ENVELOPE)),
        ],
    };
    let near = lgtm::MAX_LOG_LINE - raw_copy::MAX_RAW_ENVELOPE / 2;
    let logs = vec![log(10), log(near), log(lgtm::MAX_LOG_LINE + 1)];
    // (written, with a raw copy, skipped, written without the raw copy)
    assert_eq!(lgtm::logs_request_counts(&identity(), &logs), (2, 1, 1, 1));
}

/// Backlog T-185: the sweep leaves a report alone only when every live key of its visit has the
/// report's hold with the same end and generation.
async fn hold_match_cases(pool: Option<PgPool>) {
    use crate::issues::reports::{RawCopy, ReportRawCopy};
    let (t, u) = match &pool {
        Some(p) => pg_tenant(p).await,
        None => (TenantId::new(), UserId::new()),
    };
    let f = Fixture::new(Arc::new(memory::MemoryTelemetryStore::new()), pool);
    let src = f.app(t, u, 1).await;
    let subject = f.subject(&src, u).await;
    let visit = Uuid::now_v7();
    let records = f.put(&src, &subject, visit).await;
    let now = crate::now();
    let report = |generation| ReportRawCopy {
        tenant: t,
        app: src.app,
        subject: subject.clone(),
        visit: raw_copy::ReportVisit {
            visit,
            report: Uuid::from_u128(7),
            filed_at: now,
        },
        records: records.clone(),
        generation,
    };
    let rc: &dyn RawCopy = f.copies.as_ref();
    let until = Some(now + Duration::days(4));
    let matches = async |generation, until| {
        rc.hold_matches(&report(generation), until, crate::now())
            .await
            .unwrap()
    };
    assert!(!matches(1, until).await, "no hold yet");
    rc.hold(&report(1), until).await.unwrap();
    assert!(matches(1, until).await);
    assert!(!matches(2, until).await, "a later status change");
    assert!(
        !matches(1, Some(now + Duration::days(2))).await,
        "a smaller plan"
    );
    assert!(!matches(1, None).await, "a closed issue");
    let mut other = report(1);
    other.visit.report = Uuid::from_u128(8);
    assert!(!rc.hold_matches(&other, until, now).await.unwrap());
    rc.hold(&report(2), None).await.unwrap();
    assert!(matches(2, None).await);
    assert!(!matches(2, until).await);
    rc.hold(&report(3), until).await.unwrap();
    assert!(matches(3, until).await);
    f.copies.shred_end_user(t, src.app, &subject).await.unwrap();
    assert!(!matches(3, until).await, "the keys are gone");
}

#[tokio::test]
async fn an_unchanged_hold_is_recognised() {
    hold_match_cases(None).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_recognises_an_unchanged_hold(pool: PgPool) {
    hold_match_cases(Some(pool)).await;
}

/// Card TELE-KEEP, point 5: the values of a report open as long as the plan allows its hold, also
/// right after a downgrade and an upgrade, and never past the plan's days.
#[tokio::test]
async fn a_hold_that_the_plan_allows_always_opens() {
    use crate::actor::{Actor, Context};
    use crate::audit::NewAuditEntry;
    use crate::issues::app_reports::VISIT_WINDOW;
    use crate::telemetry::retention::{holds_for, readable_from};
    use crate::tenants::Plan;

    let s = crate::Services::in_memory();
    let owner = s
        .identity
        .upsert_from_login(&crate::identity::VerifiedLogin {
            issuer: "https://test.ruum.localhost".into(),
            subject: Uuid::now_v7().to_string(),
            email: Some(format!("{}@example.test", Uuid::now_v7().simple())),
            email_verified: true,
            name: Some("Owner".into()),
            id_token: None,
        })
        .await
        .unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Holds".into())
        .await
        .unwrap();
    let ctx = Context {
        tenant: team.id,
        actor: Actor::user(owner.id),
        scope: None,
        idempotency_key: None,
    };
    let mut f = Fixture::new(Arc::new(memory::MemoryTelemetryStore::new()), None);
    let days = Arc::new(raw_copy::MemoryDayKeys::default());
    f.copies = Arc::new(
        RawCopies::new(days, f.copies.keys.clone(), f.store.clone())
            .with_apps(f.apps.clone())
            .with_tenants(s.tenants.clone()),
    );
    f.ingest.visit_keys = Some((f.copies.clone(), f.apps.clone()));
    let src = f.app(team.id, owner.id, 1).await;
    let subject = f.subject(&src, owner.id).await;
    let now = crate::now();
    let minute = Duration::minutes(1);
    let put = async |age: Duration| {
        let mut log = text_log("sample");
        log.time = now - age;
        let batch = Batch {
            logs: vec![log],
            ..Default::default()
        };
        let visit = Visit::new(src, &subject, Uuid::now_v7()).unwrap();
        f.ingest.ingest_visit(&src, &visit, batch).await.unwrap().1
    };
    // The oldest record of a report whose hold is about to end, and one past the plan's days.
    let last = async |plan| put(holds_for(plan) + VISIT_WINDOW - minute).await;
    let (free, large) = (last(Plan::Free).await, last(Plan::Team).await);
    let past = put(now - readable_from(Plan::Team, now) + minute).await;
    for (plan, large_opens) in [(Plan::Team, true), (Plan::Free, false), (Plan::Team, true)] {
        let hold = s.tenants.hold_limits(team.id).await.unwrap();
        let entry = NewAuditEntry::new("platform.plan_changed");
        s.tenants
            .set_plan_audited(&ctx, hold, plan, None, entry)
            .await
            .unwrap();
        assert!(f.can_read(&src, &subject, &free).await, "{plan:?}");
        assert_eq!(f.can_read(&src, &subject, &large).await, large_opens);
        assert!(!f.can_read(&src, &subject, &past).await, "{plan:?}");
    }
}

/// Card PROVSAFE: an erasure in a space without a key makes none, and says that nothing went.
async fn an_erasure_makes_no_key(pool: Option<PgPool>, tenant: TenantId) {
    let f = Fixture::new(Arc::new(MemoryTelemetryStore::new()), pool);
    let key = async || f.copies.keys.existing_tenant_key(tenant).await.unwrap();
    assert!(key().await.is_none());
    assert_eq!(
        f.copies.shred_person(tenant, UserId::new()).await.unwrap(),
        0
    );
    assert!(key().await.is_none());
    f.copies.keys.tenant_key(tenant).await.unwrap();
    assert!(key().await.is_some());
}

#[tokio::test]
async fn an_erasure_makes_no_key_in_memory() {
    an_erasure_makes_no_key(None, TenantId::new()).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_erasure_makes_no_key_in_postgres(pool: PgPool) {
    let (tenant, _) = pg_tenant(&pool).await;
    an_erasure_makes_no_key(Some(pool), tenant).await;
}
