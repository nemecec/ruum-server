use super::queue::Queue;
use futures::TryStreamExt;
use ruum_core::actor::{Actor, Context};
use ruum_core::agents::oauth::ClientRegistration;
use ruum_core::apps::secrets::SetSecretInput;
use ruum_core::apps::settings::SettingsInput;
use ruum_core::audit::{AuditQuery, NewAuditEntry};
use ruum_core::authz::{ObjectRef, SubjectRef};
use ruum_core::blobs::UploadTarget;
use ruum_core::databases::{
    backups::CreatePoint,
    engine::{self, RoleKind, RoleRef, StatementMode, StatementRequest},
};
use ruum_core::identity::{NewIdentityLinkFlow, VerifiedLogin, app_sign_in::pairwise};
use ruum_core::issues::reports::{FieldChoice, FileReport, RawCopy, report_raw_copy};
use ruum_core::journal::EventType;
use ruum_core::nodes::OnConflict;
use ruum_core::privacy::keys::{PURPOSE_APP_SECRETS, PURPOSE_PSEUDONYM};
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::{
    Attribute, BrowserBatchInput, BrowserLogInput, BrowserMeta,
    raw_copy::Visit,
    source::{BearerToken, BrowserSourceAuthenticator},
};
use ruum_core::telemetry::{
    Batch, LogBody, LogRecord, MetricKind, MetricPoint, Severity, SourceIdentity, Span, SpanKind,
    StatusCode, TelemetryFilter,
};
use ruum_core::usage::{Charged, Meter, UsageEvent, UsageSink, store::Payer};
use ruum_core::{AgentId, NodeId, Services, TenantId, UserId, VersionId};
use ruum_testkit::{TenantFixture, Who, World, fixtures::upload};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub struct Person {
    pub text: String,
    pub user: UserId,
    pub agent: AgentId,
    pub home: TenantId,
    pub email: String,
    pub reporter: String,
    pub event: Uuid,
    visit: String,
    pub original_subject: String,
    shared_chunk: String,
    site: Uuid,
    issue: NodeId,
    node: NodeId,
    private_file: (NodeId, VersionId),
    old: VersionId,
    head: VersionId,
    point: Uuid,
    snapshot_copy: engine::DatabaseRef,
    key: engine::PseudonymKey,
    client_id: String,
}

fn member(team: &TenantFixture) -> Context {
    Context {
        tenant: team.id,
        actor: Actor::user(team.user_id(Who::Member)),
        scope: None,
        idempotency_key: None,
    }
}

pub async fn plant(s: &Services, world: &World, queue: &Queue) -> Vec<Person> {
    let markers = [&world.a, &world.b]
        .map(|team| ruum_testkit::fixtures::account_marker(team.user_id(Who::Member)));
    let shared = markers.join(" ");
    let visit = Uuid::new_v4().simple().to_string();
    let visited = &world.b;
    let app_key = s.tenant_keys.tenant_key(visited.id).await.unwrap();
    s.apps
        .update_settings(
            &member(visited),
            visited.app,
            SettingsInput {
                raw_copy_days: Some(7),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("enable raw copies for the fixture app");
    s.issues.set_raw_copy(s.telemetry.raw_copies.clone());
    let token = Uuid::new_v4().simple().to_string();
    let proof = BrowserSourceAuthenticator::with_token(SecretValue::new(token.clone()))
        .authenticate(Some(&BearerToken::new(token)))
        .unwrap();
    let source = SourceIdentity {
        tenant: visited.id,
        app: visited.app,
        deployment: visited.app_deployment,
        environment: ruum_core::runtime::Environment::Live,
    };

    let mut people = Vec::new();
    for (team, text) in [&world.a, &world.b].into_iter().zip(markers) {
        let user = team.user_id(Who::Member);
        let agent = team.agent_id(Who::Agent);
        let email = team.principal(Who::Member).email.clone().unwrap();
        let visited_role = s
            .tenants
            .role_of(visited.id, user)
            .await
            .expect("read visitor membership");
        assert_eq!(visited_role.is_some(), team.id == visited.id);
        // The seed links a second identity too; the one with an address is the first sign-in.
        let original = s
            .identity
            .identities_of(user)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.email.is_some())
            .expect("first identity");
        let linked = s
            .identity
            .upsert_from_login(&VerifiedLogin {
                issuer: "https://linked.example.test".into(),
                subject: text.clone(),
                email: Some(email.clone()),
                email_verified: true,
                name: Some(text.clone()),
                id_token: None,
            })
            .await
            .expect("link a second verified subject");
        assert_eq!(linked.id, user);
        // A link that waits for its callback, and an identity that the person removed (card A-34).
        s.identity
            .create_identity_link_flow(NewIdentityLinkFlow {
                user,
                session: team.session,
                state: Uuid::new_v4().simple().to_string(),
                ttl_seconds: 600,
            })
            .await
            .expect("start linking an identity");
        s.identity
            .remove_identity(user, team.session, team.identity, &Default::default())
            .await
            .expect("remove the seeded second identity");

        let home = s
            .tenants
            .find(linked.home_tenant_id)
            .await
            .expect("personal space");
        let private_file = upload(
            s,
            &Context {
                tenant: home.id,
                ..member(team)
            },
            UploadTarget::NewFile {
                parent_id: home.root_node_id,
                name: format!("{text}.txt"),
                on_conflict: OnConflict::Fail,
            },
            text.as_bytes().to_vec(),
        )
        .await
        .expect("plant private file");

        // Two independent files in the same object namespace reference the shared old chunk.
        let (node, old) = upload(
            s,
            &member(visited),
            UploadTarget::NewFile {
                parent_id: visited.projects,
                name: format!("{text}.txt"),
                on_conflict: OnConflict::Fail,
            },
            shared.as_bytes().to_vec(),
        )
        .await
        .expect("plant shared chunk");
        let (_, head) = upload(
            s,
            &member(visited),
            UploadTarget::NewVersion {
                node_id: node,
                base_version: Some(old),
                coalesce: false,
            },
            text.as_bytes().to_vec(),
        )
        .await
        .expect("plant second revision");
        assert_ne!(old, head);

        let site = Uuid::now_v7();
        s.apps
            .sites()
            .write_site(
                team.id,
                site,
                &[(format!("{text}.txt"), text.clone().into_bytes().into())],
                None,
            )
            .await
            .expect("plant static index and file");
        s.apps
            .set_app_secret(
                &member(team),
                team.app,
                "STRIPE_KEY",
                SetSecretInput {
                    value: Some(SecretValue::new(format!("fixture-{text}"))),
                    preview: None,
                },
            )
            .await
            .expect("plant synthetic app secret");

        let subject = pairwise(app_key.as_bytes(), visited.app, user.0);
        let reporter = subject.strip_prefix("pairwise:").unwrap().to_owned();
        let client = s
            .oauth
            .register_client(ClientRegistration {
                client_name: text.clone(),
                redirect_uris: vec![team.oauth_redirect_uri.clone()],
                grant_types: vec![],
                response_types: vec![],
                token_endpoint_auth_method: None,
                client_uri: None,
                logo_uri: None,
                software_id: None,
                software_version: None,
            })
            .await
            .expect("register fixture client");
        let raw_visit = Visit::new(source, &subject, Uuid::parse_str(&visit).unwrap()).unwrap();
        let (_, records) = s
            .telemetry
            .ingest_browser_visit(
                s,
                &proof,
                &source,
                &BrowserMeta {
                    app_host: None,
                    browser: None,
                    user: subject,
                    visit: visit.clone(),
                },
                BrowserBatchInput {
                    logs: vec![BrowserLogInput {
                        record: LogRecord {
                            time: ruum_core::now(),
                            severity: Severity::Error,
                            body: LogBody::Template {
                                template: "Cannot save {order}".into(),
                                fields: vec![Attribute::new("order", text.as_str())],
                            },
                            attributes: vec![],
                        },
                        kind: "error".into(),
                        route: Some("/orders".into()),
                        trace_id: None,
                    }],
                    ..Default::default()
                },
                Arc::new(vec![]),
                Some(&raw_visit),
            )
            .await
            .expect("store raw record");
        assert_eq!(records.len(), 1, "missing raw record locator");
        let mut fields = serde_json::Map::new();
        fields.insert("steps".into(), json!("Open the sample file"));
        fields.insert("actual".into(), json!(text));
        let report = s
            .issues
            .file_report(
                s,
                visited.id,
                visited.app,
                FileReport {
                    parent_id: visited.projects,
                    template_id: "gallery:issue-bug".into(),
                    title: text.clone(),
                    fields,
                    body: text.clone(),
                    fingerprint: None,
                    deployment_id: Some(visited.app_deployment),
                    visit_id: visit.clone(),
                    reporter: reporter.clone(),
                    reporter_member: team.id == visited.id,
                    reporter_email: Some(email.clone()),
                    choices: [("order".into(), FieldChoice::Include)].into(),
                    context: json!({"details": [{"sample": text}]}),
                    screenshot_node_id: Some(node.0),
                    records: 1,
                    raw_records: records,
                    hold_raw_copy: true,
                    error_reference: None,
                },
            )
            .await
            .expect("file open report");
        s.audit
            .record(
                &member(team),
                NewAuditEntry::new("fixture.inventory")
                    .target("agent", agent)
                    .data(json!({"entries": [{"note": text}]})),
            )
            .await
            .expect("plant audit marker");
        let now = ruum_core::now();
        s.usage
            .sink()
            .record(UsageEvent {
                tenant: team.id,
                app: team.app,
                deployment: Some(team.app_deployment),
                charged: Charged::deployer(Actor::user(user)).unwrap(),
                meter: Meter::BuildSeconds,
                quantity: 17,
                at: now,
            })
            .await
            .expect("record fixture build");
        assert_eq!(
            s.usage.sink().flush().await.waiting,
            0,
            "could not flush metering"
        );
        s.telemetry
            .ingest(
                s,
                &source,
                Batch {
                    logs: vec![LogRecord {
                        time: ruum_core::now(),
                        severity: Severity::Info,
                        body: LogBody::Template {
                            template: text.clone(),
                            fields: Vec::new(),
                        },
                        attributes: Vec::new(),
                    }],
                    spans: vec![Span {
                        trace_id: Uuid::new_v4().simple().to_string(),
                        span_id: "00f067aa0ba902b7".into(),
                        parent_span_id: None,
                        name: text.clone(),
                        kind: SpanKind::Internal,
                        start: now,
                        end: now,
                        status: StatusCode::Ok,
                        status_message: None,
                        attributes: vec![],
                        events: vec![],
                        links: vec![],
                    }],
                    metrics: vec![MetricPoint {
                        time: now,
                        name: text.clone(),
                        kind: MetricKind::Gauge,
                        value: 1.0,
                        labels: vec![],
                    }],
                },
            )
            .await
            .expect("ingest synthetic log");

        let row = s
            .databases
            .deps()
            .store
            .get(team.id, team.database)
            .await
            .unwrap()
            .expect("fixture database");
        let key = s
            .tenant_keys
            .engine_key(team.id, row.key_node_id)
            .await
            .unwrap();
        let engine = s.database_engines.get(row.engine).expect("fixture engine");
        garden(
            engine.as_ref(),
            row.database_ref(),
            &key,
            StatementMode::Write,
            "insert into plants (id,latin_name,common_name) values (3,'sample',?1)",
            vec![engine::Value::Text(text.clone())],
        )
        .await;
        let point = s
            .databases
            .create_restore_point(
                &member(team),
                team.database,
                CreatePoint {
                    label: text.clone(),
                },
            )
            .await
            .expect("snapshot synthetic row");
        // Materialize the saved snapshot in a fresh fixture database during setup.
        let mark = engine
            .restore_point_marks(&row.database_ref())
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.at == point.value.at)
            .expect("saved engine snapshot");
        let snapshot_copy = engine
            .restore_into_new(
                &row.database_ref(),
                &mark,
                &engine::NewDatabase {
                    tenant_id: team.id.0,
                    node_id: NodeId::new().0,
                    engine_version: row.engine_version.clone(),
                    extensions: row.extensions.clone(),
                    engine_name: None,
                },
                &key,
            )
            .await
            .expect("open disposable snapshot copy")
            .database;
        let event = queue.plant(visited.id, visited.app, user, &text).await;
        people.push(Person {
            text,
            user,
            agent,
            email,
            home: linked.home_tenant_id,
            reporter,
            event,
            visit: visit.clone(),
            shared_chunk: shared.clone(),
            original_subject: original.subject.clone(),
            site,
            issue: report.issue.value.node.id,
            node,
            private_file,
            old,
            head,
            point: point.value.id,
            key,
            snapshot_copy,
            client_id: client.client_id,
        });
    }
    people
}

async fn garden(
    engine: &dyn engine::DatabaseEngine,
    database: engine::DatabaseRef,
    key: &engine::PseudonymKey,
    mode: StatementMode,
    sql: &str,
    params: Vec<engine::Value>,
) -> engine::StatementOutcome {
    let role = RoleRef::new(database, RoleKind::Owner).unwrap();
    engine
        .execute(
            &role,
            key,
            &StatementRequest {
                sql: sql.into(),
                params,
                mode,
                timeout: std::time::Duration::from_secs(30),
                max_rows: 10,
                max_bytes: None,
            },
        )
        .await
        .expect("read or plant synthetic engine row")
}

impl Person {
    pub async fn scan(
        &self,
        s: &Services,
        team: &TenantFixture,
        visited: &TenantFixture,
        other_text: &str,
    ) {
        assert_ne!(
            self.text, other_text,
            "target and control markers must differ"
        );
        let me = s.identity.get_user(self.user).await.expect("read profile");
        assert_eq!(me.email, self.email);
        let links = s
            .identity
            .identities_of(me.id)
            .await
            .expect("read identity links");
        for (issuer, subject) in [
            ("https://idp.ruum.test", &self.original_subject),
            ("https://linked.example.test", &self.text),
        ] {
            assert!(
                links
                    .iter()
                    .any(|i| i.user_id == me.id && i.issuer == issuer && i.subject == *subject),
                "missing verified link"
            );
        }
        let client = s
            .oauth
            .get_client(&self.client_id)
            .await
            .expect("read global client");
        assert_eq!(client.client_name, self.text);
        let agent = s
            .agents
            .get(&member(team), self.agent)
            .await
            .expect("read agent");
        assert_eq!(agent.owner_id, self.user);
        let tuples = s
            .authz
            .read(&ObjectRef::tenant(team.id))
            .await
            .expect("read tenant relationships");
        assert!(
            tuples
                .iter()
                .any(|r| r.subject == SubjectRef::user(self.user)),
            "missing member tuple"
        );

        let entries = s
            .audit
            .list(
                &member(team),
                AuditQuery {
                    actor: Some(self.user.0),
                    action: Some("fixture.inventory".into()),
                    ..Default::default()
                },
            )
            .await
            .expect("read audit");
        assert!(
            entries
                .items
                .iter()
                .any(|e| e.data.pointer("/entries/0/note") == Some(&json!(self.text))),
            "missing audit marker"
        );
        let history = s
            .journal
            .node_entries(
                &member(visited),
                self.node,
                i64::MAX,
                &[EventType::NodeCreated],
                1,
            )
            .await
            .expect("read journal");
        assert!(
            history
                .iter()
                .any(|e| e.data["name"] == format!("{}.txt", self.text)),
            "missing filename in journal"
        );
        let payer = Payer::of(Charged::deployer(Actor::user(self.user)).unwrap()).unwrap();
        let usage = s
            .usage
            .store()
            .events(team.id, team.app, 100)
            .await
            .expect("read metering");
        assert!(
            usage
                .iter()
                .any(|e| e.payer == payer && e.meter == Meter::BuildSeconds && e.quantity == 17),
            "missing deployer charge"
        );
        let home = Context {
            tenant: self.home,
            ..member(team)
        };
        let visitor_team = member(visited);
        for (ctx, node, version, expected, expect_other) in [
            (
                &home,
                self.private_file.0,
                self.private_file.1,
                self.text.as_str(),
                false,
            ),
            (
                &visitor_team,
                self.node,
                self.old,
                self.shared_chunk.as_str(),
                true,
            ),
            (
                &visitor_team,
                self.node,
                self.head,
                self.text.as_str(),
                false,
            ),
        ] {
            let content = s
                .transfers
                .open_content(ctx, node, Some(version), None)
                .await
                .expect("open fixture revision");
            let parts: Vec<_> = content.body.try_collect().await.expect("read object bytes");
            let bytes = parts.concat();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(text, expected, "wrong object for revision {version}");
            assert!(
                text.contains(&self.text),
                "missing own marker in revision {version}"
            );
            assert_eq!(
                text.contains(other_text),
                expect_other,
                "unexpected control marker overlap in revision {version}"
            );
        }
        let sites = s.apps.sites();
        let index = sites
            .read_index(team.id, self.site)
            .await
            .unwrap()
            .expect("static index");
        let entry = index
            .files
            .get(&format!("{}.txt", self.text))
            .expect("static file path");
        let content = sites
            .read_file(team.id, entry, self.text.len() as u64)
            .await
            .expect("static bytes");
        assert_eq!(content.as_ref(), self.text.as_bytes());

        // These isolated worlds have no key maintenance workers. Fail before any
        // normal read that would otherwise initialize a missing wrapping key.
        for (tenant, purpose) in [
            (team.id, PURPOSE_APP_SECRETS),
            (visited.id, PURPOSE_PSEUDONYM),
            (visited.id, "telemetry-raw"),
        ] {
            assert!(
                s.tenant_keys.has_stored_key(tenant, purpose).await.unwrap(),
                "missing {purpose} key"
            );
        }
        let values = s
            .apps
            .secret_values_for_redaction(team.id, team.app)
            .await
            .expect("open synthetic app secret");
        let expected = format!("fixture-{}", self.text);
        assert!(
            values.iter().any(|v| v.expose() == expected),
            "missing synthetic app secret"
        );

        let report = s
            .issues
            .store()
            .report_full(visited.id, self.issue)
            .await
            .unwrap()
            .expect("missing open report");
        assert_eq!(report.reporter_email.as_ref(), Some(&self.email));
        assert_eq!(report.reporter, self.reporter);
        assert_eq!(report.visit_id, self.visit);
        assert_eq!(report.screenshot_node_id, Some(self.node.0));
        assert_eq!(
            report
                .context
                .pointer("/details/0/sample")
                .and_then(Value::as_str),
            Some(self.text.as_str())
        );
        let raw = report_raw_copy(visited.id, Some(visited.app), &report).expect("report locator");
        assert_eq!(
            report.revealed.pointer("/order/values/0"),
            Some(&json!(self.text))
        );
        assert!(report.raw_copy_hold_until.is_some(), "missing raw hold");
        let revealed = s
            .telemetry
            .raw_copies
            .reveal(&raw, &["order".into()])
            .await
            .expect("read raw visit");
        assert!(
            revealed
                .get("order")
                .is_some_and(|entries| entries.iter().any(|v| v.value == json!(self.text))),
            "missing raw marker"
        );
        let records = s
            .telemetry
            .store()
            .read(
                visited.id,
                &TelemetryFilter {
                    app: Some(visited.app),
                    deployment: Some(visited.app_deployment),
                    ..Default::default()
                },
            )
            .await
            .expect("read telemetry");
        assert!(
            records
                .logs
                .iter()
                .any(|l| l.template.as_ref() == Some(&self.text)),
            "missing log marker"
        );
        assert!(
            records.spans.iter().any(|r| r.name == self.text),
            "missing span marker"
        );
        assert!(
            records.metrics.iter().any(|r| r.name == self.text),
            "missing metric marker"
        );

        let points = s
            .databases
            .deps()
            .store
            .points(team.id, team.database, None, 1, Some(self.point))
            .await
            .unwrap();
        let point = points.first().expect("missing restore point");
        assert_eq!(point.label.as_ref(), Some(&self.text));
        let row = s
            .databases
            .deps()
            .store
            .get(team.id, team.database)
            .await
            .unwrap()
            .unwrap();
        let engine = s.database_engines.get(row.engine).expect("fixture engine");
        for database in [row.database_ref(), self.snapshot_copy.clone()] {
            let rows = garden(
                engine.as_ref(),
                database,
                &self.key,
                StatementMode::Read,
                "select common_name from plants where id=3",
                vec![],
            )
            .await
            .rows;
            assert_eq!(rows, vec![vec![engine::Value::Text(self.text.clone())]]);
        }
        let marks = s
            .database_engines
            .get(row.engine)
            .unwrap()
            .restore_point_marks(&row.database_ref())
            .await
            .expect("read engine snapshot directory");
        assert!(
            marks.iter().any(|mark| mark.at == point.at),
            "missing engine snapshot for fixture point"
        );
    }
}
