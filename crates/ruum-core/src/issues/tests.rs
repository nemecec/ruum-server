//! The issue operations and the provider on the in-memory services (card X-1): who files, the
//! comment-only rules, the source, the rate limit, templates, mutes, reopen, the copy and purge
//! hooks, the report branch of `getIssue`, paging with a bounded scan, tenant isolation and
//! `listIssueEvents`.

use super::limits::FilingLimits;
use super::store::NewReport;
use super::*;
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::authz::Role;
use crate::identity::VerifiedLogin;
use crate::nodes::{CopyRequest, NewNode, NodeKind, OnConflict};
use crate::paging::{Cursor, PageRequest};
use crate::providers::Provider;
use crate::providers::deliveries::{Backoff, DeliveryWorker};
use crate::sharing::Grantee;
use crate::templates::{DirTemplateSource, LoadOptions, TemplateService};
use crate::tenants::{MemberRole, Tenant};
use crate::{Services, TenantId, UserId};
use serde_json::json;

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    member: UserId,
    /// A guest with `comment` on `folder`.
    commenter: UserId,
    /// A guest with `view` on `folder`.
    viewer: UserId,
    folder: NodeId,
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn login(name: &str) -> VerifiedLogin {
    let run = Uuid::now_v7().simple().to_string();
    VerifiedLogin {
        issuer: "https://test.ruum.localhost".into(),
        subject: format!("{name}-{run}"),
        email: Some(format!("{name}-{run}@example.test")),
        email_verified: true,
        name: Some(name.into()),
        id_token: None,
    }
}

fn gallery() -> Arc<TemplateService> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../gallery");
    let g = DirTemplateSource::load(&dir, &LoadOptions::default())
        .unwrap_or_else(|e| panic!("the gallery loads: {e}"));
    Arc::new(TemplateService::new(Arc::new(g)))
}

async fn world() -> World {
    let mut s = Services::in_memory();
    s.templates = gallery();
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let member = s
        .identity
        .upsert_from_login(&login("member"))
        .await
        .unwrap();
    let commenter = s
        .identity
        .upsert_from_login(&login("commenter"))
        .await
        .unwrap();
    let viewer = s
        .identity
        .upsert_from_login(&login("viewer"))
        .await
        .unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Issue Club".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
    for (who, role) in [
        (&member, MemberRole::Member),
        (&commenter, MemberRole::Guest),
        (&viewer, MemberRole::Guest),
    ] {
        let (_, token) = s
            .tenants
            .invite(&o, who.email.clone(), role, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(who.id), &token)
            .await
            .unwrap();
    }
    let folder = s
        .nodes
        .create(
            &o,
            NewNode {
                parent_id: team.root_node_id,
                name: "Projects".into(),
                kind: NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    for (who, role) in [(commenter.id, Role::Comment), (viewer.id, Role::View)] {
        s.sharing
            .add_grant(&o, folder, Grantee::User { id: who }, role)
            .await
            .unwrap();
    }
    World {
        s,
        team,
        owner: owner.id,
        member: member.id,
        commenter: commenter.id,
        viewer: viewer.id,
        folder,
    }
}

impl World {
    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    fn m(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    fn c(&self) -> Context {
        ctx(self.team.id, self.commenter)
    }

    fn v(&self) -> Context {
        ctx(self.team.id, self.viewer)
    }

    async fn agent(&self, user: UserId, max_role: Role) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &ctx(self.team.id, user),
                NewAgent {
                    name: format!("agent {}", Uuid::now_v7().simple()),
                    description: None,
                    scope: AgentScope {
                        subtree: None,
                        max_role,
                        expires_at: None,
                        budget: Budget::default(),
                    },
                },
            )
            .await
            .unwrap();
        Context {
            tenant: self.team.id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(user),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    fn req(&self, title: &str) -> CreateIssue {
        serde_json::from_value(json!({
            "parent_id": self.folder,
            "template_id": "gallery:bug",
            "title": title,
            "fields": { "steps": "open it", "actual": "it breaks" },
        }))
        .unwrap()
    }

    async fn file(&self, c: &Context, req: CreateIssue) -> Result<Issue> {
        self.s.issues.create(&self.s, c, req).await.map(|w| w.value)
    }

    async fn update(&self, c: &Context, id: NodeId, change: Value) -> Result<Issue> {
        self.s
            .issues
            .update(
                &self.s,
                c,
                id,
                serde_json::from_value(change).unwrap(),
                None,
            )
            .await
            .map(|w| w.value)
    }

    async fn app(&self) -> NodeId {
        self.s
            .apps
            .create(
                &self.m(),
                crate::apps::CreateApp {
                    reuse_retired_address: false,
                    parent_id: self.folder,
                    name: format!("planner-{}", &Uuid::now_v7().simple().to_string()[24..]),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    async fn report_issue(&self, app: NodeId) -> Issue {
        let mut fields = Map::new();
        fields.insert("steps".into(), json!("tap save"));
        fields.insert("actual".into(), json!("nothing"));
        self.s
            .issues
            .file_platform_issue(
                &self.s,
                self.team.id,
                app,
                PlatformIssue {
                    parent_id: self.folder,
                    source: IssueSource::Report,
                    template_id: "gallery:issue-bug".into(),
                    title: "Save does nothing".into(),
                    fields,
                    body: String::new(),
                    fingerprint: None,
                    parent_issue_id: None,
                    deployment_id: None,
                },
            )
            .await
            .unwrap()
            .value
    }

    async fn deliver(&self) {
        DeliveryWorker::new(
            self.s.typed_nodes.clone(),
            self.s.providers.clone(),
            Backoff::default(),
        )
        .run_once(100)
        .await
        .unwrap();
    }
}

fn code(r: Result<impl std::fmt::Debug>) -> ErrorCode {
    match r {
        Err(Error::Api(a)) => a.code,
        other => panic!("expected an API error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_member_files_an_issue_with_its_template_and_the_journal() {
    let w = world().await;
    let i = w
        .file(&w.m(), w.req("The list does not sort"))
        .await
        .unwrap();
    assert_eq!(i.content.source, IssueSource::Person);
    assert_eq!(i.content.status, IssueStatus::Open);
    assert_eq!(i.content.template_ref.template_id, "gallery:issue-bug");
    assert_eq!(i.content.template_ref.version, "1.0.0");
    assert_eq!(i.node.node_type.as_deref(), Some(NODE_TYPE));
    assert_eq!(i.node.name, "The list does not sort");
    let row =
        w.s.issues
            .store()
            .get(w.team.id, i.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.status, IssueStatus::Open);
    let typed =
        w.s.typed_nodes
            .get(w.team.id, i.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(typed.state, crate::providers::ProviderState::Ready);
    let entries = w.s.journal.read(&w.o(), None, 1000).await.unwrap().items;
    let kinds: Vec<_> = entries
        .iter()
        .filter(|e| e.node_id == Some(i.node.id))
        .map(|e| e.event)
        .collect();
    for k in [
        crate::journal::EventType::NodeCreated,
        crate::journal::EventType::VersionCreated,
        crate::journal::EventType::IssueCreated,
    ] {
        assert!(kinds.contains(&k), "{k:?} in {kinds:?}");
    }
    // Fields against the template: a missing required field is refused with its pointer.
    let mut bad = w.req("no steps");
    bad.fields = Some(Map::new());
    assert_eq!(code(w.file(&w.m(), bad).await), ErrorCode::ValidationFailed);
    // A project template is not an issue template.
    let mut proj = w.req("wrong template");
    proj.template_id = "gallery:static-site".into();
    assert_eq!(
        code(w.file(&w.m(), proj).await),
        ErrorCode::ValidationFailed
    );
}

#[tokio::test]
async fn a_commenter_files_but_sets_no_assignee_status_or_links() {
    let w = world().await;
    let i = w.file(&w.c(), w.req("commenter's issue")).await.unwrap();
    assert_eq!(i.content.source, IssueSource::Person);
    let app = w.app().await;
    let mut with_assignee = w.req("x");
    with_assignee.assignee = Some(w.member.0);
    assert_eq!(
        code(w.file(&w.c(), with_assignee).await),
        ErrorCode::PermissionDenied
    );
    let mut with_app = w.req("x");
    with_app.app_id = Some(app);
    assert_eq!(
        code(w.file(&w.c(), with_app).await),
        ErrorCode::PermissionDenied
    );
    let with_status: CreateIssue = serde_json::from_value(json!({
        "parent_id": w.folder, "template_id": "gallery:bug", "title": "x",
        "fields": { "steps": "a", "actual": "b" }, "status": "closed",
    }))
    .unwrap();
    assert_eq!(
        code(w.file(&w.c(), with_status).await),
        ErrorCode::PermissionDenied
    );
    let with_links: CreateIssue = serde_json::from_value(json!({
        "parent_id": w.folder, "template_id": "gallery:bug", "title": "x",
        "fields": { "steps": "a", "actual": "b" }, "links": { "app_id": app },
    }))
    .unwrap();
    assert_eq!(
        code(w.file(&w.c(), with_links).await),
        ErrorCode::PermissionDenied
    );
    // A member (edit) may set them.
    let mut full = w.req("member's issue");
    full.assignee = Some(w.member.0);
    full.app_id = Some(app);
    let i = w.file(&w.m(), full).await.unwrap();
    assert_eq!(i.content.links.app_id, Some(app));
    assert_eq!(i.content.assignee.map(|a| a.kind), Some(AssigneeKind::User));
    // A viewer files nothing.
    assert_eq!(
        code(w.file(&w.v(), w.req("x")).await),
        ErrorCode::PermissionDenied
    );
}

#[tokio::test]
async fn the_source_comes_from_the_caller_never_from_the_body() {
    let w = world().await;
    let body = json!({
        "parent_id": w.folder, "template_id": "gallery:bug", "title": "forged",
        "fields": { "steps": "a", "actual": "b" }, "source": "monitoring",
    });
    let i = w
        .file(&w.m(), serde_json::from_value(body.clone()).unwrap())
        .await
        .unwrap();
    assert_eq!(i.content.source, IssueSource::Person);
    let agent = w.agent(w.member, Role::Edit).await;
    let i = w
        .file(&agent, serde_json::from_value(body).unwrap())
        .await
        .unwrap();
    assert_eq!(i.content.source, IssueSource::Agent);
}

#[tokio::test]
async fn an_agent_with_scope_view_cannot_file_where_its_user_can() {
    let w = world().await;
    let narrow = w.agent(w.member, Role::View).await;
    assert_eq!(
        code(w.file(&narrow, w.req("x")).await),
        ErrorCode::PermissionDenied
    );
    let wide = w.agent(w.member, Role::Comment).await;
    let i = w.file(&wide, w.req("by agent")).await.unwrap();
    assert_eq!(i.content.source, IssueSource::Agent);
}

#[tokio::test]
async fn filing_is_rate_limited_per_principal() {
    let w = world().await;
    w.s.issues.set_filing_limits(FilingLimits {
        per_minute: 2,
        per_hour: 10,
    });
    w.file(&w.m(), w.req("one")).await.unwrap();
    w.file(&w.m(), w.req("two")).await.unwrap();
    match w.file(&w.m(), w.req("three")).await {
        Err(Error::Api(a)) => {
            assert_eq!(a.code, ErrorCode::RateLimited);
            assert!(a.retry_after.is_some());
        }
        other => panic!("expected 429, got {other:?}"),
    }
    // Another principal has its own window.
    w.file(&w.o(), w.req("owner's")).await.unwrap();
}

#[tokio::test]
async fn mutes_expire_and_are_at_most_30_days() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("noisy")).await.unwrap();
    let id = i.node.id;
    let far = crate::now() + time::Duration::days(31);
    let r = w
        .update(&w.m(), id, json!({ "muted_until": far.format(&time::format_description::well_known::Rfc3339).unwrap() }))
        .await;
    assert_eq!(code(r), ErrorCode::ValidationFailed);
    let i = w
        .update(&w.m(), id, json!({ "muted": true }))
        .await
        .unwrap();
    let until = i.content.muted_until.expect("muted");
    let d = until - crate::now();
    assert!(d > time::Duration::days(6) && d <= time::Duration::days(7));
    let i = w
        .update(&w.m(), id, json!({ "muted": false }))
        .await
        .unwrap();
    assert_eq!(i.content.muted_until, None);
    // A mute whose time has passed reads as no mute (written straight into the store).
    let (manifest, head) =
        w.s.issues
            .store()
            .content(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    let mut content = IssueContent::from_manifest(&manifest).unwrap();
    content.muted_until = Some(crate::now() - time::Duration::minutes(1));
    let row = store::IssueRow::new(w.team.id, id, &content, crate::now());
    w.s.issues
        .store()
        .write_version(
            &w.m(),
            store::VersionWrite {
                node: id,
                manifest: content.to_manifest().unwrap(),
                row,
                expected_head: Some(head),
                if_revision: None,
                status_change: None,
            },
        )
        .await
        .unwrap();
    let i = w.s.issues.get(&w.s, &w.m(), id).await.unwrap();
    assert_eq!(i.content.muted_until, None);
}

#[tokio::test]
async fn closing_sets_closed_at_and_a_manual_reopen_works() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("bug")).await.unwrap();
    let id = i.node.id;
    let i = w
        .update(&w.m(), id, json!({ "status": "closed" }))
        .await
        .unwrap();
    assert_eq!(i.content.status, IssueStatus::Closed);
    let row =
        w.s.issues
            .store()
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    assert!(row.closed_at.is_some());
    let i = w
        .update(&w.m(), id, json!({ "status": "open" }))
        .await
        .unwrap();
    assert_eq!(i.content.status, IssueStatus::Open);
    let row =
        w.s.issues
            .store()
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.closed_at, None);
    let changes: Vec<_> =
        w.s.journal
            .read(&w.o(), None, 1000)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|e| {
                e.node_id == Some(id) && e.event == crate::journal::EventType::IssueStatusChanged
            })
            .map(|e| {
                (
                    e.data["from"].clone(),
                    e.data["to"].clone(),
                    e.data["reason"].clone(),
                )
            })
            .collect();
    assert_eq!(
        changes,
        vec![
            (json!("open"), json!("closed"), json!("manual")),
            (json!("closed"), json!("open"), json!("manual")),
        ]
    );
    // `regressed` is the regression check's.
    assert_eq!(
        code(w.update(&w.m(), id, json!({ "status": "regressed" })).await),
        ErrorCode::ValidationFailed
    );
    // A commenter changes nothing; a stale If-Match is 412.
    assert_eq!(
        code(w.update(&w.c(), id, json!({ "status": "closed" })).await),
        ErrorCode::PermissionDenied
    );
    let r =
        w.s.issues
            .update(
                &w.s,
                &w.m(),
                id,
                serde_json::from_value(json!({ "title": "renamed" })).unwrap(),
                Some(1),
            )
            .await;
    assert_eq!(code(r), ErrorCode::PreconditionFailed);
}

#[tokio::test]
async fn the_assignee_is_a_principal_of_the_tenant_who_can_see_the_issue() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("assign me")).await.unwrap();
    let id = i.node.id;
    let i = w
        .update(&w.m(), id, json!({ "assignee": w.viewer.0 }))
        .await
        .unwrap();
    assert_eq!(i.content.assignee.map(|a| a.id), Some(w.viewer.0));
    let agent = w.agent(w.member, Role::Edit).await;
    let i = w
        .update(&w.m(), id, json!({ "assignee": agent.actor.actor.id.0 }))
        .await
        .unwrap();
    assert_eq!(
        i.content.assignee.map(|a| a.kind),
        Some(AssigneeKind::Agent)
    );
    for nobody in [Uuid::now_v7(), w.team.id.0] {
        assert_eq!(
            code(w.update(&w.m(), id, json!({ "assignee": nobody })).await),
            ErrorCode::ValidationFailed
        );
    }
    let i = w
        .update(&w.m(), id, json!({ "assignee": null }))
        .await
        .unwrap();
    assert_eq!(i.content.assignee, None);
}

#[tokio::test]
async fn the_report_is_shown_only_with_edit_and_a_copy_carries_no_report() {
    let w = world().await;
    let app = w.app().await;
    let i = w.report_issue(app).await;
    assert_eq!(i.content.source, IssueSource::Report);
    assert_eq!(i.node.created_by.actor.kind, PrincipalKind::App);
    assert_eq!(i.node.created_by.actor.id.0, app.0);
    assert_eq!(i.node.created_by.on_behalf_of, None);
    w.s.issues
        .store()
        .insert_report(
            w.team.id,
            i.node.id,
            NewReport {
                visit_id: "0123456789abcdef0123456789abcdef".into(),
                reporter: "p_8f3a91".into(),
                reporter_member: true,
                choices: json!({ "customer": "remove" }),
                context: json!({ "route": "/plants", "screen": "1280x720" }),
                records: 2,
            },
        )
        .await
        .unwrap();
    let editor = w.s.issues.get(&w.s, &w.m(), i.node.id).await.unwrap();
    let report = editor.report.expect("a report for edit");
    assert_eq!(report.records, 2);
    assert_eq!(report.route.as_deref(), Some("/plants"));
    let viewer = w.s.issues.get(&w.s, &w.v(), i.node.id).await.unwrap();
    assert!(viewer.report.is_none());
    // The copy: the content only, never the report row.
    let copy =
        w.s.nodes
            .copy(
                &w.m(),
                i.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("copy of report".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    w.deliver().await;
    assert!(
        w.s.issues
            .store()
            .get(w.team.id, copy.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        w.s.issues
            .store()
            .report(w.team.id, copy.id)
            .await
            .unwrap()
            .is_none()
    );
    let c = w.s.issues.get(&w.s, &w.m(), copy.id).await.unwrap();
    assert!(c.report.is_none());
    assert_eq!(c.content.title, "Save does nothing");
    // The copy is the copier's, not a platform issue.
    assert_eq!(c.content.source, IssueSource::Person);
}

#[tokio::test]
async fn a_copy_of_a_monitoring_issue_is_not_the_error_group_and_a_purge_removes_rows() {
    let w = world().await;
    let app = w.app().await;
    let mut fields = Map::new();
    fields.insert("error_type".into(), json!("TypeError"));
    let i =
        w.s.issues
            .file_platform_issue(
                &w.s,
                w.team.id,
                app,
                PlatformIssue {
                    parent_id: w.folder,
                    source: IssueSource::Monitoring,
                    template_id: "gallery:issue-error".into(),
                    title: "TypeError in PlantList.tsx:42".into(),
                    fields,
                    body: String::new(),
                    fingerprint: Some("3f2a9c1e5b7d4a6f8e0c2b4d6f8a0c2e".into()),
                    parent_issue_id: None,
                    deployment_id: None,
                },
            )
            .await
            .unwrap()
            .value;
    let copy =
        w.s.nodes
            .copy(
                &w.m(),
                i.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("copy".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    w.deliver().await;
    let c = w.s.issues.get(&w.s, &w.m(), copy.id).await.unwrap();
    assert_eq!(c.content.source, IssueSource::Person);
    assert_eq!(c.content.links.fingerprint, None);
    let row =
        w.s.issues
            .store()
            .get(w.team.id, copy.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.fingerprint, None);
    // The purge of the original removes its row.
    w.s.nodes.trash(&w.o(), i.node.id, None).await.unwrap();
    w.s.nodes.purge(&w.o(), i.node.id).await.unwrap();
    w.deliver().await;
    assert!(
        w.s.issues
            .store()
            .get(w.team.id, i.node.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_issue_of_another_tenant_is_a_missing_node() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("tenant A's")).await.unwrap();
    let other =
        w.s.tenants
            .create_team(&Actor::user(w.owner), "Other Club".into())
            .await
            .unwrap();
    let b = ctx(other.id, w.owner);
    assert_eq!(
        code(w.s.issues.get(&w.s, &b, i.node.id).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(w.update(&b, i.node.id, json!({ "status": "closed" })).await),
        ErrorCode::NotFound
    );
    let p =
        w.s.issues
            .list(&w.s, &b, ListIssues::default())
            .await
            .unwrap();
    assert!(p.items.is_empty());
    let p =
        w.s.issues
            .list(
                &w.s,
                &b,
                ListIssues {
                    within: Some(w.folder),
                    ..ListIssues::default()
                },
            )
            .await
            .unwrap();
    assert!(p.items.is_empty());
}

#[tokio::test]
async fn listing_pages_through_issues_with_a_bounded_scan() {
    let w = world().await;
    let mut ids = Vec::new();
    for n in 0..5 {
        ids.push(
            w.file(&w.m(), w.req(&format!("issue {n}")))
                .await
                .unwrap()
                .node
                .id,
        );
    }
    // An issue in a folder the viewer cannot see.
    let private =
        w.s.nodes
            .create(
                &w.o(),
                NewNode {
                    parent_id: w.team.root_node_id,
                    name: "Private".into(),
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
    let mut hidden = w.req("hidden");
    hidden.parent_id = private;
    let hidden = w.file(&w.o(), hidden).await.unwrap().node.id;
    let page = |cursor: Option<Cursor>| ListIssues {
        page: PageRequest {
            cursor,
            limit: Some(2),
        },
        ..ListIssues::default()
    };
    // The member sees all six, two per page.
    let mut seen = Vec::new();
    let mut cursor = None;
    for _ in 0..10 {
        let p = w.s.issues.list(&w.s, &w.m(), page(cursor)).await.unwrap();
        seen.extend(p.items.iter().map(|i| i.node.id));
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 6, "{seen:?}");
    // The viewer, with a scan of two rows per call: short pages and cursors, never an error,
    // and never the hidden issue.
    w.s.issues.set_scan_page(2);
    let mut seen = Vec::new();
    let mut cursor = None;
    for _ in 0..20 {
        let p = w.s.issues.list(&w.s, &w.v(), page(cursor)).await.unwrap();
        seen.extend(p.items.iter().map(|i| i.node.id));
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    seen.sort();
    ids.sort();
    assert_eq!(seen, ids);
    assert!(!seen.contains(&hidden));
    // Filters.
    w.update(&w.m(), ids[0], json!({ "status": "closed" }))
        .await
        .unwrap();
    let closed =
        w.s.issues
            .list(
                &w.s,
                &w.m(),
                ListIssues {
                    filter: IssueFilter {
                        status: Some(IssueStatus::Closed),
                        ..IssueFilter::default()
                    },
                    ..ListIssues::default()
                },
            )
            .await
            .unwrap();
    assert_eq!(closed.items.len(), 1);
    assert_eq!(closed.items[0].node.id, ids[0]);
    let within =
        w.s.issues
            .list(
                &w.s,
                &w.o(),
                ListIssues {
                    within: Some(private),
                    ..ListIssues::default()
                },
            )
            .await
            .unwrap();
    assert_eq!(within.items.len(), 1);
    // A trashed issue is not listed.
    w.s.nodes.trash(&w.o(), hidden, None).await.unwrap();
    let within =
        w.s.issues
            .list(
                &w.s,
                &w.o(),
                ListIssues {
                    within: Some(private),
                    ..ListIssues::default()
                },
            )
            .await
            .unwrap();
    assert!(within.items.is_empty());
}

#[tokio::test]
async fn issue_events_need_edit_and_are_empty_without_a_fingerprint() {
    let w = world().await;
    let app = w.app().await;
    let i = w.report_issue(app).await;
    let p =
        w.s.issues
            .events_of(&w.s, &w.m(), i.node.id, PageRequest::default())
            .await
            .unwrap();
    assert!(p.items.is_empty());
    assert_eq!(
        code(
            w.s.issues
                .events_of(&w.s, &w.v(), i.node.id, PageRequest::default())
                .await
        ),
        ErrorCode::PermissionDenied
    );
    // A trashed app hides its events from an editor without manage (a guest with edit).
    let editor =
        w.s.identity
            .upsert_from_login(&login("editor"))
            .await
            .unwrap();
    let (_, token) =
        w.s.tenants
            .invite(&w.o(), editor.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(editor.id), &token)
        .await
        .unwrap();
    w.s.sharing
        .add_grant(
            &w.o(),
            w.folder,
            Grantee::User { id: editor.id },
            Role::Edit,
        )
        .await
        .unwrap();
    let e = ctx(w.team.id, editor.id);
    w.s.issues
        .events_of(&w.s, &e, i.node.id, PageRequest::default())
        .await
        .unwrap();
    w.s.nodes.trash(&w.o(), app, None).await.unwrap();
    assert_eq!(
        code(
            w.s.issues
                .events_of(&w.s, &e, i.node.id, PageRequest::default())
                .await
        ),
        ErrorCode::PermissionDenied
    );
    // A manager still reads them, as for the telemetry reads of a trashed app.
    w.s.issues
        .events_of(&w.s, &w.o(), i.node.id, PageRequest::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn put_content_cannot_write_an_issue() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("typed")).await.unwrap();
    let r =
        w.s.transfers
            .put_content(
                &w.m(),
                i.node.id,
                bytes::Bytes::from_static(b"{}"),
                None,
                None,
            )
            .await;
    assert!(r.is_err());
}

#[test]
fn node_names_come_from_titles() {
    assert_eq!(service::node_name("a/b"), "a b");
    assert_eq!(service::node_name("  .. "), "issue");
    assert_eq!(service::node_name("x\u{0}y"), "x y");
    assert_eq!(service::node_name(&"z".repeat(400)).chars().count(), 120);
}

/// Review of X-1, finding 1: naming an agent as the assignee is not its use.
#[tokio::test]
async fn assigning_an_agent_does_not_mark_it_as_used() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("for the agent")).await.unwrap();
    let agent = w.agent(w.member, Role::Edit).await;
    let id = crate::ids::AgentId(agent.actor.actor.id.0);
    let before = w.s.agents.get(&w.m(), id).await.unwrap().last_used_at;
    assert_eq!(before, None);
    w.update(&w.m(), i.node.id, json!({ "assignee": id.0 }))
        .await
        .unwrap();
    let after = w.s.agents.get(&w.m(), id).await.unwrap().last_used_at;
    assert_eq!(after, None, "the assignment wrote last_used_at");
}

/// Review of X-1, finding 2: the fields follow draft 2020-12 whatever `$schema` says, as the
/// template check (L-1) read the schema.
#[test]
fn issue_fields_are_checked_as_draft_2020_12() {
    let schema = json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "object",
        "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } },
        "dependentRequired": { "a": ["b"] },
    });
    let mut fields = Map::new();
    fields.insert("a".into(), json!(1));
    assert!(
        super::service::check_fields_for_tests(&schema, &fields).is_err(),
        "dependentRequired (2020-12) is enforced"
    );
    fields.insert("b".into(), json!(2));
    assert!(super::service::check_fields_for_tests(&schema, &fields).is_ok());
}

/// Second Kimi review of X-1, finding 1: a change before the `copied` hook waits (409), and
/// the hook makes the copy the copier's even when a row is there.
#[tokio::test]
async fn a_copy_cannot_be_changed_before_its_hook_and_never_keeps_a_platform_source() {
    let w = world().await;
    let app = w.app().await;
    let i = w.report_issue(app).await;
    let copy =
        w.s.nodes
            .copy(
                &w.m(),
                i.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("early copy".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    assert_eq!(
        code(
            w.update(&w.m(), copy.id, json!({ "title": "too early" }))
                .await
        ),
        ErrorCode::Conflict
    );
    assert!(
        w.s.issues
            .store()
            .get(w.team.id, copy.id)
            .await
            .unwrap()
            .is_none(),
        "the refused change made no row"
    );
    w.deliver().await;
    let row =
        w.s.issues
            .store()
            .get(w.team.id, copy.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.source, IssueSource::Person);
    let c = w
        .update(&w.m(), copy.id, json!({ "title": "now" }))
        .await
        .unwrap();
    assert_eq!(c.content.source, IssueSource::Person);
}

async fn row_of(w: &World, id: NodeId) -> super::store::IssueRow {
    w.s.issues
        .store()
        .get(w.team.id, id)
        .await
        .unwrap()
        .unwrap()
}

/// Second Kimi review of X-1, finding 4: after the purge of its app an issue can still be
/// changed and copied; the content keeps the link as history, the rows link no app.
#[tokio::test]
async fn an_issue_of_a_purged_app_is_changed_and_copied() {
    let w = world().await;
    let app = w.app().await;
    let mut req = w.req("of a purged app");
    req.app_id = Some(app);
    let i = w.file(&w.m(), req).await.unwrap();
    w.s.nodes.trash(&w.o(), app, None).await.unwrap();
    w.s.nodes.purge(&w.o(), app).await.unwrap();
    w.deliver().await;
    assert_eq!(row_of(&w, i.node.id).await.app_node_id, None);
    let changed = w
        .update(&w.m(), i.node.id, json!({ "title": "still works" }))
        .await
        .unwrap();
    assert_eq!(changed.content.links.app_id, Some(app));
    assert_eq!(row_of(&w, i.node.id).await.app_node_id, None);
    let copy =
        w.s.nodes
            .copy(
                &w.m(),
                i.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("copy of purged app's".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    w.deliver().await;
    assert_eq!(row_of(&w, copy.id).await.app_node_id, None);
}

/// Second Kimi review of X-1, finding 3: a create that never reached the provider (no row) is
/// sent again by the reconciler, which writes the row and `issue.created`.
#[tokio::test]
async fn the_reconciler_recovers_an_issue_whose_create_failed() {
    let w = world().await;
    let model = w.file(&w.m(), w.req("model")).await.unwrap();
    let (manifest, _) =
        w.s.issues
            .store()
            .content(w.team.id, model.node.id)
            .await
            .unwrap()
            .unwrap();
    // The node and its version, as `make` writes them, but no provider call (it failed).
    let node =
        w.s.nodes
            .create_typed_checked(
                &w.m(),
                NodeId::new(),
                crate::nodes::NewTyped {
                    parent_id: w.folder,
                    name: "lost create".into(),
                    node_type: NODE_TYPE.into(),
                    provider: PROVIDER_ID.into(),
                    manifest,
                    on_conflict: OnConflict::Fail,
                },
                w.member,
            )
            .await
            .unwrap()
            .value;
    let status =
        w.s.issues
            .provider()
            .get_typed_node_status(w.team.id, node.id)
            .await;
    assert_eq!(code(status), ErrorCode::NotFound);
    assert_eq!(
        code(w.update(&w.m(), node.id, json!({ "title": "early" })).await),
        ErrorCode::Conflict
    );
    let round = crate::providers::reconciler::Reconciler::new(
        w.s.typed_nodes.clone(),
        w.s.providers.clone(),
    )
    .settled(std::time::Duration::ZERO)
    .run_once()
    .await
    .unwrap();
    assert_eq!(round.created, 1, "{round:?}");
    assert!(
        w.s.issues
            .store()
            .get(w.team.id, node.id)
            .await
            .unwrap()
            .is_some()
    );
    let typed =
        w.s.typed_nodes
            .get(w.team.id, node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(typed.state, crate::providers::ProviderState::Ready);
    let entries = w.s.journal.read(&w.o(), None, 1000).await.unwrap().items;
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.node_id == Some(node.id)
                && e.event == crate::journal::EventType::IssueCreated)
            .count(),
        1
    );
    w.update(&w.m(), node.id, json!({ "title": "now" }))
        .await
        .unwrap();
}

/// A node of an issue whose create never reached the provider (no row), with the content of
/// `model` and its app link.
async fn lost_create(w: &World, model: NodeId, name: &str) -> crate::nodes::Node {
    let (manifest, _) =
        w.s.issues
            .store()
            .content(w.team.id, model)
            .await
            .unwrap()
            .unwrap();
    w.s.nodes
        .create_typed_checked(
            &w.m(),
            NodeId::new(),
            crate::nodes::NewTyped {
                parent_id: w.folder,
                name: name.into(),
                node_type: NODE_TYPE.into(),
                provider: PROVIDER_ID.into(),
                manifest,
                on_conflict: OnConflict::Fail,
            },
            w.member,
        )
        .await
        .unwrap()
        .value
}

fn reconciler(w: &World) -> crate::providers::reconciler::Reconciler {
    crate::providers::reconciler::Reconciler::new(w.s.typed_nodes.clone(), w.s.providers.clone())
        .settled(std::time::Duration::ZERO)
}

/// Third Kimi review of X-1: a create sent again after the purge of the issue's app makes a
/// row without the app link.
#[tokio::test]
async fn a_create_sent_again_after_the_app_purge_links_no_app() {
    let w = world().await;
    let app = w.app().await;
    let mut req = w.req("model with app");
    req.app_id = Some(app);
    let model = w.file(&w.m(), req).await.unwrap();
    let node = lost_create(&w, model.node.id, "lost with app").await;
    w.s.nodes.trash(&w.o(), app, None).await.unwrap();
    w.s.nodes.purge(&w.o(), app).await.unwrap();
    w.deliver().await;
    let round = reconciler(&w).run_once().await.unwrap();
    assert_eq!(round.created, 1, "{round:?}");
    assert_eq!(row_of(&w, node.id).await.app_node_id, None);
}

/// Third Kimi review of X-1: a trashed issue without a row (also the tombstone of a purge) is
/// not created again, so the reconciler cannot race the purge.
#[tokio::test]
async fn a_trashed_issue_without_a_row_is_not_created_again() {
    let w = world().await;
    let model = w.file(&w.m(), w.req("model")).await.unwrap();
    let node = lost_create(&w, model.node.id, "lost then trashed").await;
    w.s.nodes.trash(&w.o(), node.id, None).await.unwrap();
    let status =
        w.s.issues
            .provider()
            .get_typed_node_status(w.team.id, node.id)
            .await;
    assert!(status.is_ok(), "{status:?}");
    let round = reconciler(&w).run_once().await.unwrap();
    assert_eq!(round.created, 0, "{round:?}");
    // Nor does a create that arrives anyway.
    let inserted =
        w.s.issues
            .store()
            .insert_created(
                &w.m(),
                &super::store::IssueRow::new(w.team.id, node.id, &model.content, crate::now()),
            )
            .await
            .unwrap();
    assert!(!inserted);
    assert!(
        w.s.issues
            .store()
            .get(w.team.id, node.id)
            .await
            .unwrap()
            .is_none()
    );
}
